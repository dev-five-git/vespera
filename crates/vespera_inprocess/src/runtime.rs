//! Shared host runtime (feature `runtime`): the one multi-thread Tokio
//! runtime every **foreign-host** dispatch runs on — JNI (`vespera_jni`) and
//! the C ABI ([`crate::ffi`], feature `ffi`) alike.
//!
//! Lazy build, in-flight dispatch leases, deferred runtime hooks (cron) and
//! graceful, irreversible shutdown.  Transport-agnostic: it knows nothing
//! about the JVM or C — the transport crates/modules wrap it.
//!
//! Tuning (first hit wins, then fixed for the process lifetime):
//!
//! | Knob | Setter | Env | Default |
//! |---|---|---|---|
//! | worker threads | [`set_runtime_worker_threads`] | `VESPERA_RUNTIME_WORKERS` | logical CPUs, clamped `1..=1024` |
//! | blocking pool | [`set_runtime_max_blocking_threads`] | `VESPERA_RUNTIME_MAX_BLOCKING_THREADS` | 512, clamped `1..=8192` |
//! | async in-flight cap | [`set_async_max_in_flight`] | `VESPERA_ASYNC_MAX_IN_FLIGHT` | 4096, `0` = unlimited |

use std::{
    future::Future,
    ops::Deref,
    pin::{Pin, pin},
    sync::{
        Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering, fence},
    },
    time::{Duration, Instant},
};

// The lease count + shut-down flag protocol, Tokio-free so loom can
// model-check it.
mod gate;
use gate::LeaseGate;

// The driver loop of a host thread: its parker, the spinning wait and the
// look at a foreign context.
mod host;
use host::HostParker;
pub use host::{FOREIGN_CONTEXT_PATIENCE, FOREIGN_CURRENT_THREAD_MSG, PRODUCER_WAIT_SPIN};

// The async-dispatch in-flight cap shared by JNI `dispatchAsync` and the C
// ABI's `vespera_dispatch_async`, Tokio-free so loom can model-check it.
mod in_flight;
pub use in_flight::{
    ASYNC_OVERLOADED_MSG, AsyncPermit, CapPermit, DEFAULT_ASYNC_MAX_IN_FLIGHT, InFlightCap,
    async_in_flight, async_max_in_flight, async_overloaded_wire, set_async_max_in_flight,
    try_acquire_async_permit,
};

const MIN_RUNTIME_WORKERS: usize = 1;
const MAX_RUNTIME_WORKERS: usize = 1024;

/// Default cap on the shared runtime's blocking pool.
///
/// Kept at Tokio's own default (512).  The blocking pool hosts one request
/// producer per in-flight bidirectional upload plus any handler
/// `spawn_blocking` work (e.g. the multipart extractor's temp-file I/O).  A
/// producer waiting for its handler and a handler waiting for a blocking
/// thread can deadlock once the pool is exhausted, so the cap must stay well
/// above the host's request concurrency.  Threads are spawned lazily and
/// reaped after 10 s idle, so a high cap costs nothing when unused.
pub const DEFAULT_RUNTIME_MAX_BLOCKING_THREADS: usize = 512;
const MAX_RUNTIME_MAX_BLOCKING_THREADS: usize = 8192;

static RUNTIME_WORKER_THREADS: OnceLock<Option<usize>> = OnceLock::new();
static RUNTIME_MAX_BLOCKING_THREADS: OnceLock<usize> = OnceLock::new();

/// Parse a `VESPERA_RUNTIME_WORKERS` value: absent → `None` (Tokio's
/// default); present but unparseable → one-time stderr warning + `None`;
/// valid → clamped to `[1, 1024]`.
fn parse_worker_threads(raw: Option<&str>) -> Option<usize> {
    let raw = raw?;
    raw.trim().parse::<usize>().map_or_else(
        |_| {
            eprintln!(
                "vespera: ignoring invalid VESPERA_RUNTIME_WORKERS={raw:?} \
                 (expected a positive integer); using the Tokio default \
                 (logical CPU count)"
            );
            None
        },
        |v| Some(v.clamp(MIN_RUNTIME_WORKERS, MAX_RUNTIME_WORKERS)),
    )
}

/// Worker thread count for the shared runtime, resolved once:
/// [`set_runtime_worker_threads`] (called before the runtime is first
/// used), then `VESPERA_RUNTIME_WORKERS`, then `None` — Tokio's default
/// (number of logical CPUs).  Values are clamped to `[1, 1024]`.
#[must_use]
pub fn runtime_worker_threads() -> Option<usize> {
    *RUNTIME_WORKER_THREADS.get_or_init(|| {
        parse_worker_threads(crate::config::env_value("VESPERA_RUNTIME_WORKERS").as_deref())
    })
}

/// Override the shared runtime's worker thread count **before the first
/// dispatch**.  Returns `false` when the value was already fixed.  Clamped
/// to `[1, 1024]`.
pub fn set_runtime_worker_threads(workers: usize) -> bool {
    RUNTIME_WORKER_THREADS
        .set(Some(
            workers.clamp(MIN_RUNTIME_WORKERS, MAX_RUNTIME_WORKERS),
        ))
        .is_ok()
}

