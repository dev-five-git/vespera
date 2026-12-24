//! [`Parker`]: a thread's private wake-up flag, kept free of Tokio so it can
//! be model-checked with [loom].  Parked on by a host thread driving a
//! dispatch future itself (`runtime::RuntimeLease::block_on`) and by a
//! request producer waiting for channel space (`streaming/producer.rs`).
//!
//! `std::thread::park` alone is not enough: its token is shared by every
//! piece of code on the thread, so a `park` inside the polled future (a
//! `std::sync::mpsc` receive, a contended `Once` on some platforms) could
//! consume the token our waker set, and the driver would then park with its
//! wake-up lost.  The `notified` flag is ours alone: the driver parks only
//! after swapping it from `false`, and every wake sets it before unparking,
//! so a consumed token only costs a spurious loop (the flag is re-checked),
//! never a lost wake-up.  Tokio's `CachedParkThread` uses its own
//! mutex/condvar parker for the same reason; this one costs one atomic swap
//! per wake (plus the OS unpark only when the flag was clear) and per wait.
//!
//! [loom]: https://docs.rs/loom

#[cfg(all(test, vespera_loom))]
use loom::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
};
#[cfg(not(all(test, vespera_loom)))]
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

thread_local! {
    /// Whether this thread is waiting on a request producer it started (see
    /// [`set_spin_waits`]).  A `const` `Cell`: no destructor, reachable for
    /// the whole life of the thread.
    static SPIN_WAITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tell the driver loop of the current thread (`RuntimeLease::block_on`)
/// whether its waits should spin briefly before parking.
///
/// Set while — and only while — a request producer this thread started is
/// feeding the request body it polls: the next wake-up is then a chunk the
/// producer thread is already reading, typically microseconds away, i.e.
/// less than a park / unpark round trip through the OS (which the producer
/// would pay too, for the `unpark`).  The request body sets it when it starts
/// the producer and clears it when its channel is done; the driver clears it
/// on entry, so a request left behind by an earlier dispatch never leaks into
/// the next one.  On any other thread (a runtime worker polling the body of
/// an async dispatch) nothing reads the flag.
pub fn set_spin_waits(spin: bool) {
    SPIN_WAITS.with(|flag| flag.set(spin));
}

/// Whether the current thread's waits should spin (see [`set_spin_waits`]).
#[cfg(any(test, feature = "runtime"))]
pub fn spin_waits() -> bool {
    SPIN_WAITS.with(std::cell::Cell::get)
}

/// One host thread's wake-up flag (see the module docs).
pub struct Parker {
    notified: AtomicBool,
    thread: thread::Thread,
}

impl Parker {
    /// A parker for the **current** thread (the only one that may [`park`](Self::park)).
    pub fn new() -> Self {
        Self {
            notified: AtomicBool::new(false),
            thread: thread::current(),
        }
    }

    /// Wake the owning thread: its current or next [`park`](Self::park)
    /// returns.  The OS unpark is skipped while a previous wake-up is still
    /// unconsumed — the owner then sees the flag before it would park.
    pub fn unpark(&self) {
        if !self.notified.swap(true, Ordering::AcqRel) {
            self.thread.unpark();
        }
    }

    /// Block the owning thread until [`unpark`](Self::unpark) was called
    /// since the previous `park` returned (immediately when it already was).
    /// `AcqRel`: everything the waker did before waking is visible after.
    pub fn park(&self) {
        while !self.notified.swap(false, Ordering::AcqRel) {
            thread::park();
        }
    }

    /// Watch the flag for as long as `keep_spinning` says (asked once per
    /// spin hint) and report whether a wake was consumed: one that arrives
    /// meanwhile costs neither side a system call — the waker's `unpark`
    /// only sets the flag, and this thread never sleeps.
    #[cfg(any(test, feature = "runtime"))]
    pub fn spin(&self, mut keep_spinning: impl FnMut() -> bool) -> bool {
        loop {
            // A plain load first: the flag's cache line stays shared with the
            // waker until there is something to consume.
            if self.notified.load(Ordering::Relaxed) && self.notified.swap(false, Ordering::AcqRel)
            {
                return true;
            }
            if !keep_spinning() {
                return false;
            }
            spin_hint();
        }
    }

    /// [`park`](Self::park) after a [`spin`](Self::spin).  Same contract as
    /// `park`: it returns only once a wake was consumed.
    #[cfg(test)]
    pub fn park_spinning(&self, keep_spinning: impl FnMut() -> bool) {
        if !self.spin(keep_spinning) {
            self.park();
        }
    }

    /// [`park`](Self::park) for at most `timeout`: `true` when a wake was
    /// consumed, `false` when the time ran out first (nothing is consumed
    /// then, so a wake that lands later is seen by the next wait).  The
    /// clock is read only once the thread is about to sleep.
    #[cfg(all(any(test, feature = "runtime"), not(all(test, vespera_loom))))]
    pub fn park_timeout(&self, timeout: std::time::Duration) -> bool {
        self.park_timeout_by(timeout, std::time::Instant::now)
    }

    /// [`Self::park_timeout`] by the clock `now` (the tests count its reads):
    /// one read when the first sleep ends with the wake, as it usually does.
    #[cfg(all(any(test, feature = "runtime"), not(all(test, vespera_loom))))]
    fn park_timeout_by(
        &self,
        timeout: std::time::Duration,
        now: impl Fn() -> std::time::Instant,
    ) -> bool {
        if self.notified.swap(false, Ordering::AcqRel) {
            return true;
        }
        let started = now();
        let mut left = timeout;
        loop {
            thread::park_timeout(left);
            if self.notified.swap(false, Ordering::AcqRel) {
                return true;
            }
            let Some(rest) = timeout.checked_sub(now() - started) else {
                return false;
            };
            left = rest;
        }
    }

    /// loom has no timed park: the model waits for the wake.
    #[cfg(all(test, vespera_loom))]
    pub fn park_timeout(&self, _timeout: std::time::Duration) -> bool {
        self.park();
        true
    }
}

/// One spin hint (loom's under `--cfg vespera_loom`, a scheduling point of
/// the model).
#[cfg(any(test, feature = "runtime"))]
fn spin_hint() {
    #[cfg(all(test, vespera_loom))]
    loom::hint::spin_loop();
    #[cfg(not(all(test, vespera_loom)))]
    std::hint::spin_loop();
}

impl Default for Parker {
    fn default() -> Self {
        Self::new()
    }
}

impl std::task::Wake for Parker {
    fn wake(self: std::sync::Arc<Self>) {
        self.unpark();
    }

    fn wake_by_ref(self: &std::sync::Arc<Self>) {
        self.unpark();
    }
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_wake_before_the_park_is_not_lost() {
        let parker = Parker::default();
        parker.unpark();
        parker.unpark(); // coalesced: one pending wake-up
        parker.park(); // returns at once
        assert!(!parker.notified.load(Ordering::Acquire));
    }

    /// A `std::thread::park` inside the polled code consumes the OS token
    /// our wake set; the flag still makes the next `park` return.
    #[test]
    fn a_stolen_os_token_cannot_lose_the_wake() {
        let parker = Parker::new();
        parker.unpark();
        std::thread::park(); // a foreign park eats the token
        parker.park(); // must not block: the flag is set
    }

    /// A wake that is already pending (or arrives while spinning) is
    /// consumed without parking.
    #[test]
    fn park_spinning_consumes_a_pending_wake() {
        let parker = Parker::new();
        // An endless spin budget that wakes the parker on its third spin.
        let spins = std::cell::Cell::new(0_u32);
        let spin = || {
            spins.set(spins.get() + 1);
            if spins.get() == 3 {
                parker.unpark();
            }
            true
        };
        // A pending wake is consumed before any spin.
        parker.unpark();
        parker.park_spinning(&spin);
        assert!(!parker.notified.load(Ordering::Acquire));
        assert_eq!(spins.get(), 0);
        // A wake that lands while spinning is consumed without parking (the
        // budget never runs out: the test would hang in `park`).
        parker.park_spinning(&spin);
        assert_eq!(spins.get(), 3);
    }

    /// Once the spins are used up the thread parks, and a later wake still
    /// releases it.
    #[test]
    fn park_spinning_parks_after_the_spins() {
        let parker = Arc::new(Parker::new());
        let woken = Arc::new(AtomicUsize::new(0));
        let waker = std::thread::spawn({
            let parker = Arc::clone(&parker);
            let woken = Arc::clone(&woken);
            move || {
                std::thread::sleep(Duration::from_millis(20));
                woken.store(1, Ordering::Release);
                parker.unpark();
            }
        });
        let mut spins = 4;
        parker.park_spinning(|| {
            spins -= 1;
            spins > 0
        });
        assert_eq!(woken.load(Ordering::Acquire), 1, "parked until woken");
        waker.join().unwrap();
    }

    /// A timed park consumes a pending or a late wake, and gives up without
    /// consuming anything when none comes.
    #[test]
    fn park_timeout_reports_whether_a_wake_was_consumed() {
        let parker = Arc::new(Parker::new());
        parker.unpark();
        assert!(parker.park_timeout(Duration::ZERO), "pending wake");
        assert!(!parker.park_timeout(Duration::ZERO), "no time, no wake");
        let started = std::time::Instant::now();
        assert!(!parker.park_timeout(Duration::from_millis(20)));
        assert!(started.elapsed() >= Duration::from_millis(20));
        // A foreign unpark (the OS token alone) is not a wake.
        std::thread::current().unpark();
        assert!(!parker.park_timeout(Duration::from_millis(5)));
        let waker = std::thread::spawn({
            let parker = Arc::clone(&parker);
            move || {
                std::thread::sleep(Duration::from_millis(20));
                parker.unpark();
            }
        });
        assert!(parker.park_timeout(Duration::from_secs(60)), "late wake");
        waker.join().unwrap();
    }

    /// The clock is read once when the first sleep ends with the wake, again
    /// only after a sleep that did not, and never for a wake already there.
    #[test]
    fn park_timeout_reads_the_clock_once_when_woken() {
        const PATIENCE: Duration = Duration::from_secs(60);
        let parker = Parker::new();
        let started = std::time::Instant::now();
        let reads = std::cell::Cell::new(0_u32);
        // Every look at this clock is a minute after the one before.
        let clock = || {
            reads.set(reads.get() + 1);
            started + PATIENCE * reads.get()
        };
        parker.unpark();
        assert!(parker.park_timeout_by(PATIENCE, clock));
        assert_eq!(reads.replace(0), 0);
        // The wake lands between the look at the flag and the sleep.
        let woken = parker.park_timeout_by(PATIENCE, || {
            parker.unpark();
            clock()
        });
        assert!(woken);
        assert_eq!(reads.replace(0), 1);
        // The OS token alone ends the sleeps: no wake until the time is up.
        let woken = parker.park_timeout_by(PATIENCE, || {
            std::thread::current().unpark();
            clock()
        });
        assert!(!woken);
        assert_eq!(reads.get(), 3, "start, exactly the patience, past it");
    }

    /// The spin request is the thread's own.
    #[test]
    fn the_spin_request_is_per_thread() {
        assert!(!spin_waits());
        set_spin_waits(true);
        assert!(spin_waits());
        assert!(
            !std::thread::spawn(spin_waits).join().unwrap(),
            "another thread has its own flag"
        );
        set_spin_waits(false);
        assert!(!spin_waits());
    }

    #[test]
    fn a_wake_from_another_thread_unblocks_the_park() {
        let parker = Arc::new(Parker::new());
        let woken = Arc::new(AtomicUsize::new(0));
        let waker = std::thread::spawn({
            let parker = Arc::clone(&parker);
            let woken = Arc::clone(&woken);
            move || {
                std::thread::sleep(Duration::from_millis(20));
                woken.store(1, Ordering::Release);
                std::task::Waker::from(parker).wake();
            }
        });
        parker.park();
        assert_eq!(woken.load(Ordering::Acquire), 1, "parked until woken");
        waker.join().unwrap();
        // `wake_by_ref` takes the same path.
        let by_ref = std::task::Waker::from(Arc::clone(&parker));
        by_ref.wake_by_ref();
        parker.park();
    }
}

/// loom model: `RUSTFLAGS="--cfg vespera_loom" cargo test --release -p
/// vespera_inprocess --features runtime --lib loom_`.
#[cfg(all(test, vespera_loom))]
mod loom_tests {
    use loom::cell::UnsafeCell;
    use loom::sync::Arc;

    use super::*;

    /// What a waker wrote before waking is visible once `park` returns: the
    /// owner reads the cell right after one `park` (loom reports a data race
    /// otherwise, and a deadlock if the wake were lost).
    #[test]
    fn loom_parker_publishes_the_wakers_writes() {
        loom::model(|| {
            let parker = Arc::new(Parker::new());
            let data = Arc::new(UnsafeCell::new(0_u32));
            let waker = {
                let parker = Arc::clone(&parker);
                let data = Arc::clone(&data);
                thread::spawn(move || {
                    // SAFETY: loom-checked; the owner reads only after the
                    // `park` this `unpark` releases.
                    data.with_mut(|d| unsafe { *d = 1 });
                    parker.unpark();
                })
            };
            parker.park();
            // SAFETY: as above.
            assert_eq!(data.with(|d| unsafe { *d }), 1);
            waker.join().unwrap();
        });
    }

    /// The spinning park keeps `park`'s contract: an owner looping "check,
    /// spin, park" is released by a wake landing before the spin, between two
    /// spins, or after it parked (loom reports a deadlock otherwise).
    #[test]
    fn loom_spinning_park_never_loses_a_wake() {
        use loom::sync::atomic::AtomicUsize;
        loom::model(|| {
            let done = Arc::new(AtomicUsize::new(0));
            let (parker_tx, parker_rx) = loom::sync::mpsc::channel();
            let owner = {
                let done = Arc::clone(&done);
                thread::spawn(move || {
                    let parker = Arc::new(Parker::new());
                    parker_tx.send(Arc::clone(&parker)).unwrap();
                    while done.load(Ordering::Relaxed) < 1 {
                        let mut spins = 2;
                        parker.park_spinning(|| {
                            spins -= 1;
                            spins > 0
                        });
                    }
                })
            };
            let parker = parker_rx.recv().unwrap();
            done.fetch_add(1, Ordering::Relaxed);
            parker.unpark();
            owner.join().unwrap();
        });
    }

    /// The host driver's waits once its spin backs off: the owner alternates
    /// a spinning wait and a plain park (a skipped spin), two wakers race it,
    /// and no wake is lost at either kind of wait or between them.
    #[test]
    fn loom_backed_off_spin_never_loses_a_wake() {
        use loom::sync::atomic::AtomicUsize;
        loom::model(|| {
            let done = Arc::new(AtomicUsize::new(0));
            let (parker_tx, parker_rx) = loom::sync::mpsc::channel();
            let owner = {
                let done = Arc::clone(&done);
                thread::spawn(move || {
                    let parker = Arc::new(Parker::new());
                    parker_tx.send(Arc::clone(&parker)).unwrap();
                    let mut spin = true;
                    while done.load(Ordering::Relaxed) < 2 {
                        if spin {
                            let mut spins = 2;
                            parker.park_spinning(|| {
                                spins -= 1;
                                spins > 0
                            });
                        } else {
                            parker.park();
                        }
                        spin = !spin;
                    }
                })
            };
            let parker = parker_rx.recv().unwrap();
            let waker = {
                let parker = Arc::clone(&parker);
                let done = Arc::clone(&done);
                thread::spawn(move || {
                    done.fetch_add(1, Ordering::Relaxed);
                    parker.unpark();
                })
            };
            done.fetch_add(1, Ordering::Relaxed);
            parker.unpark();
            owner.join().unwrap();
            waker.join().unwrap();
        });
    }

    /// The host driver keeps its parker and the `Waker` over it in a
    /// thread-local, and hands clones of the waker to whatever it polls.  A
    /// clone outlives the thread: it is woken while the owner is exiting
    /// (its thread-local copies being dropped) and after it is gone, from
    /// two threads.  The parker stays alive through the clone, and unparking
    /// a thread that has exited is harmless.
    #[test]
    fn loom_cached_waker_outlives_its_thread() {
        loom::model(|| {
            let (waker_tx, waker_rx) = loom::sync::mpsc::channel();
            let owner = thread::spawn(move || {
                // What the thread-local holds (`std` `Arc`: `Wake` needs it).
                let parker = std::sync::Arc::new(Parker::new());
                let waker = std::task::Waker::from(std::sync::Arc::clone(&parker));
                waker_tx.send(waker.clone()).unwrap();
                parker.park();
                // The thread exits here: both copies are dropped.
            });
            let waker = waker_rx.recv().unwrap();
            // Releases the owner's one park; the rest race its exit.
            waker.wake_by_ref();
            let late = {
                let waker = waker.clone();
                thread::spawn(move || {
                    waker.wake_by_ref();
                    waker.wake();
                })
            };
            waker.wake();
            owner.join().unwrap();
            late.join().unwrap();
        });
    }

    /// Two wakers racing the parked owner, which loops "check, park" like
    /// the driver loops "poll, park": it never sleeps through a wake (loom
    /// reports a deadlock if every thread blocks), whether the second wake
    /// finds the flag still set (OS unpark skipped) or already consumed.
    #[test]
    fn loom_parker_never_loses_a_wake() {
        use loom::sync::atomic::AtomicUsize;
        // The owner is a spawned thread and the model thread one of the two
        // wakers: loom's `park` shares its notification with `join`, so an
        // owner that joined a waker could see a late unpark land in that join.
        loom::model(|| {
            let done = Arc::new(AtomicUsize::new(0));
            let (parker_tx, parker_rx) = loom::sync::mpsc::channel();
            let owner = {
                let done = Arc::clone(&done);
                thread::spawn(move || {
                    let parker = Arc::new(Parker::new());
                    parker_tx.send(Arc::clone(&parker)).unwrap();
                    while done.load(Ordering::Relaxed) < 2 {
                        parker.park();
                    }
                })
            };
            let parker = parker_rx.recv().unwrap();
            let waker = {
                let parker = Arc::clone(&parker);
                let done = Arc::clone(&done);
                thread::spawn(move || {
                    done.fetch_add(1, Ordering::Relaxed);
                    parker.unpark();
                })
            };
            done.fetch_add(1, Ordering::Relaxed);
            parker.unpark();
            owner.join().unwrap();
            waker.join().unwrap();
        });
    }
}
