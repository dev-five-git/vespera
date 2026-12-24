//! [`BidiShared`]: everything one bidirectional dispatch shares between its
//! request [`ChannelBody`](super::producer::ChannelBody), the blocking
//! request producer, the dispatcher and the request-source closer — in ONE
//! allocation (it used to be four `Arc`s: the producer handle, the cap
//! latch, the clean-end flag and the inline-pull state).
//!
//! # Finish protocol
//!
//! [`BidiShared::finish`] marks the dispatch finished: a body that outlived
//! it (moved into a detached task) never reads the host source again.  Every
//! party that may be waiting registers itself in [`ProducerSlot`] **under the
//! slot mutex**, and `finish` sets `finished` and takes the registrations
//! under that same mutex, then wakes them outside it:
//!
//! - the producer thread registers its [`Parker`] once, before its first wait
//!   ([`BidiShared::register_producer`]).  A send on a full channel polls
//!   the channel, re-checks `finished`, then parks; `finish` stores
//!   `finished` before it unparks.  Either the registration came first (then
//!   `finish` sees the parker and unparks it after the store: the park
//!   returns at once or is interrupted, and the re-check sees `finished` —
//!   `unpark` happens-before the return of the `park` it releases) or the
//!   `finish` came first (then the registration's lock acquisition is ordered
//!   after `finish`'s unlock, so every later `finished` check reads `true`).
//!   No wake-up can be lost, and a back-pressured chunk costs no allocation
//!   and no lock beyond the channel's own;
//! - a body waiting for a producer slot parks its waker
//!   ([`BidiShared::park_slot_waiter`]) and re-checks `finished` the same way.

// The mutex and the flags of the finish protocol swap to loom's under
// `--cfg vespera_loom` (unit-test build only), so the `loom_*` model at the
// end of this file checks the protocol on the real type.
#[cfg(all(test, vespera_loom))]
use loom::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use std::sync::{Arc, PoisonError};
#[cfg(not(all(test, vespera_loom)))]
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use std::task::Waker;

use crate::park::Parker;

/// The mutable part of [`BidiShared`], under one mutex (see the module docs).
#[derive(Default)]
pub(super) struct ProducerSlot {
    /// The spawned producer task, once started.
    pub(super) handle: Option<tokio::task::JoinHandle<()>>,
    /// The producer thread's wake-up flag, registered at its first wait.
    parker: Option<Arc<Parker>>,
    /// Waker of a body parked waiting for a producer slot.
    slot_waiter: Option<Waker>,
}

/// Shared state of one bidirectional dispatch (see the module docs).
#[derive(Default)]
pub(super) struct BidiShared {
    /// Inline pulls are allowed only while set: cleared once the handler
    /// returned its response, never set when a dispatch timeout is armed.
    pub(super) open: AtomicBool,
    /// The request source was pulled inline at least once.
    pub(super) touched: AtomicBool,
    /// The dispatch finished: a body that outlived it never reads again.
    finished: AtomicBool,
    /// Latched when the received request body exceeded the streaming cap.
    pub(super) limit_exceeded: AtomicBool,
    /// Set by the producer ONLY when the host reported a clean
    /// [`RequestChunk::End`](super::RequestChunk::End): a channel that closes
    /// without it is an aborted upload, never a clean EOF.
    pub(super) clean_end: AtomicBool,
    slot: Mutex<ProducerSlot>,
}