/// Blocking-pool cap of the shared runtime.  Precedence:
/// [`set_runtime_max_blocking_threads`], then
/// `VESPERA_RUNTIME_MAX_BLOCKING_THREADS`, then
/// [`DEFAULT_RUNTIME_MAX_BLOCKING_THREADS`] (512).  Clamped to `[1, 8192]`.
#[must_use]
pub fn runtime_max_blocking_threads() -> usize {
    *RUNTIME_MAX_BLOCKING_THREADS.get_or_init(|| {
        crate::config::read_env_clamped(
            "VESPERA_RUNTIME_MAX_BLOCKING_THREADS",
            DEFAULT_RUNTIME_MAX_BLOCKING_THREADS,
            1,
            MAX_RUNTIME_MAX_BLOCKING_THREADS,
        )
    })
}

/// Override the shared runtime's blocking-pool cap **before the first
/// dispatch**.  Returns `false` when already fixed.  Clamped to `[1, 8192]`.
pub fn set_runtime_max_blocking_threads(threads: usize) -> bool {
    RUNTIME_MAX_BLOCKING_THREADS
        .set(threads.clamp(1, MAX_RUNTIME_MAX_BLOCKING_THREADS))
        .is_ok()
}

/// Multi-threaded Tokio runtime shared by ALL host dispatches — sync,
/// direct, async and streaming alike.
///
/// Dispatch only ever borrows the shared [`Handle`](tokio::runtime::Handle)
/// (a `'static` reference carried by each [`RuntimeLease`]); the owning
/// [`Runtime`](tokio::runtime::Runtime) sits behind a `Mutex` so
/// [`shutdown_runtime`] can take it out and shut it down gracefully.  The
/// hot path never touches the mutex.
static RUNTIME: OnceLock<Option<SharedRuntime>> = OnceLock::new();

/// Live `RuntimeLease`s (dispatches using the runtime) and the shut-down
/// flag, striped per host thread: closed once by [`shutdown_runtime`], after
/// which [`runtime`] returns `None` and [`runtime_unavailable_wire`] answers
/// `503`.  A dispatch either sees the flag or is counted by the drain — never
/// neither (see [`LeaseGate`]; model-checked with loom).
#[cfg(not(all(test, vespera_loom)))]
static GATE: LeaseGate = LeaseGate::new();
/// loom atomics are not `const`-constructible; this build only runs the
/// `loom_*` models, which never touch the static.
#[cfg(all(test, vespera_loom))]
static GATE: std::sync::LazyLock<LeaseGate> = std::sync::LazyLock::new(LeaseGate::new);

/// Round-robin source of per-thread [`GATE`] stripes (one RMW per thread,
/// on its first dispatch).
static NEXT_STRIPE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    /// This thread's [`GATE`] stripe, `usize::MAX` until its first dispatch.
    static STRIPE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// The calling thread's [`GATE`] stripe (assigned round-robin on first use;
/// `with`: a `const` `Cell` has no destructor, so it is reachable for the
/// whole life of the thread).
fn thread_stripe() -> usize {
    STRIPE.with(|cell| {
        let stripe = cell.get();
        if stripe != usize::MAX {
            return stripe;
        }
        let stripe = NEXT_STRIPE.fetch_add(1, Ordering::Relaxed) % gate::STRIPES;
        cell.set(stripe);
        stripe
    })
}

/// Make `stripe` the calling thread's (see [`try_acquire_async_permit`]).
/// Leases and permits it holds are released where they were counted.
fn move_to_stripe(stripe: usize) {
    STRIPE.set(stripe);
}

const NO_SHUTDOWN_THREAD_MSG: &str =
    "vespera: could not start the shutdown thread; runtime left running";

/// Wire `503` body once the shared runtime has been shut down.
pub const RUNTIME_SHUT_DOWN_MSG: &str = "vespera runtime has been shut down";

struct SharedRuntime {
    handle: tokio::runtime::Handle,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
}

fn build_shared_runtime() -> Option<SharedRuntime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    if let Some(workers) = runtime_worker_threads() {
        builder.worker_threads(workers);
    }
    let runtime = builder
        .max_blocking_threads(runtime_max_blocking_threads())
        .enable_all()
        .build()
        .inspect_err(report_build_failure)
        .ok()?;
    Some(SharedRuntime {
        handle: runtime.handle().clone(),
        runtime: Mutex::new(Some(runtime)),
    })
}

/// The message [`report_build_failure`] writes: the build error is otherwise
/// discarded, leaving only "unavailable" wire responses and refused hooks.
fn build_failure_message(err: &std::io::Error) -> String {
    format!("vespera: the shared runtime could not be built: {err}")
}

/// Reports the Tokio build error that [`build_shared_runtime`] would discard.
fn report_build_failure(err: &std::io::Error) {
    eprintln!("{}", build_failure_message(err));
}

/// A dispatch's claim on the shared runtime: derefs to its
/// [`Handle`](tokio::runtime::Handle) and keeps [`shutdown_runtime`]'s drain
/// waiting until dropped.  Move it into a spawned task to cover the task.
#[must_use = "the lease marks the dispatch in flight only while it is alive"]
pub struct RuntimeLease {
    handle: &'static tokio::runtime::Handle,
    /// The [`GATE`] stripe this lease is counted on (released there even
    /// when the lease is dropped on another thread).
    stripe: usize,
}

