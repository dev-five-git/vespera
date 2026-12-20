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

    /// The bidirectional producer's finish protocol (`streaming/shared.rs`
    /// `BidiShared::{register_producer, finish}` + `streaming/producer.rs`
    /// `send_frame`), with the channel reduced to a "space" flag that the
    /// consumer sets and wakes the parker for, like the channel's waker:
    ///
    /// - producer: register its parker under the slot mutex, then loop
    ///   `space? → sent; finished? → gave up; park`;
    /// - finisher: under the slot mutex store `finished` and take the
    ///   registered parker; outside it, unpark;
    /// - consumer: make space, wake the parker.
    ///
    /// Every interleaving ends with the producer returning (loom reports a
    /// deadlock otherwise), whichever of finish / space comes first, and
    /// whether the finish runs before or after the registration.
    #[test]
    fn loom_finish_racing_a_blocked_send_never_loses_the_wake() {
        use loom::sync::Mutex;
        use loom::sync::atomic::{AtomicBool, Ordering};

        struct Shared {
            finished: AtomicBool,
            space: AtomicBool,
            slot: Mutex<Option<Arc<Parker>>>,
        }

        loom::model(|| {
            let shared = Arc::new(Shared {
                finished: AtomicBool::new(false),
                space: AtomicBool::new(false),
                slot: Mutex::new(None),
            });
            let producer = {
                let shared = Arc::clone(&shared);
                thread::spawn(move || {
                    let parker = Arc::new(Parker::new());
                    *shared.slot.lock().unwrap() = Some(Arc::clone(&parker));
                    loop {
                        if shared.space.load(Ordering::Acquire) {
                            return true;
                        }
                        if shared.finished.load(Ordering::Acquire) {
                            return false;
                        }
                        parker.park();
                    }
                })
            };
            let consumer = {
                let shared = Arc::clone(&shared);
                thread::spawn(move || {
                    shared.space.store(true, Ordering::Release);
                    // The channel wakes the waker it holds: the parker, once
                    // registered (a send before registration never waits).
                    let parker = shared.slot.lock().unwrap().clone();
                    if let Some(parker) = parker {
                        parker.unpark();
                    }
                })
            };
            let parker = {
                let mut slot = shared.slot.lock().unwrap();
                shared.finished.store(true, Ordering::Release);
                slot.take()
            };
            if let Some(parker) = parker {
                parker.unpark();
            }
            producer.join().unwrap();
            consumer.join().unwrap();
        });
    }
}
