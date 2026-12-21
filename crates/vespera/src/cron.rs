//! In-process cron scheduler backing `#[vespera::cron]`.
//!
//! One tokio task per job sleeps until the next occurrence of its expression
//! and spawns the job function.
//!
//! - **Time zone.** Expressions are evaluated in **UTC** by default.
//!   `#[vespera::cron("0 0 9 * * *", tz = "Asia/Seoul")]` evaluates one in an
//!   IANA time zone instead (requires the `cron-tz` feature; the name is
//!   checked at compile time).  Daylight-saving transitions follow croner:
//!   a fixed-time job whose time falls into a spring-forward gap runs right
//!   after the gap (a 02:30 job runs at 03:00 when 02:00 jumps to 03:00),
//!   and runs once in a fall-back overlap (at the first 01:30).  The first
//!   valid time after a gap counts only if it still matches the job's day,
//!   month and year fields (a gap ending at midnight can skip a whole day).
//! - **Overlap.** By default ([`Overlap::Allow`]) every tick starts a run, so
//!   a slow job may overlap itself.  `overlap = "skip"` ([`Overlap::Skip`])
//!   skips — and logs — a tick while the previous run is still going.
//! - **Panics.** Every run is supervised: a panicking job is logged to
//!   stderr (`vespera: cron job `…` panicked: …`) and the schedule keeps
//!   going.  With the `tracing` feature these diagnostics (panic, overlap
//!   skip, unschedulable job, an expression with no occurrence left) are
//!   `tracing` events on target
//!   `vespera::cron` (ERROR / WARN) instead of `eprintln!`.
//! - **Shutdown.** [`shutdown`] stops scheduling new runs for good;
//!   [`shutdown_and_wait`] additionally waits (bounded) for in-flight runs.
//!   [`Serve::serve_with_graceful_shutdown`](crate::Serve::serve_with_graceful_shutdown)
//!   calls both: new runs stop when the signal fires, and in-flight runs get
//!   up to [`DEFAULT_SHUTDOWN_GRACE`] once the server has drained.
//!
//! The `vespera!`-generated router factory starts its jobs through
//! [`start_once_for_crate`], so calling the factory repeatedly (tests,
//! `jni_app!`, several `serve` calls) never stacks duplicate schedulers, and
//! neither do several `vespera!` invocations of one crate (every invocation
//! hands over all of the crate's jobs; each job has at most one live scheduler
//! at a time).  A job whose scheduler was dropped with its runtime before it
//! finished (e.g. the end of a `#[tokio::test]`) releases its claim, so the next
//! factory call on a live runtime starts it again.  A scheduler that finished
//! on its own (no occurrence left, or an unschedulable expression) keeps its
//! claim for the life of the process, so later factory calls do not repeat its
//! diagnostic.  Scheduling works with or without an ambient Tokio runtime: inside one the jobs are
//! spawned onto it.  In a JNI library (the factory runs inside `JNI_OnLoad`,
//! with no runtime — likewise `vespera_init` from `ffi_app!`) they are handed
//! to the shared host runtime (`vespera_inprocess::runtime`), so
//! they honour `configureRuntime` and stop with `shutdown0` (which cancels
//! in-flight runs with the runtime).  Anywhere else outside a runtime (a
//! plain `#[test]`) they run on a dedicated `vespera-cron` background thread
//! that owns a current-thread runtime, instead of panicking in
//! `tokio::spawn`.

use std::{
    any::Any,
    collections::BTreeMap,
    future::{Future, poll_fn},
    panic::{AssertUnwindSafe, catch_unwind},
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, Once, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::RecvTimeoutError,
    },
    task::Poll,
    time::Duration,
};

use chrono::{DateTime, Utc};
use tokio::{sync::Notify, task::JoinHandle};
use vespera_core::cron::{Cron, parse};