impl RuntimeLease {
    /// The `'static` handle (outlives the lease — for spawning a task that
    /// takes the lease with it).
    #[must_use]
    pub const fn handle(&self) -> &'static tokio::runtime::Handle {
        self.handle
    }

    /// The shared runtime's context for a host thread that polls a future
    /// itself once (the poll-first entry of a parked virtual thread,
    /// `AsyncDispatch.dispatchPollFirst0`), with the same state
    /// [`RuntimeLease::block_on`] keeps.
    ///
    /// A thread that already stays entered (it drove a dispatch before)
    /// returns `None` without touching the runtime's reference count: the
    /// per-call `enter()` clones the handle, and that clone is the one
    /// contended word a poll-first host entry would otherwise pay on every
    /// call (`hostpath` scaling, 16 threads: 34 M → 1.8 G ops/s for a
    /// lease plus enter, against a lease alone).  A thread outside any
    /// context enters once and stays entered, like `block_on`; a thread
    /// inside another context, or inside its own drive, gets a guard as
    /// before.  The guard, when returned, restores the previous context on
    /// drop.
    ///
    /// Like `block_on`, on an entered thread this assumes the shared runtime
    /// is the thread's current context, which holds unless another runtime's
    /// `block_on` is active on the same thread (see [`RuntimeLease::block_on`]).
    #[must_use = "the guard restores the previous context when dropped"]
    pub fn enter_host(&self) -> Option<tokio::runtime::EnterGuard<'_>> {
        match HOST_THREAD.get() {
            HostThread::Entered => None,
            HostThread::Fresh if tokio::runtime::Handle::try_current().is_err() => {
                // Entered for the rest of the thread's life; see `block_on`.
                std::mem::forget(self.handle.enter());
                HOST_THREAD.set(HostThread::Entered);
                None
            }
            HostThread::Fresh | HostThread::Driving => Some(self.handle.enter()),
        }
    }

    /// Drive `future` to completion on the calling (host) thread, inside the
    /// shared runtime's context — the hot path of every synchronous host
    /// dispatch ([`block_on_shared_runtime`]).  Shadows
    /// [`Handle::block_on`](tokio::runtime::Handle::block_on) for callers that
    /// hold a lease (`lease.block_on(fut)`).
    ///
    /// On a thread outside any Tokio context (a JNI / C caller thread) the
    /// future is polled inside the shared runtime's context and the thread
    /// parks on its own per-thread wake-up flag between polls.
    /// That skips what `Handle::block_on` adds on every call: the lock of the
    /// runtime's **process-wide** RNG-seed mutex (contended by every caller
    /// thread at once) and the per-call parker / budget bookkeeping.  What
    /// stays the same: spawned tasks, timers and I/O run on the shared
    /// runtime's workers and wake this thread; `Handle::current()`,
    /// `tokio::spawn` and `tokio::task::block_in_place` (which then simply
    /// runs its closure) work inside the future.  What differs: the future is
    /// polled without a cooperative-scheduling budget (like any future polled
    /// outside a runtime), and Tokio's blocking APIs (`Handle::block_on`,
    /// `blocking_recv`, …) are allowed inside it instead of panicking — the
    /// thread is the host's, not a runtime worker.
    ///
    /// **No budget means no forced yield.**  Inside a runtime task (and
    /// `Handle::block_on`) Tokio's budget makes an always-ready Tokio
    /// resource — a channel that never runs empty, a socket with data —
    /// return `Pending` after 128 operations.  Here it never does, so a
    /// handler that loops over such a source without awaiting anything that
    /// is really pending does not return from its poll until the loop ends:
    /// neither a `tokio::time::timeout` the handler put around the loop nor
    /// the dispatch deadline ([`crate::dispatch_timeout`]) can fire meanwhile
    /// (both are checked only when the handler yields), and the caller thread
    /// stays in the loop.  This driver cannot supply the yield: Tokio has no
    /// public way to install a budget for a poll, and the loop below regains
    /// control only when the future returns `Pending`, so counting polls here
    /// cannot interrupt one.  A handler with such a loop should yield itself
    /// (`tokio::task::yield_now().await` every so many iterations — it
    /// returns `Pending` once here too, which lets both timers fire) or run
    /// the loop in a spawned task, where the budget applies.  The spawned
    /// dispatch paths (`dispatchAsync`, `vespera_dispatch_async`) run inside
    /// a task and keep the budget.
    ///
    /// **Waits.**  Between polls the thread parks on its wake-up flag.  While
    /// it waits for a request producer it started (a streamed upload past the
    /// inline budget) it first spins for up to [`PRODUCER_WAIT_SPIN`]: the
    /// next chunk is then usually microseconds away, and a chunk that arrives
    /// within the spin costs neither thread a system call.  Spins that catch
    /// nothing back off exponentially within the dispatch (the next 1, 3, 7,
    /// … up to 63 waits park at once), so an upload fed slower than the spin
    /// — a producer blocked on the network — does not burn it on every chunk.
    ///
    /// **The host thread stays entered.**  The first such dispatch of a
    /// thread enters the shared runtime's context
    /// ([`Handle::enter`](tokio::runtime::Handle::enter)) and never leaves it:
    /// the guard is forgotten, and Tokio's per-thread context drops the
    /// handle when the thread exits.  Entering per dispatch instead would
    /// clone and drop the runtime handle every time — two writes to ONE
    /// reference count shared by every caller thread, the contended word that
    /// capped the scaling of the whole host entry (`hostpath` scaling report,
    /// 16 threads: a no-op drive 36 M → 1600 M ops/s, a buffered GET +23 %).
    /// The consequences, all confined to code linked into this same library
    /// (another native library has its own copy of Tokio and its own
    /// per-thread context):
    ///
    /// * between dispatches, `Handle::try_current()` on that host thread
    ///   answers the shared runtime (so `tokio::spawn` from other code on the
    ///   thread works instead of panicking; after [`shutdown_runtime`] such a
    ///   task is simply cancelled);
    /// * another runtime's `block_on` and nested `EnterGuard`s on the thread
    ///   keep working: they stack on top and restore the shared context when
    ///   they end;
    /// * a dispatch made from that thread while one of those is active (a
    ///   frame below it holds another runtime's guard) is polled under THAT
    ///   context, because looking at the current handle is the very clone
    ///   this avoids: what the handler spawns, its timers and the dispatch
    ///   deadline belong to that runtime.  Under a multi-thread runtime that
    ///   still completes.  Inside the `block_on` of a current-thread one
    ///   nothing of it can advance while the dispatch blocks the thread, so
    ///   a dispatch that has waited [`FOREIGN_CONTEXT_PATIENCE`] looks at
    ///   the context once and panics ([`FOREIGN_CURRENT_THREAD_MSG`]; a
    ///   host's guard answers its `500` panic wire) — the refusal Tokio's
    ///   `block_on` gives there at once, instead of a wait that never ends.
    ///   It is the dispatch's only panic (the `block_on` is found without
    ///   one), so a panic hook sees that message alone; in a library built
    ///   with `panic = "abort"` it ends the process, as Tokio's would.
    ///   A current-thread runtime the thread only holds an `EnterGuard` of
    ///   is not refused, however long the handler takes: the thread that
    ///   drives it is not this one.  Only a thread that had already
    ///   dispatched outside any context can get there; a thread whose first
    ///   dispatch is made inside a Tokio context takes the path below, as
    ///   before;
    /// * `vespera::cron` jobs started from such a thread after
    ///   [`shutdown_runtime`] are refused like on any other host thread
    ///   ([`is_shared_runtime`]), not spawned onto the stopped runtime;
    /// * the handle each such thread holds keeps the runtime's shared state
    ///   allocated after [`shutdown_runtime`] until the thread exits.
    ///
    /// Called from inside a Tokio context on a thread that is not entered
    /// that way (a runtime worker, another `block_on`, a thread holding an
    /// `EnterGuard`), or from inside this thread's own drive (a handler that
    /// dispatches again), it is exactly `Handle::block_on`: on a worker or
    /// inside `block_on` that panics ("Cannot start a runtime from within a
    /// runtime"), which a host's FFI guard turns into its `500` panic wire,
    /// as before; from inside a drive it runs on Tokio's own parker, so the
    /// nested wait never consumes a wake-up meant for the outer future.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        match HOST_THREAD.get() {
            HostThread::Entered => {}
            HostThread::Fresh if tokio::runtime::Handle::try_current().is_err() => {
                // Entered for the rest of the thread's life (see above).
                // Forgetting the guard is what keeps it: its `Drop` would
                // restore "no context", and it must never run from a
                // thread-local destructor.
                std::mem::forget(self.handle.enter());
            }
            _ => return self.block_on_nested(pin!(future)),
        }
        HOST_THREAD.set(HostThread::Driving);
        let _driving = Driving;
        let mut future = pin!(future);
        // The thread's parker and its waker are borrowed for the whole
        // drive: no reference count is touched per dispatch.  Like
        // `Handle::block_on` (whose parker is a thread-local too), a dispatch
        // from a thread-local destructor after this one was torn down
        // panics; a host guard answers its panic wire.
        HOST_PARKER.with(|host| host.drive(self.handle, future.as_mut()))
    }

    /// [`Self::block_on`] inside a Tokio context: Tokio's own.  Compiled once
    /// per output type, not once more per future (every dispatch mode of a
    /// host has its own), for a path no plain host thread takes.
    #[cold]
    fn block_on_nested<T>(&self, future: Pin<&mut dyn Future<Output = T>>) -> T {
        self.handle.block_on(future)
    }
}

