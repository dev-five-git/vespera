//! The process-wide timer behind the cron schedulers' waits.
//!
//! A scheduler task runs on whatever Tokio runtime started it, and Tokio
//! offers no way to ask whether that runtime has its time driver: building a
//! `tokio::time::Sleep` on a runtime without `enable_time` panics (and under
//! `panic = "abort"` that cannot be caught).  The schedulers therefore never
//! touch Tokio's timer: their waits are ended by one lazily started
//! `vespera-cron-timer` thread, which works on any runtime (or executor).
//!
//! A wait is over when the WALL clock reaches an instant.  The thread sleeps
//! on the monotonic clock, which some OSes pause while the machine is
//! suspended and which ignores wall-clock steps, so it never sleeps longer
//! than [`CLOCK_CHECK`] and reads the wall clock after every sleep: a run is
//! at most that late after a suspend or a forward step, and never early after
//! a step back.  One such reading serves every waiting job, so a scheduler
//! task is woken only when its own wait is over.

use std::{
    collections::BTreeMap,
    future::{Future, poll_fn},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError},
    task::{Poll, Waker},
    time::Duration,
};

use chrono::{DateTime, Utc};

/// Longest sleep between two readings of the wall clock.
const CLOCK_CHECK: Duration = Duration::from_secs(60);

/// How a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wake {
    /// The wall clock reached the instant waited for.
    Due,
    /// The wall clock was set back to before the wait's `floor`.
    SetBack,
}

/// A wait for the wall clock to reach `due`, given up once the clock shows a
/// time before `floor`.
#[derive(Clone, Copy)]
struct Wait {
    due: DateTime<Utc>,
    floor: DateTime<Utc>,
}

impl Wait {
    /// Whether (and how) the wait is over when the clock shows `now`.
    fn over(self, now: DateTime<Utc>) -> Option<Wake> {
        if now >= self.due {
            Some(Wake::Due)
        } else {
            (now < self.floor).then_some(Wake::SetBack)
        }
    }
}

/// The end of one pending wait: set once it is over, waking the stored waker.
#[derive(Default)]
struct Slot {
    wake: OnceLock<Wake>,
    waker: Mutex<Option<Waker>>,
}