/// Scheduler diagnostic: a `tracing` event at `$level` on target
/// `vespera::cron` with the `tracing` feature, else a `vespera: `-prefixed
/// `eprintln!` (the pre-feature behaviour). In unit-test builds every message
/// also goes to `capture::record`, so the tests can assert what was reported.
#[cfg(feature = "tracing")]
macro_rules! cron_diag {
    ($level:ident, $($arg:tt)+) => {{
        let message = ::std::format!($($arg)+);
        #[cfg(test)]
        crate::cron::capture::record(&message);
        ::tracing::$level!(target: "vespera::cron", "{message}");
    }};
}
#[cfg(not(feature = "tracing"))]
macro_rules! cron_diag {
    ($level:ident, $($arg:tt)+) => {{
        let message = ::std::format!($($arg)+);
        #[cfg(test)]
        crate::cron::capture::record(&message);
        ::std::eprintln!("vespera: {message}");
    }};
}

/// Diagnostic capture seam (unit-test builds only): the tests read back what
/// [`cron_diag!`] reported.
#[cfg(test)]
mod capture {
    static REPORTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn record(message: &str) {
        REPORTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_owned());
    }

    /// Every message reported so far.
    pub(super) fn reports() -> Vec<String> {
        REPORTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Boxed future returned by a cron job function.
pub type JobFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// How long [`Serve::serve_with_graceful_shutdown`](crate::Serve::serve_with_graceful_shutdown)
/// waits for in-flight cron runs after the server has drained.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// What a tick does while the previous run of the same job is still going.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overlap {
    /// Start another run anyway, so runs may overlap (the default).
    #[default]
    Allow,
    /// Skip the tick and log it; the next tick tries again.
    Skip,
}

/// A cron expression paired with the function it triggers.
#[derive(Clone, Copy, Debug)]
pub struct CronJob {
    expression: &'static str,
    run: fn() -> JobFuture,
    name: &'static str,
    timezone: Option<&'static str>,
    overlap: Overlap,
    /// The [`start_once_for_crate`] claim this job's scheduler releases when
    /// it is dropped unfinished (its runtime ended); `None` for jobs started
    /// by [`start`].
    claim: Option<&'static AtomicBool>,
}

impl CronJob {
    /// A job evaluated in UTC that allows overlapping runs, named after its
    /// expression in logs.
    #[must_use]
    pub const fn new(expression: &'static str, run: fn() -> JobFuture) -> Self {
        Self {
            expression,
            run,
            name: expression,
            timezone: None,
            overlap: Overlap::Allow,
            claim: None,
        }
    }