/// What [`RuntimeLease::block_on`] knows about the calling thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostThread {
    /// Never drove a dispatch itself.
    Fresh,
    /// Entered the shared runtime's context on an earlier dispatch.
    Entered,
    /// Inside its own drive right now (a dispatch made from there nests).
    Driving,
}

/// Marks the thread as driving; back to [`HostThread::Entered`] when the
/// drive ends, by return or by unwind.
struct Driving;

impl Drop for Driving {
    fn drop(&mut self) {
        HOST_THREAD.set(HostThread::Entered);
    }
}

thread_local! {
    /// A `const` `Cell`: no destructor, reachable for the whole life of the
    /// thread.
    static HOST_THREAD: std::cell::Cell<HostThread> =
        const { std::cell::Cell::new(HostThread::Fresh) };
    /// This host thread's wake-up flag for [`RuntimeLease::block_on`] and its
    /// waker, built on its first synchronous dispatch and reused by every
    /// later one.
    static HOST_PARKER: HostParker = HostParker::new();
}

impl Deref for RuntimeLease {
    type Target = tokio::runtime::Handle;

    fn deref(&self) -> &tokio::runtime::Handle {
        self.handle
    }
}

impl Drop for RuntimeLease {
    fn drop(&mut self) {
        GATE.exit(self.stripe);
    }
}