impl BidiShared {
    pub(super) fn new(open: bool) -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(open),
            ..Self::default()
        })
    }

    pub(super) fn lock_slot(&self) -> MutexGuard<'_, ProducerSlot> {
        // A poison only means a prior holder panicked while tearing down; the
        // guarded state is still structurally valid.
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The dispatch returned (or is unwinding): no further source reads,
    /// inline or through a producer.  Wakes a producer waiting for channel
    /// space and a body waiting for a producer slot.  Returns whether the
    /// producer was started — decided under the slot lock, the lock a
    /// producer start holds while it checks `finished` and spawns, so a
    /// producer is either started (and reported here) or never started.
    pub(super) fn finish(&self) -> bool {
        let (started, parker, waiter) = {
            let mut slot = self.lock_slot();
            self.open.store(false, Ordering::Release);
            self.finished.store(true, Ordering::Release);
            (
                slot.handle.is_some(),
                slot.parker.take(),
                slot.slot_waiter.take(),
            )
        };
        // Woken outside the lock: a waker may re-enter it.
        if let Some(parker) = parker {
            parker.unpark();
        }
        if let Some(waiter) = waiter {
            waiter.wake();
        }
        started
    }

    /// Register the producer thread's parker (once, before it first waits).  The
    /// caller checks [`BidiShared::finished`] afterwards (see the module docs).
    pub(super) fn register_producer(&self, parker: &Arc<Parker>) {
        self.lock_slot().parker = Some(Arc::clone(parker));
    }

    /// Remembers `waker` as the parked slot waiter.  The caller stores it
    /// before re-checking [`BidiShared::finished`], so a finish racing the
    /// check either sees the waker (and wakes it) or is seen by the check.
    pub(super) fn park_slot_waiter(&self, waker: &Waker) {
        let mut slot = self.lock_slot();
        match &mut slot.slot_waiter {
            Some(parked) => parked.clone_from(waker),
            empty @ None => *empty = Some(waker.clone()),
        }
    }

    /// Whether [`BidiShared::finish`] ran.
    pub(super) fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// The producer thread's wait (see the module docs): poll `ready` —
    /// which leaves the thread's waker with whatever it waits for — then
    /// re-check `finished`, then park on `parker` (the one registered with
    /// [`BidiShared::register_producer`]), until `ready` yields a value
    /// (`Some`) or the dispatch finished (`None`).
    pub(super) fn wait_unless_finished<T>(
        &self,
        parker: &Parker,
        mut ready: impl FnMut() -> Option<T>,
    ) -> Option<T> {
        loop {
            if let Some(value) = ready() {
                return Some(value);
            }
            // Checked after `ready` left our waker behind and before
            // parking: `finish` stores the flag, then unparks.
            if self.finished() {
                return None;
            }
            parker.park();
        }
    }

    /// The handler returned: no further inline pulls.
    pub(super) fn close(&self) {
        self.open.store(false, Ordering::Release);
    }

    /// Whether the request source was pulled inline — the closer then
    /// closes it after the response like a started producer's source.
    pub(super) fn touched(&self) -> bool {
        self.touched.load(Ordering::Acquire)
    }
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use std::{sync::mpsc, task::Wake, time::Duration};

    use super::*;

    /// A waker that re-enters the slot lock when woken, the way a task
    /// re-parking itself from inside its own wake would.
    struct ReparkOnWake(Arc<BidiShared>);

    impl Wake for ReparkOnWake {
        fn wake(self: Arc<Self>) {
            self.0.park_slot_waiter(Waker::noop());
        }
    }

    #[test]
    fn finish_wakes_the_parked_waiter_outside_the_slot_lock() {
        let state = BidiShared::new(true);
        state.park_slot_waiter(Waker::noop());
        // A second park replaces the first waker in place.
        state.park_slot_waiter(&Waker::from(Arc::new(ReparkOnWake(Arc::clone(&state)))));
        // Without the fix `finish` wakes under the slot lock, so the re-park
        // deadlocks; the worker thread then never reports back.
        let (done_tx, done_rx) = mpsc::channel();
        let worker = Arc::clone(&state);
        std::thread::spawn(move || {
            assert!(!worker.finish(), "no producer was started");
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("finish must not deadlock when the waker re-parks");
        assert!(state.finished());
        assert!(!state.open.load(Ordering::Acquire));
    }

    /// A registered producer parker is unparked by `finish` (after the
    /// store), so a producer parked on a full channel wakes and sees it.
    #[test]
    fn finish_unparks_the_registered_producer() {
        let state = BidiShared::new(false);
        let (ready_tx, ready_rx) = mpsc::channel();
        let producer = std::thread::spawn({
            let state = Arc::clone(&state);
            move || {
                let parker = Arc::new(Parker::new());
                state.register_producer(&parker);
                ready_tx.send(()).unwrap();
                while !state.finished() {
                    parker.park();
                }
            }
        });
        ready_rx.recv().unwrap();
        state.finish();
        producer.join().unwrap();
    }
}

/// loom models: `RUSTFLAGS="--cfg vespera_loom" cargo test --release -p
/// vespera_inprocess --features runtime --lib loom_`.
#[cfg(all(test, vespera_loom))]
mod loom_tests {
    use loom::thread;

    use super::*;

    /// The "channel" of the models: a space flag and the waker a pending
    /// `reserve` poll leaves behind.
    struct Channel {
        space: AtomicBool,
        waker: Mutex<Option<Arc<Parker>>>,
    }

    /// The producer side on the real [`BidiShared`]: register the parker,
    /// then run the wait `send_frame` runs — each `ready` poll leaves the
    /// waker with the channel first, like a `reserve` poll does.  Returns
    /// whether the frame was "sent"; a producer that gave up did so only
    /// after `finish` ran.
    fn produce(shared: &BidiShared, channel: &Channel) -> bool {
        let parker = Arc::new(Parker::new());
        shared.register_producer(&parker);
        let sent = shared.wait_unless_finished(&parker, || {
            *channel.waker.lock().unwrap() = Some(Arc::clone(&parker));
            channel.space.load(Ordering::Acquire).then_some(())
        });
        assert!(sent.is_some() || shared.finished());
        sent.is_some()
    }

    fn channel() -> Arc<Channel> {
        Arc::new(Channel {
            space: AtomicBool::new(false),
            waker: Mutex::new(None),
        })
    }

    /// A body that outlived its dispatch: the channel is full and nobody
    /// will ever make space, so `finish` is the ONLY wake-up the blocked
    /// producer gets.  Whether it runs before the registration, between the
    /// registration and the `finished` check, or after the producer parked,
    /// the producer returns (loom reports a deadlock otherwise) — and gives
    /// up, since space never came.
    #[test]
    fn loom_finish_alone_releases_a_blocked_send() {
        loom::model(|| {
            let shared = BidiShared::new(false);
            let channel = channel();
            let producer = {
                let shared = Arc::clone(&shared);
                thread::spawn(move || produce(&shared, &channel))
            };
            assert!(!shared.finish(), "no producer task handle in the model");
            assert!(!producer.join().unwrap(), "no space: the send gave up");
        });
    }

    /// The same with a consumer that makes space and wakes the waker the
    /// channel holds, racing the finish: the producer returns in every
    /// interleaving, whichever of the two wake-ups comes first.
    #[test]
    fn loom_finish_racing_a_blocked_send_never_loses_the_wake() {
        loom::model(|| {
            let shared = BidiShared::new(false);
            let channel = channel();
            let producer = {
                let shared = Arc::clone(&shared);
                let channel = Arc::clone(&channel);
                thread::spawn(move || produce(&shared, &channel))
            };
            let consumer = thread::spawn(move || {
                channel.space.store(true, Ordering::Release);
                let waker = channel.waker.lock().unwrap().take();
                if let Some(parker) = waker {
                    parker.unpark();
                }
            });
            shared.finish();
            producer.join().unwrap();
            consumer.join().unwrap();
        });
    }
}