    /// Name the job in scheduler logs (`vespera!` passes `module::function`).
    #[must_use]
    pub const fn with_name(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    /// Evaluate the expression in an IANA time zone (`"Asia/Seoul"`) instead
    /// of UTC.  Needs the `cron-tz` feature: an unknown name — or any name
    /// without the feature — leaves the job unscheduled with a logged error.
    #[must_use]
    pub const fn with_timezone(mut self, timezone: &'static str) -> Self {
        self.timezone = Some(timezone);
        self
    }

    /// Choose what a tick does while the previous run is still going.
    #[must_use]
    pub const fn with_overlap(mut self, overlap: Overlap) -> Self {
        self.overlap = overlap;
        self
    }
}

/// Start the schedulers for `jobs` at most once per `guard`.
///
/// Direct callers get the once-per-guard behaviour: each `Once` schedules its
/// jobs at most once per process.  (`vespera!` does not use this function; it
/// calls [`start_once_for_crate`], which dedups per crate and job name, so a
/// crate's jobs are scheduled once per process however many routers it builds.)
///
/// The jobs run on the Tokio runtime current at the FIRST successful call (see
/// [`start`]) and are never restarted: the guard stays latched, so unlike
/// [`start_once_for_crate`] a later call does not revive jobs whose runtime was
/// dropped.  If that runtime is short-lived — a
/// `#[tokio::test]`, or a temporary `Runtime::new()?.block_on(create_app())`
/// used only to dump the OpenAPI document or warm up — the jobs stop with it.
/// Build the app first on the runtime that serves it (or outside any runtime,
/// which uses a dedicated `vespera-cron` thread).
///
/// A call whose start fails (no scheduler thread could be started, or a
/// host-loaded library's shared runtime was unavailable) leaves the
/// guard unset, so a later call retries — the same release [`start_once_for_crate`]
/// performs for its claims.
pub fn start_once(guard: &'static Once, jobs: impl IntoIterator<Item = CronJob>) {
    start_once_with(guard, jobs, start_jobs);
}

/// Serialises [`start_once`] calls (see [`start_once_with`]).
static START_ONCE_LOCK: Mutex<()> = Mutex::new(());

/// [`start_once`] with the start step injected.  Serialised by a lock so two
/// calls cannot both see an unset guard and start the jobs twice; the guard is
/// marked only when `start` reports success.
fn start_once_with(
    guard: &'static Once,
    jobs: impl IntoIterator<Item = CronJob>,
    start: impl FnOnce(Vec<CronJob>) -> bool,
) {
    let _serial = START_ONCE_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.is_completed() {
        return;
    }
    if start(jobs.into_iter().collect()) {
        guard.call_once(|| {});
    }
}

/// [`start_once`] for the jobs of one crate, each job at most once per
/// process.
///
/// Every `vespera!` invocation passes all of its crate's `#[cron]` jobs, so a
/// crate building two routers (`create_app` + `admin_app`) would otherwise
/// schedule every job twice.  A job is identified by its crate (the first
/// segment of `module_path`, the `module_path!()` of the `vespera!` call
/// site) plus its [`CronJob::with_name`] name (`module::function`); a job
/// already started by another invocation of the same crate is skipped.
///
/// A job is claimed only while its start succeeds: when no scheduler thread
/// can be started (its runtime cannot be built, or the OS refuses the thread)
/// the claims are released, so a later call retries them.
/// A claim is also released when the job's scheduler is dropped unfinished
/// (its runtime was dropped, so the task was cancelled) without a process-wide
/// [`shutdown`], so a later call on a live runtime starts the job again.  A
/// scheduler that finished on its own (no occurrence left, or an unschedulable
/// expression) keeps its claim, so repeat calls do not restart it and repeat its
/// diagnostic; while a scheduler is alive, or after a shutdown, a repeat call
/// does not start it.
/// The `guard` is no longer the dedup mechanism (the per-job claims are), so
/// it is accepted for the generated code's `static` but not used.
#[doc(hidden)]
pub fn start_once_for_crate(
    _guard: &'static Once,
    module_path: &'static str,
    jobs: impl IntoIterator<Item = CronJob>,
) {
    let krate = module_path.split("::").next().unwrap_or(module_path);
    start_crate_jobs(&STARTED_JOBS, krate, jobs.into_iter().collect(), start_jobs);
}

/// Claim flag of every job [`start_once_for_crate`] has started, keyed by
/// `(crate, job name)`.  `true` while a scheduler holds the claim.  The flags
/// are leaked once per key (a handful of bytes per job) so a scheduler can
/// hold its flag as a `Copy` field of its [`CronJob`] and clear it without a
/// lock, which matters when the runtime drops the task inside the lock.
type Claims = BTreeMap<(&'static str, &'static str), &'static AtomicBool>;

static STARTED_JOBS: Mutex<Claims> = Mutex::new(BTreeMap::new());

/// Claims the `jobs` of `krate` whose claim is not held and starts them
/// through `start`.  The lock is held across `start`, so a concurrent call
/// cannot skip jobs that are still being started.  When `start` reports
/// failure the new claims are released, so a later call retries them.
fn start_crate_jobs(
    started: &Mutex<Claims>,
    krate: &'static str,
    jobs: Vec<CronJob>,
    start: impl FnOnce(Vec<CronJob>) -> bool,
) {
    let mut started = started.lock().unwrap_or_else(PoisonError::into_inner);
    let mut claimed: Vec<CronJob> = Vec::new();
    for job in jobs {
        let flag = *started
            .entry((krate, job.name))
            .or_insert_with(|| Box::leak(Box::new(AtomicBool::new(false))));
        if !flag.swap(true, Ordering::SeqCst) {
            claimed.push(CronJob {
                claim: Some(flag),
                ..job
            });
        }
    }
    if claimed.is_empty() {
        return;
    }
    let flags: Vec<&'static AtomicBool> = claimed.iter().filter_map(|job| job.claim).collect();
    if !start(claimed) {
        for flag in flags {
            flag.store(false, Ordering::SeqCst);
        }
    }
}

/// Spawn one scheduling task per job.
///
/// Uses the current Tokio runtime when there is one (with or without its
/// time driver: the schedulers sleep on vespera's own timer thread, see
/// `timer`) — unless that is the shared host runtime after its shutdown,
/// which a host thread that dispatched earlier still finds as its current
/// one; in a host-loaded (JNI / C ABI)
/// library the jobs wait for the shared host runtime; otherwise starts a
/// dedicated `vespera-cron` thread running a current-thread runtime, so this
/// never panics outside a runtime.  Every call starts a new set of
/// schedulers — prefer [`start_once`] for anything that can run twice.
/// After [`shutdown`] the schedulers exit without running anything.
pub fn start(jobs: impl IntoIterator<Item = CronJob>) {
    start_jobs(jobs.into_iter().collect());
}

/// The non-generic body of [`start`]: one copy of the code (and of its
/// coverage counters) however many iterator types call it.  `false` when the
/// jobs could not be started: the dedicated scheduler thread could not be
/// started (its runtime could not be built, or the OS refused the thread), or
/// a host-loaded library's shared runtime was unavailable (shut down, or its
/// build failed).
fn start_jobs(jobs: Vec<CronJob>) -> bool {
    if let Ok(handle) = tokio::runtime::Handle::try_current()
        && !is_stopped_host_runtime(&handle)
    {
        for job in jobs {
            handle.spawn(run_job(job, &CONTROLLER));
        }
        return true;
    }
    #[cfg(any(feature = "jni", feature = "ffi"))]
    if vespera_inprocess::runtime::host_loaded() {
        return hand_to_host_runtime(jobs, vespera_inprocess::runtime::try_on_shared_runtime);
    }
    spawn_scheduler_thread(jobs, build_scheduler_runtime, spawn_os_thread)
}

/// Whether `handle` is the shared host runtime after its shutdown.
///
/// A host thread that drove a dispatch stays entered in that runtime's
/// context for the rest of its life (`RuntimeLease::block_on`), so
/// `Handle::try_current()` keeps answering it once it was stopped.  A job
/// spawned there would be cancelled on the spot and reported as started;
/// [`start_jobs`] treats the thread as having no runtime instead.
#[cfg(any(feature = "jni", feature = "ffi"))]
fn is_stopped_host_runtime(handle: &tokio::runtime::Handle) -> bool {
    vespera_inprocess::runtime::runtime_shut_down()
        && vespera_inprocess::runtime::is_shared_runtime(handle)
}

/// Without a host runtime there is none to have been stopped.
#[cfg(not(any(feature = "jni", feature = "ffi")))]
const fn is_stopped_host_runtime(_handle: &tokio::runtime::Handle) -> bool {
    false
}

/// Hands `jobs` to the host runtime through `accept` (in production
/// `try_on_shared_runtime`).  `false` when it refused them because the
/// runtime is unavailable (shut down, or its build failed): each job is
/// reported, and the caller releases the claims so nothing is recorded as
/// started.
#[cfg(any(feature = "jni", feature = "ffi"))]
fn hand_to_host_runtime(
    jobs: Vec<CronJob>,
    accept: impl FnOnce(vespera_inprocess::runtime::RuntimeHook) -> bool,
) -> bool {
    let names: Vec<&'static str> = jobs.iter().map(|job| job.name).collect();
    let accepted = accept(Box::new(move |handle| {
        for job in jobs {
            handle.spawn(run_job(job, &CONTROLLER));
        }
    }));
    if !accepted {
        for name in names {
            cron_diag!(
                error,
                "cron job `{name}` not scheduled: the host runtime is unavailable (shut down or failed to build)"
            );
        }
    }
    accepted
}

/// Stop scheduling new cron runs, process-wide and for good.
///
/// Runs already in progress continue; await [`shutdown_and_wait`] to wait for
/// them.  Idempotent, never blocks, and callable outside a runtime.
pub fn shutdown() {
    CONTROLLER.shutdown();
}

/// [`shutdown`], then wait up to `timeout` for in-flight runs to finish.
///
/// Returns `true` when no run is left, `false` when the timeout elapsed
/// first (those runs keep going until their runtime stops).  Needs no Tokio
/// time driver: it returns at once when nothing is in flight, and otherwise
/// times out on a short-lived helper thread, so it may be awaited on any
/// executor.
pub async fn shutdown_and_wait(timeout: Duration) -> bool {
    CONTROLLER.shutdown();
    CONTROLLER.wait_idle(timeout).await
}

/// Process-wide stop flag and in-flight run count.
static CONTROLLER: Controller = Controller::new();

/// Stop signal plus in-flight tracking shared by a set of schedulers.  The
/// process uses [`CONTROLLER`]; tests use their own so stopping one never
/// stops the schedulers of another test running in the same process.
struct Controller {
    stopped: AtomicBool,
    stop: Notify,
    in_flight: AtomicUsize,
    idle: Notify,
}

impl Controller {
    const fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            stop: Notify::const_new(),
            in_flight: AtomicUsize::new(0),
            idle: Notify::const_new(),
        }
    }

    fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.stop.notify_waiters();
    }

    /// Resolves once [`Controller::shutdown`] was called.
    async fn stopped(&self) {
        let mut notified = pin!(self.stop.notified());
        // Register before checking the flag, so a concurrent `shutdown`
        // either is seen by the check or wakes the registered waiter.
        notified.as_mut().enable();
        if !self.stopped.load(Ordering::SeqCst) {
            notified.await;
        }
    }

    /// Drive `future` to completion (`Some`) unless shutdown is requested
    /// first (`None`).
    async fn unless_stopped<F: Future>(&self, future: F) -> Option<F::Output> {
        let mut future = pin!(future);
        let mut stopped = pin!(self.stopped());
        poll_fn(|cx| {
            if stopped.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            future.as_mut().poll(cx).map(Some)
        })
        .await
    }

    /// Resolves once no run is in flight.
    async fn idle(&self) {
        loop {
            let mut notified = pin!(self.idle.notified());
            notified.as_mut().enable();
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// `true` once no run is in flight, `false` when `timeout` elapsed first.
    ///
    /// Needs no Tokio time driver (nor a runtime at all): an idle controller
    /// answers at once, and the timeout is a plain thread that wakes the
    /// waiter — it exits as soon as the wait ends either way.  When that
    /// thread cannot start (a process at its thread limit), the wait does
    /// not block: it reports not idle at once, and the failure is logged.
    async fn wait_idle(&self, timeout: Duration) -> bool {
        self.wait_idle_with(timeout, |expiry| {
            std::thread::Builder::new().spawn(expiry).map(drop)
        })
        .await
    }

    /// [`wait_idle`] with the timeout thread started through `spawn`.
    async fn wait_idle_with(
        &self,
        timeout: Duration,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> bool {
        if self.in_flight.load(Ordering::SeqCst) == 0 {
            return true;
        }
        let (cancel, cancelled) = std::sync::mpsc::channel::<()>();
        let (expire, expired) = tokio::sync::oneshot::channel::<()>();
        let timer_thread = Box::new(move || {
            // `Disconnected` (the wait ended) exits without firing.
            if let Err(RecvTimeoutError::Timeout) = cancelled.recv_timeout(timeout) {
                let _ = expire.send(());
            }
        });
        if let Err(error) = spawn(timer_thread) {
            cron_diag!(error, "cannot start the shutdown timer thread: {error}");
            return false;
        }
        let mut idle = pin!(self.idle());
        let mut expired = pin!(expired);
        let done = poll_fn(|cx| {
            if idle.as_mut().poll(cx).is_ready() {
                return Poll::Ready(true);
            }
            expired.as_mut().poll(cx).map(|_| false)
        })
        .await;
        drop(cancel);
        done
    }

    /// Spawn one supervised run of `job`: the job runs in its own task under
    /// [`run_catching_panics`], so a panic is logged (from that same task, no
    /// supervisor task) instead of vanishing with a dropped `JoinHandle`.
    /// The returned handle finishes with the run.
    ///
    /// Returns `None` without running anything once shutdown was requested.
    /// The run is counted in flight *before* the stop flag is checked: a
    /// concurrent [`shutdown_and_wait`] (stores the flag, then reads the
    /// count — both `SeqCst`) either sees this run in flight or this check
    /// sees the flag, so it can never report idle while a run starts.
    ///
    /// `active` is the job's own count of runs still going (see [`Running`]),
    /// which the run itself releases when it completes.
    fn launch(&'static self, job: CronJob, active: &Arc<AtomicUsize>) -> Option<JoinHandle<()>> {
        let in_flight = InFlight::enter(self);
        if self.stopped.load(Ordering::SeqCst) {
            // Dropping the guard wakes `idle` waiters when this was the last.
            return None;
        }
        // `run` is called inside the spawned task: a hand-built `CronJob`'s
        // fn may panic before it returns its future, and that panic must be
        // caught and logged too instead of ending this job's scheduler.
        let run_fn = job.run;
        let running = Running::enter(active);
        let task = tokio::spawn(async move {
            // Released after the run (and its `Running`) is gone, like the
            // supervisor task that used to hold it.
            let _in_flight = in_flight;
            let run = async move {
                let _running = running;
                run_fn().await;
            };
            if let Err(payload) = run_catching_panics(run).await {
                cron_diag!(
                    error,
                    "cron job `{}` panicked: {}",
                    job.name,
                    panic_message(&*payload)
                );
            }
        });
        Some(task)
    }
}

/// Poll `run` to completion with its panics caught in the calling task:
/// `Err(payload)` when a poll of it (or its drop) panicked.  `run` is dropped
/// as soon as it finishes or unwinds, so what it holds (the run's
/// [`Running`]) is released before the caller reports — the order a spawned
/// task gave when Tokio dropped it after the panic.  One task per run instead
/// of a run task plus a supervisor task.
async fn run_catching_panics<F: Future<Output = ()>>(run: F) -> Result<(), Box<dyn Any + Send>> {
    let mut run = pin!(Some(run));
    poll_fn(|cx| {
        let polled = catch_unwind(AssertUnwindSafe(|| {
            run.as_mut()
                .as_pin_mut()
                .expect("polled after completion")
                .poll(cx)
        }));
        if matches!(polled, Ok(Poll::Pending)) {
            return Poll::Pending;
        }
        // Dropping the finished (or unwound) run may panic too.
        let dropped = catch_unwind(AssertUnwindSafe(|| run.set(None)));
        Poll::Ready(polled.map(drop).and(dropped))
    })
    .await
}

/// Counts one in-flight run; dropping it (run finished, or its task was
/// cancelled with the runtime) wakes [`Controller::idle`] waiters at zero.
struct InFlight(&'static Controller);

impl InFlight {
    fn enter(controller: &'static Controller) -> Self {
        controller.in_flight.fetch_add(1, Ordering::SeqCst);
        Self(controller)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// Counts one run of a job that is still going.  Taken when the run is
/// spawned and released by the run itself when its future completes (or is
/// dropped with its runtime), so an overlap check never sees a finished run
/// as running.  The supervisor's `JoinHandle` finishes one poll later, which
/// a busy runtime can delay for much longer.
struct Running(Arc<AtomicUsize>);

impl Running {
    fn enter(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(active))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The message of a `panic!` payload (`&str` or `String`).
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

/// Run `jobs` on a detached background thread that owns a current-thread
/// runtime for the rest of the process.  The runtime is built here, on the
/// caller's side, so a build failure is a failed start (`false`, and the
/// caller releases the claims) instead of a panic on the new thread.  `spawn`
/// starts the thread (the OS thread in production); `false` when it could not
/// be started.
fn spawn_scheduler_thread(
    jobs: Vec<CronJob>,
    build: fn() -> std::io::Result<tokio::runtime::Runtime>,
    spawn: fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> bool {
    let runtime = match build() {
        Ok(runtime) => runtime,
        Err(error) => {
            cron_diag!(error, "failed to build the cron scheduler runtime: {error}");
            return false;
        }
    };
    match spawn(Box::new(move || run_scheduler_thread(&runtime, jobs))) {
        Ok(()) => true,
        Err(error) => {
            cron_diag!(error, "failed to start the cron scheduler thread: {error}");
            false
        }
    }
}

/// The production spawner: a named OS thread.
fn spawn_os_thread(run: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("vespera-cron".to_owned())
        .spawn(run)
        .map(drop)
}

/// The scheduler thread's runtime.  `enable_all`, not just timers: jobs on
/// this thread commonly reach a database or HTTP client, which panic ("IO is
/// disabled") on a runtime without the I/O driver.
fn build_scheduler_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn run_scheduler_thread(runtime: &tokio::runtime::Runtime, jobs: Vec<CronJob>) {
    runtime.block_on(async move {
        let schedulers: Vec<_> = jobs
            .into_iter()
            .map(|job| tokio::spawn(run_job(job, &CONTROLLER)))
            .collect();
        for scheduler in schedulers {
            drop(scheduler.await);
        }
    });
}

#[cfg(feature = "cron-tz")]
type Zone = vespera_core::cron::Tz;

/// `None` is UTC; a name is looked up in the IANA database.
#[cfg(feature = "cron-tz")]
fn resolve_zone(name: Option<&str>) -> Result<Zone, String> {
    name.map_or(Ok(Zone::UTC), |name| {
        vespera_core::cron::parse_timezone(name).map_err(|_| {
            format!("unknown time zone `{name}` (expected an IANA name such as \"Asia/Seoul\")")
        })
    })
}

#[cfg(not(feature = "cron-tz"))]
type Zone = Utc;

/// Without the `cron-tz` feature only UTC exists.
#[cfg(not(feature = "cron-tz"))]
fn resolve_zone(name: Option<&str>) -> Result<Zone, String> {
    name.map_or(Ok(Utc), |name| {
        Err(format!(
            "time zone `{name}` needs the `cron-tz` feature of vespera"
        ))
    })
}

/// A parsed expression plus the zone it is evaluated in.
struct Schedule {
    cron: Cron,
    zone: Zone,
}

impl Schedule {
    fn new(job: &CronJob) -> Result<Self, String> {
        let cron = parse(job.expression)
            .map_err(|error| format!("invalid cron expression `{}`: {error}", job.expression))?;
        let zone = resolve_zone(job.timezone)?;
        Ok(Self { cron, zone })
    }

    /// The first occurrence strictly after `after`, or `None` when there is
    /// none (e.g. a past year).
    fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.cron
            .find_next_occurrence(&after.with_timezone(&self.zone), false)
            .ok()
            .map(|next| next.with_timezone(&Utc))
    }
}

/// Why a scheduler task ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobEnd {
    /// The expression or time zone was rejected; nothing ever ran.
    Unschedulable,
    /// [`shutdown`] (or the job's own controller) stopped it.
    Stopped,
    /// The expression has no occurrence left (e.g. a past year).
    Exhausted,
}

/// Releases a [`start_once_for_crate`] claim when its scheduler future is
/// dropped before it finished (its runtime was dropped, so the task was
/// cancelled).  A future that ran to its end keeps the claim (`finished`):
/// a job with no occurrence left, or an unschedulable one, is not started
/// again by a later factory call.  Skipped after [`shutdown`], so a stopped
/// job is never started again either.  Clearing a flag is a plain atomic
/// store, so a drop inside `start_crate_jobs`'s lock (a runtime that is
/// already shut down drops the task on spawn) cannot deadlock.
struct ClaimGuard {
    claim: Option<&'static AtomicBool>,
    controller: &'static Controller,
    finished: bool,
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if let Some(claim) = self.claim
            && !self.finished
            && !self.controller.stopped.load(Ordering::SeqCst)
        {
            claim.store(false, Ordering::SeqCst);
        }
    }
}

/// The scheduler future of `job`.  The claim guard is built here, before the
/// future exists, and moved into it: a runtime that drops the task before its
/// first poll drops the captured guard with it, so the claim is still released.
/// Once the body returns, the guard is marked finished and keeps the claim.
fn run_job(job: CronJob, controller: &'static Controller) -> impl Future<Output = JobEnd> {
    let claim = ClaimGuard {
        claim: job.claim,
        controller,
        finished: false,
    };
    async move {
        // Rebinding the whole guard moves it into the future; a bare
        // `claim.finished = true` would capture only that field and drop the
        // guard here, before the future is ever polled.
        let mut claim = claim;
        let end = run_job_body(job, controller).await;
        claim.finished = true;
        end
    }
}

async fn run_job_body(job: CronJob, controller: &'static Controller) -> JobEnd {
    let schedule = match Schedule::new(&job) {
        Ok(schedule) => schedule,
        Err(error) => {
            cron_diag!(error, "cron job `{}` not scheduled: {error}", job.name);
            return JobEnd::Unschedulable;
        }
    };
    let mut after = Utc::now();
    // Supervisors of the runs this scheduler started: kept so the scheduler
    // outlives them (see the end of this function).
    let mut running: Vec<JoinHandle<()>> = Vec::new();
    // Runs of this job still going, released by each run as it completes.
    let active = Arc::new(AtomicUsize::new(0));
    let mut end = JobEnd::Exhausted;
    while let Some(next) = schedule.next_after(after) {
        if controller
            .unless_stopped(sleep_until_wall_clock(next))
            .await
            .is_none()
        {
            end = JobEnd::Stopped;
            break;
        }
        running.retain(|run| !run.is_finished());
        if job.overlap == Overlap::Skip && active.load(Ordering::SeqCst) > 0 {
            cron_diag!(
                warn,
                "cron job `{}` skipped its {next} run: the previous run is still in progress",
                job.name
            );
        } else if let Some(run) = controller.launch(job, &active) {
            running.push(run);
        }
        // A shutdown that raced the wake-up made `launch` back out; the next
        // `unless_stopped` sees the flag and ends the loop.
        after = next.max(Utc::now());
    }
    if end == JobEnd::Exhausted {
        cron_diag!(
            warn,
            "cron job `{}` stopped: `{}` has no occurrence after {after}",
            job.name,
            job.expression
        );
    }
    // Keep this scheduler alive until its in-flight runs finish, so a
    // dedicated scheduler thread does not drop (cancel) them with its runtime.
    for run in running {
        drop(run.await);
    }
    end
}

/// Longest single sleep while waiting for an occurrence.
///
/// The timer sleeps on the monotonic clock, which some OSes pause while the
/// machine is suspended and which ignores wall-clock steps.  Sleeping in
/// slices of at most this long and re-reading the wall clock after each one
/// keeps a run at most one slice late after a suspend or a forward step.
const MAX_SLEEP_SLICE: Duration = Duration::from_secs(60);

/// Sleep until the wall clock reaches `next`, re-reading it at least every
/// [`MAX_SLEEP_SLICE`]: a backwards step (NTP correction, manual change)
/// does not fire the job early, and a forward step or a suspend does not
/// leave it waiting out the remaining monotonic time.
///
/// Sleeps on vespera's own timer thread ([`timer::sleep`]), never on Tokio's
/// time driver: the runtime the scheduler runs on may have been built
/// without `enable_time`, which Tokio cannot report without panicking.
async fn sleep_until_wall_clock(next: DateTime<Utc>) {
    sleep_until_wall_clock_with(next, Utc::now, timer::sleep).await;
}

/// [`sleep_until_wall_clock`] reading the wall clock from `now` and sleeping
/// with `sleep` (the seams tests use to fake a clock jump in paused time).
async fn sleep_until_wall_clock_with<S: Future<Output = ()>>(
    next: DateTime<Utc>,
    mut now: impl FnMut() -> DateTime<Utc>,
    mut sleep: impl FnMut(Duration) -> S,
) {
    while let Some(slice) = sleep_slice(next, now()) {
        sleep(slice).await;
    }
}

/// The next sleep: the time left until `next` capped at [`MAX_SLEEP_SLICE`],
/// or `None` once `now` reached it.
fn sleep_slice(next: DateTime<Utc>, now: DateTime<Utc>) -> Option<Duration> {
    remaining_until(next, now).map(|remaining| remaining.min(MAX_SLEEP_SLICE))
}

/// Time left until `next`, or `None` once `now` reached it.
fn remaining_until(next: DateTime<Utc>, now: DateTime<Utc>) -> Option<Duration> {
    (now < next).then(|| (next - now).to_std().unwrap_or_default())
}

mod timer;

#[cfg(test)]
mod tests;