/// Releases a counted claim (on its stripe) that did not turn into a lease.
struct Claim(usize);

impl Drop for Claim {
    fn drop(&mut self) {
        GATE.exit(self.0);
    }
}

/// Lease on the shared runtime (built on first use), or `None` when it
/// could not be built or has been shut down (see
/// [`runtime_unavailable_wire`] for the matching wire response).
pub fn runtime() -> Option<RuntimeLease> {
    let stripe = GATE.try_enter(thread_stripe())?;
    let claim = Claim(stripe);
    let mut built = false;
    let shared = RUNTIME.get_or_init(|| {
        built = true;
        build_shared_runtime()
    });
    if built {
        // Store-buffer pairing with `on_shared_runtime` (store flag; fence;
        // read RUNTIME): without SeqCst fences on BOTH sides the builder can
        // read a stale `false` while the registrar reads RUNTIME as unbuilt,
        // and neither flushes the hook.  Only the building thread needs it:
        // a registrar that read RUNTIME as unbuilt is ordered before it.
        fence(Ordering::SeqCst);
    }
    let handle = &shared.as_ref()?.handle;
    if HOOKS_PENDING.load(Ordering::Relaxed) {
        flush_hooks(handle);
    }
    std::mem::forget(claim);
    Some(RuntimeLease { handle, stripe })
}

/// Whether [`shutdown_runtime`] has been called.
#[must_use]
pub fn runtime_shut_down() -> bool {
    GATE.is_closed()
}

/// Whether the shared runtime is built right now.  A probe for tests that
/// pin laziness; it never builds the runtime itself.  `false` again once
/// [`shutdown_runtime`] has taken the runtime out to stop it.
#[doc(hidden)]
#[must_use]
pub fn runtime_built() -> bool {
    RUNTIME
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|shared| shared.runtime.lock().is_ok_and(|runtime| runtime.is_some()))
}

/// Whether `handle` belongs to the shared runtime — running, or already
/// stopped by [`shutdown_runtime`].  A host thread that stays entered
/// ([`RuntimeLease::block_on`]) finds this handle through
/// `Handle::try_current()` for the rest of its life, so code that would
/// spawn on "the current runtime" (`vespera::cron`) uses this together with
/// [`runtime_shut_down`] to tell a stopped host runtime from a live one.
#[must_use]
pub fn is_shared_runtime(handle: &tokio::runtime::Handle) -> bool {
    RUNTIME
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|shared| shared.handle.id() == handle.id())
}

/// Wire response for a dispatch that found no runtime: `503` after
/// [`shutdown_runtime`], `500` when the runtime could not be built.
#[must_use]
pub fn runtime_unavailable_wire() -> Vec<u8> {
    let shut_down = runtime_shut_down();
    crate::error_wire(
        if shut_down { 503 } else { 500 },
        if shut_down {
            RUNTIME_SHUT_DOWN_MSG
        } else {
            "failed to create Tokio runtime"
        },
    )
}

/// Drive a synchronous host dispatch to completion on the shared runtime
/// from the calling (host) thread, holding a [`RuntimeLease`] for the
/// duration.  `None` when the runtime is unavailable.
///
/// The request future itself is polled on the calling thread (see
/// [`RuntimeLease::block_on`]), but everything it spawns lives on the shared
/// runtime: a detached `tokio::spawn` keeps making progress on the worker
/// threads after the call returns, and runtime-bound resources (timers, I/O
/// registrations, pooled connections) stay valid for later dispatches from
/// ANY host thread.
///
/// Must not be called from inside the runtime (a Tokio worker thread): the
/// resulting `block_on` panic must be caught by the caller's FFI guard.
pub fn block_on_shared_runtime<F>(future: F) -> Option<F::Output>
where
    F: Future,
{
    let lease = runtime()?;
    Some(lease.block_on(future))
}

/// Shut the shared runtime down: refuse new dispatches, wait up to
/// `timeout` for in-flight ones (every [`RuntimeLease`]), then shut the
/// runtime down with what is left of `timeout`.  Background tasks (cron
/// jobs, detached `tokio::spawn`s) stop with the runtime.
///
/// Irreversible for the process: every later dispatch answers `503`
/// ([`RUNTIME_SHUT_DOWN_MSG`]); a runtime that was never started is simply
/// never built.  Returns `false` when the runtime had already been shut
/// down.  Called from inside a Tokio runtime, dispatches are refused
/// immediately and the drain + shutdown continue on a background thread —
/// waiting there would block the very worker the drain needs.
pub fn shutdown_runtime(timeout: Duration) -> bool {
    shutdown_runtime_then(timeout, || {})
}