impl Slot {
    fn fire(&self, wake: Wake) {
        self.wake.get_or_init(|| wake);
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[derive(Default)]
struct Queue {
    /// Pending waits by `(due, sequence number)`, earliest first.
    entries: BTreeMap<(DateTime<Utc>, u64), (Wait, Arc<Slot>)>,
    next_seq: u64,
    /// Whether the timer thread has been started.  A failed start leaves it
    /// `false`, so the next [`Timer::ensure_running`] retries it.
    running: bool,
    /// Whether a failed start was already logged.  It is set by the first
    /// failed start and never cleared: the thread, once started, never stops,
    /// so the latch is never consulted again.  While the thread is down, it
    /// keeps every poll of a waiting job from writing another diagnostic.
    start_reported: bool,
}

impl Queue {
    /// Takes out one wait that is over at `now`: the earliest due one, or,
    /// with none due, any the clock was set back too far for.
    fn take_over(&mut self, now: DateTime<Utc>) -> Option<(Arc<Slot>, Wake)> {
        let (key, wake) = self
            .entries
            .iter()
            .find_map(|(key, (wait, _))| Some((*key, wait.over(now)?)))?;
        self.entries.remove(&key).map(|(_, slot)| (slot, wake))
    }

    /// How long nothing can become due when the clock shows `now`; `None`
    /// when nothing waits.
    fn idle(&self, now: DateTime<Utc>) -> Option<Duration> {
        let (&(due, _), _) = self.entries.first_key_value()?;
        Some((due - now).to_std().unwrap_or_default())
    }
}

pub(super) struct Timer {
    /// The wall clock, and the longest sleep between two readings of it.
    clock: fn() -> DateTime<Utc>,
    check: Duration,
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// A wait's entry in the timer queue.  Dropping it removes the entry, so a
/// wait dropped early, or one that ends while the thread is down (and so
/// never fired), does not stay queued until its deadline.
struct Registration {
    timer: &'static Timer,
    key: (DateTime<Utc>, u64),
    slot: Arc<Slot>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.timer.lock().entries.remove(&self.key);
    }
}

impl Timer {
    /// A timer that lives as long as the process, its thread not yet started.
    pub(super) fn leaked(clock: fn() -> DateTime<Utc>, check: Duration) -> &'static Self {
        Box::leak(Box::new(Self {
            clock,
            check,
            queue: Mutex::default(),
            changed: Condvar::new(),
        }))
    }

    /// What the wall clock shows.
    pub(super) fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start the timer thread through `spawn` unless it already runs.
    /// Returns whether the thread runs.  A failed start is not cached:
    /// nothing fires until a later call starts the thread, and that call
    /// fires every wait that came due in the meantime.
    fn ensure_running(
        &'static self,
        spawn: impl FnOnce(&'static Self) -> std::io::Result<()>,
    ) -> bool {
        // Held across the spawn: the new thread's first `run` waits on this
        // lock, so it cannot race the `running` update below.
        let mut queue = self.lock();
        if queue.running {
            return true;
        }
        match spawn(self) {
            Ok(()) => {
                queue.running = true;
                true
            }
            Err(error) => {
                if !queue.start_reported {
                    queue.start_reported = true;
                    cron_diag!(error, "failed to start the cron timer thread: {error}");
                }
                false
            }
        }
    }

    fn register(&'static self, wait: Wait) -> Registration {
        let slot = Arc::new(Slot::default());
        let mut queue = self.lock();
        let seq = queue.next_seq;
        queue.next_seq += 1;
        let key = (wait.due, seq);
        queue.entries.insert(key, (wait, Arc::clone(&slot)));
        // The thread sleeps until the earliest wait is due (or forever while
        // the queue is empty), so only a new earliest entry needs to wake it:
        // a later one is reached by that sleep anyway.
        let earliest = queue
            .entries
            .first_key_value()
            .is_some_and(|(first, _)| *first == key);
        drop(queue);
        if earliest {
            self.changed.notify_one();
        }
        Registration {
            timer: self,
            key,
            slot,
        }
    }

    /// Fire every wait that is over, then sleep until the next one can be (or
    /// is registered), reading the wall clock after every sleep.  Never
    /// returns.
    fn run(&self) -> ! {
        let mut queue = self.lock();
        loop {
            let now = self.now();
            if let Some((slot, wake)) = queue.take_over(now) {
                drop(queue);
                slot.fire(wake);
                queue = self.lock();
                continue;
            }
            queue = match queue.idle(now) {
                Some(idle) => {
                    self.changed
                        .wait_timeout(queue, idle.min(self.check))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Resolve once the wall clock reached `due` ([`Wake::Due`]), or was set
    /// back to before `floor` ([`Wake::SetBack`]), without needing a Tokio
    /// time driver.
    pub(super) fn wait_until(
        &'static self,
        due: DateTime<Utc>,
        floor: DateTime<Utc>,
    ) -> impl Future<Output = Wake> {
        self.wait_with(spawn_timer_thread, Wait { due, floor })
    }

    /// [`Self::wait_until`], starting the thread through `spawn` while it does
    /// not run.
    ///
    /// The wait is registered even while the thread is down, but nothing fires
    /// it then.  Each poll retries the start, and while it still fails the
    /// future waits in short blocking slices and reads the clock itself, so a
    /// process at its thread limit never parks a job forever.  Once the thread
    /// runs, the registered slot fires as usual.  However the wait ends, its
    /// queue entry is removed when the future is dropped.
    ///
    /// Cost while the thread is down: each poll blocks the polling thread for
    /// up to `RETRY_SLICE` before returning `Pending` and waking itself, so a
    /// current-thread runtime serving a waiting job runs its other tasks only
    /// between slices.  No Tokio timer is used, because that would need a probe
    /// for the runtime's time driver, which Tokio does not offer.  The failed
    /// start is logged once, until the thread starts, not on every poll.
    fn wait_with(
        &'static self,
        spawn: fn(&'static Self) -> std::io::Result<()>,
        wait: Wait,
    ) -> impl Future<Output = Wake> {
        let registration = self.register(wait);
        poll_fn(move |cx| {
            let slot = &registration.slot;
            let now = self.now();
            if let Some(wake) = slot.wake.get().copied().or_else(|| wait.over(now)) {
                return Poll::Ready(wake);
            }
            if !self.ensure_running(spawn) {
                let left = (wait.due - now).to_std().unwrap_or_default();
                std::thread::sleep(left.min(RETRY_SLICE));
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            *slot.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
            // Asked again: a `fire` between the first look and storing the
            // waker found no waker to wake.
            slot.wake
                .get()
                .map_or(Poll::Pending, |&wake| Poll::Ready(wake))
        })
    }
}

/// The shared timer on the system's clock (created on first use; its thread is
/// started by the first wait, see [`Timer::ensure_running`]).
pub(super) fn timer() -> &'static Timer {
    static TIMER: OnceLock<&'static Timer> = OnceLock::new();
    TIMER.get_or_init(|| Timer::leaked(Utc::now, CLOCK_CHECK))
}

/// Start the process-wide timer thread.
fn spawn_timer_thread(timer: &'static Timer) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("vespera-cron-timer".to_owned())
        .spawn(move || timer.run())
        .map(drop)
}

/// Longest blocking wait between two attempts to start the timer thread.
const RETRY_SLICE: Duration = Duration::from_millis(50);

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Instant,
    };

    use chrono::TimeDelta;
    use rstest::rstest;

    use super::*;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        rfc3339.parse().unwrap()
    }

    /// A wait for `due` on the real clock that no step back ends.
    fn until(due: DateTime<Utc>) -> Wait {
        Wait {
            due,
            floor: DateTime::UNIX_EPOCH,
        }
    }

    fn in_ms(ms: i64) -> DateTime<Utc> {
        Utc::now() + TimeDelta::milliseconds(ms)
    }

    fn system_timer() -> &'static Timer {
        Timer::leaked(Utc::now, CLOCK_CHECK)
    }

    fn no_thread(_timer: &'static Timer) -> std::io::Result<()> {
        Err(std::io::Error::other("no threads left"))
    }

    fn runtime_without_timers() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    fn wait_fired(slot: &Slot) -> Wake {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(wake) = slot.wake.get() {
                return *wake;
            }
            assert!(Instant::now() < deadline, "a wait never fired");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The wall clock decides: a step back within the floor leaves the wait
    /// as it is (no early run), one to before it ends the wait as set back.
    #[rstest]
    #[case::before(-3, None)]
    #[case::reached(0, Some(Wake::Due))]
    #[case::passed(1, Some(Wake::Due))]
    #[case::back_to_the_floor(-100, None)]
    #[case::back_before_the_floor(-101, Some(Wake::SetBack))]
    fn the_wall_clock_ends_a_wait(#[case] from_due: i64, #[case] expected: Option<Wake>) {
        let due = utc("2030-01-01T00:00:10Z");
        let wait = Wait {
            due,
            floor: due - TimeDelta::seconds(100),
        };
        assert_eq!(wait.over(due + TimeDelta::seconds(from_due)), expected);
    }

    #[test]
    fn waits_end_in_order_on_a_runtime_without_timers() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        runtime_without_timers().block_on(async {
            // Both waits run concurrently; the record shows which ended first.
            let (long, short) = (in_ms(200), in_ms(20));
            let tasks = [(long, "long"), (short, "short")].map(|(due, name)| {
                let order = Arc::clone(&order);
                tokio::spawn(async move {
                    let wake = timer().wait_until(due, DateTime::UNIX_EPOCH).await;
                    order.lock().unwrap().push((name, wake));
                })
            });
            for task in tasks {
                task.await.unwrap();
            }
        });
        assert_eq!(
            *order.lock().unwrap(),
            [("short", Wake::Due), ("long", Wake::Due)]
        );
        assert!(started.elapsed() >= Duration::from_millis(190));
    }

    /// Only a new earliest wait wakes the timer thread; a later one
    /// registered while it sleeps (no wakeup) still fires once the earlier
    /// one did, at its own time.
    #[test]
    fn a_later_wait_registered_without_a_wakeup_still_fires() {
        let timer = system_timer();
        assert!(timer.ensure_running(spawn_timer_thread));
        let last = in_ms(50);
        let early = timer.register(until(in_ms(20)));
        let late = timer.register(until(last));
        assert_eq!(wait_fired(&early.slot), Wake::Due);
        assert_eq!(wait_fired(&late.slot), Wake::Due);
        assert!(Utc::now() >= last);
    }

    /// Waiting jobs cost nothing between two events of their own: the clock
    /// is read once per check for all of them, by the timer thread alone, and
    /// no waiting task is polled (one poll per job and minute before).
    #[test]
    fn idle_jobs_are_not_woken_by_the_clock_check() {
        static READINGS: AtomicUsize = AtomicUsize::new(0);
        static POLLS: AtomicUsize = AtomicUsize::new(0);
        let timer = Timer::leaked(
            || {
                READINGS.fetch_add(1, Ordering::SeqCst);
                Utc::now()
            },
            Duration::from_millis(5),
        );
        let hour = in_ms(3_600_000);
        let waits: Vec<_> = (0..20)
            .map(|_| {
                let mut wait = Box::pin(timer.wait_until(hour, DateTime::UNIX_EPOCH));
                poll_fn(move |cx| {
                    POLLS.fetch_add(1, Ordering::SeqCst);
                    wait.as_mut().poll(cx)
                })
            })
            .collect();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let started = Instant::now();
            let tasks: Vec<_> = waits.into_iter().map(tokio::spawn).collect();
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(POLLS.load(Ordering::SeqCst), 20, "one poll to register");
            // The polls read the clock, then one reading per check does for
            // all 20 (twice that is allowed: a check may come early).
            let readings = READINGS.load(Ordering::SeqCst) - 20;
            let checks = started.elapsed().as_millis() / 5 + 1;
            assert!(readings as u128 <= 2 * checks, "{readings} of {checks}");
            for task in tasks {
                task.abort();
            }
        });
    }

    /// The thread never sleeps past the clock check, so a clock that jumps
    /// while everything waits (the machine slept, or it was corrected) is
    /// noticed: forward fires the wait, back to before its floor gives it up.
    #[rstest]
    #[case::forward("2030-01-01T06:00:00Z", Wake::Due)]
    #[case::back("2029-12-31T12:00:00Z", Wake::SetBack)]
    fn a_clock_step_is_noticed_at_the_next_check(#[case] stepped: &str, #[case] expected: Wake) {
        static CLOCKS: [Mutex<DateTime<Utc>>; 2] = [const { Mutex::new(DateTime::UNIX_EPOCH) }; 2];
        let clocks: [fn() -> DateTime<Utc>; 2] =
            [|| *CLOCKS[0].lock().unwrap(), || *CLOCKS[1].lock().unwrap()];
        let of = usize::from(expected == Wake::SetBack);
        let start = utc("2030-01-01T00:00:00Z");
        *CLOCKS[of].lock().unwrap() = start;
        let timer = Timer::leaked(clocks[of], Duration::from_millis(5));
        assert!(timer.ensure_running(spawn_timer_thread));
        let wait = timer.register(Wait {
            due: start + TimeDelta::hours(6),
            floor: start - TimeDelta::hours(3),
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(wait.slot.wake.get(), None);
        *CLOCKS[of].lock().unwrap() = utc(stepped);
        assert_eq!(wait_fired(&wait.slot), expected);
    }

    /// The thread sleeps until the earliest wait is due, however many wait.
    #[test]
    fn the_queue_is_idle_until_its_earliest_wait() {
        let now = utc("2030-01-01T00:00:00Z");
        let timer = system_timer();
        assert_eq!(timer.lock().idle(now), None);
        let _later = timer.register(until(now + TimeDelta::hours(6)));
        let _first = timer.register(until(now + TimeDelta::seconds(3)));
        assert_eq!(timer.lock().idle(now), Some(Duration::from_secs(3)));
        let passed = now + TimeDelta::seconds(4);
        assert_eq!(timer.lock().idle(passed), Some(Duration::ZERO));
    }

    /// A thread start that fails is retried by the next call, and the wait
    /// registered while it was down still fires once the thread runs.
    #[test]
    fn a_failed_timer_thread_start_is_retried_not_cached() {
        let timer = system_timer();
        let mut attempts = 0;
        assert!(!timer.ensure_running(|timer| {
            attempts += 1;
            no_thread(timer)
        }));
        let registration = timer.register(until(Utc::now()));
        assert!(timer.ensure_running(|timer| {
            attempts += 1;
            spawn_timer_thread(timer)
        }));
        assert_eq!(attempts, 2, "the failed start was retried, not cached");
        assert_eq!(wait_fired(&registration.slot), Wake::Due);
        // Once running, further calls never spawn again.
        assert!(timer.ensure_running(|_| panic!("the timer thread was started twice")));
    }

    /// A wait whose thread cannot start (a process at its thread limit)
    /// still ends on time instead of waiting for a thread that never comes.
    #[test]
    fn a_wait_ends_on_time_while_the_thread_cannot_start() {
        let timer = system_timer();
        let due = in_ms(30);
        let wake = runtime_without_timers().block_on(timer.wait_with(no_thread, until(due)));
        assert_eq!(wake, Wake::Due);
        assert!(Utc::now() >= due);
        assert!(!timer.lock().running);
    }

    /// Repeated failed starts latch the diagnostic: the flag is set by the
    /// first one and, once set, is never cleared, not even by a later
    /// successful start (no per-poll log line).
    #[test]
    fn a_failed_start_latches_its_diagnostic_until_the_thread_starts() {
        let timer = system_timer();
        assert!(!timer.lock().start_reported);
        for _ in 0..3 {
            assert!(!timer.ensure_running(no_thread));
        }
        assert!(timer.lock().start_reported);
        assert!(!timer.lock().running);
        assert!(timer.ensure_running(|_| Ok(())));
        assert!(timer.lock().start_reported);
        assert!(timer.lock().running);
    }

    /// A wait for an instant that has passed ends at once, without a thread,
    /// and waits that end while the thread is down leave no entry behind, so
    /// an outage does not accumulate one per wait.
    #[test]
    fn waits_that_ended_without_the_thread_leave_no_entry() {
        let timer = system_timer();
        let runtime = runtime_without_timers();
        for _ in 0..5 {
            let past = until(in_ms(-1));
            assert_eq!(
                runtime.block_on(timer.wait_with(no_thread, past)),
                Wake::Due
            );
        }
        assert!(timer.lock().entries.is_empty());
        assert!(!timer.lock().start_reported, "no start was attempted");
    }

    /// A wait dropped before it is over removes its entry at once.
    #[test]
    fn a_dropped_wait_removes_its_entry() {
        let timer = system_timer();
        let pending = timer.wait_with(no_thread, until(in_ms(3_600_000)));
        assert_eq!(timer.lock().entries.len(), 1);
        drop(pending);
        assert!(timer.lock().entries.is_empty());
    }
}