/// Whether the calling thread must not wait for the runtime's drain: it is
/// a runtime worker / inside a `block_on` (the drain would wait for the very
/// thread it blocks, and Tokio refuses to stop a runtime from inside an
/// asynchronous context), or a host thread inside its own dispatch (whose
/// lease the drain waits for).  A host thread that merely stays entered
/// between dispatches ([`RuntimeLease::block_on`]) is neither:
/// `Handle::try_current` answers the shared runtime there, but nothing the
/// drain needs runs on that thread.  With ANOTHER runtime's context on top of
/// it (that runtime's `block_on`, or a guard of it) such a thread is inside
/// a Tokio context like any other, and so it is with the shared context back
/// on top inside a section that must not block (a guard of the shared runtime
/// held inside another runtime's `block_on`, a `LocalSet`).
fn must_not_block_here() -> bool {
    match HOST_THREAD.get() {
        HostThread::Entered => {
            tokio::runtime::Handle::try_current().is_ok_and(|current| !is_shared_runtime(&current))
                || host::blocks_its_runtime()
        }
        HostThread::Driving => true,
        HostThread::Fresh => tokio::runtime::Handle::try_current().is_ok(),
    }
}

/// [`shutdown_runtime`], running `cleanup` once the drain is over (on the
/// background thread when called inside a runtime).  Transports use it to
/// drop state that only makes sense while the runtime lives (the JNI DIRECT
/// overflow stash): `cleanup` runs right before the runtime stops, inside
/// its context, so a value whose `Drop` uses Tokio (`tokio::spawn`, a timer)
/// can still be dropped there — whatever it spawns is cancelled with the
/// runtime a moment later.  With a runtime that was never built it runs
/// bare.  A panic of `cleanup` propagates after the runtime was stopped.
pub fn shutdown_runtime_then(timeout: Duration, cleanup: fn()) -> bool {
    // Refuse hooks before anything else: once the queue is closed no hook can
    // be queued or flushed, so none is accepted after the drain starts.
    lock_hooks().close();
    if !GATE.close() {
        return false;
    }
    if must_not_block_here() {
        // Dispatches are refused already; if no thread can be spawned, leave the
        // runtime to the process exit rather than blocking a worker.
        let spawned = std::thread::Builder::new()
            .name("vespera-shutdown".to_owned())
            .spawn(move || finish_shutdown(timeout, cleanup));
        let _ = spawned.map_err(|_| eprintln!("{NO_SHUTDOWN_THREAD_MSG}"));
        return true;
    }
    // `block_in_place`: an entered host thread may be inside the shared
    // runtime's own `Handle::block_on` here (blocking is fine on it, it is
    // the host's), where Tokio would refuse to stop a runtime; this leaves
    // that section for the duration.  Anywhere else the inline path is taken
    // (no runtime section at all) it simply runs the closure.
    tokio::task::block_in_place(|| finish_shutdown(timeout, cleanup));
    true
}

/// Drain in-flight leases (bounded by `timeout`), run `cleanup` inside the
/// runtime's context, then shut the runtime down.
fn finish_shutdown(timeout: Duration, cleanup: fn()) {
    // A never-started runtime stays unbuilt (a concurrent first dispatch
    // that is mid-build completes first and is shut down below).
    let _ = RUNTIME.set(None);
    let deadline = deadline_after(Instant::now(), timeout);
    drain_in_flight(deadline);
    let owned = RUNTIME
        .get()
        .and_then(Option::as_ref)
        .and_then(|shared| shared.runtime.lock().ok()?.take());
    if let Some(runtime) = owned {
        // What the cleanup drops may need a runtime to be dropped at all (a
        // stashed response body whose `Drop` spawns or deregisters a timer),
        // so it runs after the drain but while the runtime still lives, in
        // its context.  A panicking cleanup must not skip the shutdown: it
        // resumes afterwards.
        let cleaned = {
            let _context = runtime.enter();
            std::panic::catch_unwind(cleanup)
        };
        runtime.shutdown_timeout(deadline.saturating_duration_since(Instant::now()));
        if let Err(payload) = cleaned {
            std::panic::resume_unwind(payload);
        }
    } else {
        // Never built (or already taken): nothing to enter.
        cleanup();
    }
    // Hooks still queued (the runtime never built) are dropped here, outside
    // the lock.
    let stranded = std::mem::take(&mut lock_hooks().pending);
    drop(stranded);
}

/// `now + timeout`, saturating to a far-future instant when the sum is not
/// representable (`Duration::MAX` = wait as long as it takes) instead of
/// panicking after the gate already closed.
fn deadline_after(now: Instant, timeout: Duration) -> Instant {
    const FAR_FUTURE: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);
    now.checked_add(timeout).unwrap_or_else(|| now + FAR_FUTURE)
}

/// Wait until no `RuntimeLease` is alive or `deadline` passes.
fn drain_in_flight(deadline: Instant) -> bool {
    let mut live = 0;
    loop {
        live = GATE.first_live(live);
        if live == gate::STRIPES {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(2)));
    }
}

/// Work deferred until the shared runtime exists (see [`on_shared_runtime`]).
pub type RuntimeHook = Box<dyn FnOnce(&tokio::runtime::Handle) + Send>;

/// The hooks waiting for the runtime plus the closed bit, under ONE lock: a
/// hook is queued only while the queue is open, and shutdown closes it before
/// draining, so a hook can never land after the drain (and never be flushed
/// onto a closed runtime).
#[derive(Default)]
struct HookQueue {
    closed: bool,
    pending: Vec<RuntimeHook>,
}

impl HookQueue {
    /// Queue `hook` unless the queue is closed; reports whether it was queued.
    fn push(&mut self, hook: RuntimeHook) -> bool {
        if self.closed {
            return false;
        }
        self.pending.push(hook);
        true
    }

    /// The queued hooks, or none once the queue is closed (they are then
    /// dropped by `finish_shutdown`, never run).
    fn take_open(&mut self) -> Vec<RuntimeHook> {
        if self.closed {
            return Vec::new();
        }
        std::mem::take(&mut self.pending)
    }

    fn close(&mut self) {
        self.closed = true;
    }
}

static HOOKS: Mutex<HookQueue> = Mutex::new(HookQueue {
    closed: false,
    pending: Vec::new(),
});

fn lock_hooks() -> MutexGuard<'static, HookQueue> {
    HOOKS.lock().unwrap_or_else(PoisonError::into_inner)
}

static HOOKS_PENDING: AtomicBool = AtomicBool::new(false);
static HOST_LOADED: AtomicBool = AtomicBool::new(false);

/// Run `hook` with the shared runtime's handle once it exists: immediately
/// when it is already built, otherwise when [`start_runtime_for_hooks`] or
/// the first dispatch builds it.  Dropped after [`shutdown_runtime`].  Used
/// by `vespera::cron` so jobs registered from a host's load hook
/// (`JNI_OnLoad`, `vespera_init`) run on the configured shared runtime and
/// stop with it.  A hook refused after shutdown is dropped silently; use
/// [`try_on_shared_runtime`] to learn whether it was accepted.
pub fn on_shared_runtime(hook: RuntimeHook) {
    let _accepted = try_on_shared_runtime(hook);
}

/// [`on_shared_runtime`], reporting whether the hook was accepted.  `false`
/// once [`shutdown_runtime`] has closed the runtime, and `false` once the
/// runtime build has failed (no flush would ever run the hook): the hook is
/// dropped and never runs, so a caller that claimed its work (cron's per-job
/// claims) must release it.
#[must_use]
pub fn try_on_shared_runtime(hook: RuntimeHook) -> bool {
    if matches!(RUNTIME.get(), Some(None)) {
        return false;
    }
    let accepted = lock_hooks().push(hook);
    if accepted {
        HOOKS_PENDING.store(true, Ordering::SeqCst);
        // Pairs with the builder's fence in `runtime()` (store-buffer pattern).
        fence(Ordering::SeqCst);
        if let Some(Some(shared)) = RUNTIME.get() {
            flush_hooks(&shared.handle);
        }
    }
    accepted
}

/// Build the runtime now when hooks wait for it.  Returns `true` only when
/// hooks were waiting and the runtime now runs; `false` when none were
/// waiting, even if the runtime is already built, and when the build failed.
pub fn start_runtime_for_hooks() -> bool {
    HOOKS_PENDING.load(Ordering::SeqCst) && runtime().is_some()
}

fn flush_hooks(handle: &tokio::runtime::Handle) {
    // A racing flush that already took the hooks finds the flag cleared.
    let pending = HOOKS_PENDING.swap(false, Ordering::SeqCst);
    let hooks = if pending {
        lock_hooks().take_open()
    } else {
        Vec::new()
    };
    for hook in hooks {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(handle))).is_err() {
            eprintln!("vespera: a shared-runtime hook panicked");
        }
    }
}

/// Mark that a foreign host loaded this library (`JNI_OnLoad` from
/// `jni_app!` / `jni_apps!`, `vespera_init` from `ffi_app!` / `ffi_apps!`).
/// From then on `vespera::cron` hands jobs to [`on_shared_runtime`] instead
/// of starting its own scheduler thread.
pub fn mark_host_loaded() {
    HOST_LOADED.store(true, Ordering::SeqCst);
}

/// Whether a foreign host loaded this library (see [`mark_host_loaded`]).
#[must_use]
pub fn host_loaded() -> bool {
    HOST_LOADED.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host thread that entered the shared context for good exits: Tokio's
    /// per-thread context drops the handle the forgotten guard left there,
    /// the thread-local parker goes with the thread, and a clone of the
    /// driver's waker that outlived both is still safe to wake (Miri checks
    /// the destructors and the late wake).
    #[test]
    fn an_entered_host_thread_exits_and_its_waker_outlives_it() {
        let (waker_tx, waker_rx) = std::sync::mpsc::channel();
        let host = std::thread::spawn(move || {
            let joined = block_on_shared_runtime(async move {
                std::future::poll_fn(|cx| {
                    waker_tx.send(cx.waker().clone()).unwrap();
                    std::task::Poll::Ready(())
                })
                .await;
                // A real wait: a worker wakes this thread through the waker.
                tokio::spawn(async { 5 }).await.unwrap()
            });
            assert_eq!(joined, Some(5));
            assert!(HOST_THREAD.get() == HostThread::Entered);
            let current = tokio::runtime::Handle::try_current().expect("entered");
            assert!(is_shared_runtime(&current));
            assert!(lease_for_test().enter_host().is_none(), "already entered");
        });
        host.join().unwrap();
        let waker = waker_rx.recv().unwrap();
        waker.wake_by_ref();
        waker.wake();
        let foreign = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(!is_shared_runtime(foreign.handle()));
        // Miri runs one process per test and refuses to exit while the
        // runtime's workers live; elsewhere the runtime is shared with the
        // other tests of this binary and must keep running.
        #[cfg(miri)]
        assert!(shutdown_runtime(Duration::from_secs(60)));
    }

    fn lease_for_test() -> RuntimeLease {
        runtime().expect("the shared runtime")
    }

    #[test]
    fn drain_reports_timeout_while_a_claim_is_alive() {
        GATE.force_enter(0);
        let claim = Claim(0);
        assert!(!drain_in_flight(Instant::now() + Duration::from_millis(5)));
        drop(claim);
        // The gate is the process's: a test running beside this one may hold
        // a lease of its own at this instant (a dispatch through the shared
        // runtime), so the drain is given time to see it go.  It returns as
        // soon as the count is zero.
        assert!(drain_in_flight(Instant::now() + Duration::from_secs(60)));
    }

    /// Round 31: the closed check and the push are one step under the queue
    /// lock, so a hook offered after the close is refused, never queued.  The
    /// test drives the locked queue directly; no interleaving is needed.
    #[test]
    fn a_closed_hook_queue_refuses_pushes_and_flushes_nothing() {
        let mut queue = HookQueue::default();
        assert!(queue.push(Box::new(|_| {})));
        assert_eq!(queue.take_open().len(), 1);

        assert!(queue.push(Box::new(|_| {})));
        queue.close();
        assert!(
            !queue.push(Box::new(|_| {})),
            "a closed queue refuses hooks"
        );
        assert!(queue.take_open().is_empty(), "nothing flushes once closed");
        assert_eq!(queue.pending.len(), 1, "queued hooks wait to be dropped");
    }

    #[test]
    fn deadline_saturates_instead_of_overflowing() {
        let now = Instant::now();
        let one = Duration::from_secs(1);
        assert_eq!(deadline_after(now, one), now + one);
        assert!(deadline_after(now, Duration::MAX) > now + Duration::from_secs(3600));
    }

    #[test]
    fn worker_thread_env_parsing() {
        assert_eq!(parse_worker_threads(None), None);
        assert_eq!(parse_worker_threads(Some("nope")), None);
        assert_eq!(parse_worker_threads(Some(" 0 ")), Some(1));
        assert_eq!(parse_worker_threads(Some("4")), Some(4));
        assert_eq!(parse_worker_threads(Some("99999")), Some(1024));
    }

    /// The gate and the hook list are process-global and shutdown is
    /// irreversible, so the check runs in a child process.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn hooks_are_refused_once_the_runtime_is_shut_down() {
        static RAN: AtomicBool = AtomicBool::new(false);
        const CHILD_ENV: &str = "VESPERA_RUNTIME_HOOK_REFUSED_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "runtime::tests::hooks_are_refused_once_the_runtime_is_shut_down",
                CHILD_ENV,
                &[],
                &[],
            );
            return;
        }
        // Accepted while the runtime is open (it is never built here).
        assert!(try_on_shared_runtime(Box::new(
            |_| RAN.store(true, Ordering::SeqCst)
        )));
        assert!(shutdown_runtime(Duration::from_millis(10)));
        // Refused after shutdown: reported as such, dropped, never run.
        assert!(!try_on_shared_runtime(Box::new(
            |_| RAN.store(true, Ordering::SeqCst)
        )));
        on_shared_runtime(Box::new(|_| RAN.store(true, Ordering::SeqCst)));
        assert!(!start_runtime_for_hooks());
        assert!(!RAN.load(Ordering::SeqCst), "a refused hook never runs");
    }

    /// R41-IP1-L1.  A runtime build that failed (`RUNTIME` settled as `None`
    /// while the gate stays open) refuses a hook: nothing would ever flush it,
    /// so the caller (cron) must take its error path, not report it accepted.
    /// Child process: it settles the process-global runtime slot.
    #[test]
    #[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
    fn hooks_are_refused_after_a_failed_build() {
        static RAN: AtomicBool = AtomicBool::new(false);
        const CHILD_ENV: &str = "VESPERA_RUNTIME_BUILD_FAILED_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            crate::test_child::run_isolated(
                "runtime::tests::hooks_are_refused_after_a_failed_build",
                CHILD_ENV,
                &[],
                &[],
            );
            return;
        }
        // The build failed: the slot is settled as unbuilt, the gate is open.
        assert!(
            RUNTIME.set(None).is_ok(),
            "fresh process: nothing was built"
        );
        assert!(
            !try_on_shared_runtime(Box::new(|_| RAN.store(true, Ordering::SeqCst))),
            "a failed build refuses the hook"
        );
        assert!(
            lock_hooks().pending.is_empty(),
            "no hook is queued that no flush would take"
        );
        assert!(!start_runtime_for_hooks());
        assert!(runtime().is_none());
        assert!(!RAN.load(Ordering::SeqCst), "a refused hook never runs");
    }

    /// The discarded Tokio build error is reported with its cause, so a
    /// refused host runtime is not mistaken for a shut-down one.
    #[test]
    fn a_build_failure_is_reported_with_its_cause() {
        let err = std::io::Error::other("no threads left");
        assert_eq!(
            build_failure_message(&err),
            "vespera: the shared runtime could not be built: no threads left"
        );
        report_build_failure(&err);
    }
}
