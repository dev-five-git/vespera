//! [`LeaseGate`]: the shared runtime's in-flight dispatch count and its
//! shut-down flag, kept free of Tokio so it can be model-checked with
//! [loom].
//!
//! The count is **striped**: [`STRIPES`] words, each alone on its cache
//! line(s), every word carrying its own share of the count plus a copy of the
//! shut-down bit.  A host thread always enters through the same stripe (a
//! per-thread index), so concurrent dispatches from different threads touch
//! different lines instead of bouncing one process-wide word between every
//! core (two RMWs per dispatch: enter and exit).  A lease remembers its
//! stripe, so a lease moved to and dropped on another thread (a spawned
//! task) decrements the word it incremented.
//!
//! Per stripe the protocol is the single-word one: a dispatch enters with a
//! `fetch_add` that also observes that word's shut-down bit, shutdown closes
//! with a `fetch_or` on it.  Both RMWs hit the same location, so coherence
//! alone orders them: either the dispatch saw the bit (and backs out) or the
//! close came later in that word's modification order and every later read
//! of the word by the closer sees the dispatch counted.  `close` sets the bit
//! on every stripe, stripe 0 first, before the drain reads any of them; a
//! closed stripe's count only falls (a refused entry's transient `+1` is
//! backed out at once), so a drain that read 0 on a stripe can never be
//! contradicted by a later lease on it, and goes on to the next one
//! ([`LeaseGate::first_live`]).  No `SeqCst` store→load ordering
//! across two variables is needed (loom models `SeqCst` accesses only as
//! `AcqRel`, so a Dekker protocol could not be checked there).
//!
//! [`LeaseGate::is_closed`] reads stripe 0: a refused dispatch read the bit
//! from its stripe's `fetch_or`, which the closer issued after stripe 0's
//! (release / acquire), so it then also sees stripe 0 closed.
//!
//! Under `--cfg vespera_loom` the unit-test build takes its atomics from
//! `loom` (a custom cfg rather than `loom` itself: Tokio and other
//! dependencies change behaviour under `cfg(loom)` and expect their own loom
//! dev-dependency).  Only the `loom_*` tests are meaningful in that build; a
//! non-test build (this crate as a dependency) always uses `std` atomics.
//!
//! [loom]: https://docs.rs/loom

#[cfg(all(test, vespera_loom))]
use loom::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(all(test, vespera_loom)))]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Shut-down bit of every stripe word; the low bits count that stripe's
/// leases.
const CLOSED: usize = 1 << (usize::BITS - 1);

/// Number of count stripes (a power of two).  64 × 128 B = 8 KiB of statics.
///
/// Threads get their stripe round-robin, so of the threads that run at one
/// moment some share a stripe, and those bounce its line on every dispatch:
/// with 24 of a 200-thread pool on the CPUs, 77 % of them share one of 16
/// stripes, 23 % one of 64.
#[cfg(not(all(test, vespera_loom)))]
pub const STRIPES: usize = 64;
/// The loom models check the protocol on two stripes (dispatchers on
/// different stripes racing the closer); more only multiplies the state
/// space with identical interleavings.
#[cfg(all(test, vespera_loom))]
pub const STRIPES: usize = 2;

/// One stripe word alone on its cache line(s): 128 B covers the
/// adjacent-line prefetch pair of current x86 / Apple cores.
#[repr(align(128))]
struct Stripe(AtomicUsize);

/// In-flight lease count + shut-down flag, striped (see the module docs).
pub struct LeaseGate {
    stripes: [Stripe; STRIPES],
}

impl LeaseGate {
    #[cfg(not(all(test, vespera_loom)))]
    pub const fn new() -> Self {
        Self {
            stripes: [const { Stripe(AtomicUsize::new(0)) }; STRIPES],
        }
    }

    #[cfg(all(test, vespera_loom))]
    pub fn new() -> Self {
        Self {
            stripes: std::array::from_fn(|_| Stripe(AtomicUsize::new(0))),
        }
    }

    /// Count one lease on `stripe` (any value; reduced modulo [`STRIPES`]),
    /// or refuse (`None`, nothing counted) once closed.  `Some` carries the
    /// stripe to hand back to [`LeaseGate::exit`].
    pub fn try_enter(&self, stripe: usize) -> Option<usize> {
        let stripe = stripe % STRIPES;
        // The RMW's position in the word's modification order decides the
        // race with `close`; `Acquire` orders a refused dispatch after it.
        if self.stripes[stripe].0.fetch_add(1, Ordering::Acquire) & CLOSED == 0 {
            return Some(stripe);
        }
        self.exit(stripe);
        None
    }

    /// Release one lease counted on `stripe` by [`LeaseGate::try_enter`].
    /// `Release` so a drain that observes the count reach zero also observes
    /// the work the lease covered.
    pub fn exit(&self, stripe: usize) {
        self.stripes[stripe % STRIPES]
            .0
            .fetch_sub(1, Ordering::Release);
    }

    /// Close the gate: later [`LeaseGate::try_enter`] calls are refused.
    /// Returns `false` when it was already closed (stripe 0 decides; a
    /// concurrent second closer still sets every bit, which is idempotent).
    pub fn close(&self) -> bool {
        let first = self.stripes[0].0.fetch_or(CLOSED, Ordering::AcqRel) & CLOSED == 0;
        for stripe in &self.stripes[1..] {
            stripe.0.fetch_or(CLOSED, Ordering::AcqRel);
        }
        first
    }

    /// Whether [`LeaseGate::close`] ran (see the module docs).
    pub fn is_closed(&self) -> bool {
        self.stripes[0].0.load(Ordering::Acquire) & CLOSED != 0
    }

    /// The first stripe at or after `from` that still counts a lease;
    /// [`STRIPES`] when none does.  The drain of a closed gate goes on from
    /// the stripe returned here: one it saw at zero stays drained (see the
    /// module docs).  So it need not find ALL of them at zero in one look,
    /// which the refused dispatches of a busy host (a transient `+1` each)
    /// could deny it again and again.  `Acquire`: see [`LeaseGate::exit`].
    pub fn first_live(&self, from: usize) -> usize {
        (from..STRIPES)
            .find(|&stripe| self.stripes[stripe].0.load(Ordering::Acquire) & !CLOSED != 0)
            .unwrap_or(STRIPES)
    }

    /// Live leases (claims included), summed over the stripes.
    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        self.stripes
            .iter()
            .map(|stripe| stripe.0.load(Ordering::Acquire) & !CLOSED)
            .fold(0, usize::wrapping_add)
    }

    /// Count a lease on `stripe` WITHOUT checking the flag (tests: hold the
    /// drain open).
    #[cfg(test)]
    pub fn force_enter(&self, stripe: usize) {
        self.stripes[stripe % STRIPES]
            .0
            .fetch_add(1, Ordering::Acquire);
    }
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use super::*;

    #[test]
    fn gate_counts_refuses_after_close_and_closes_once() {
        let gate = LeaseGate::new();
        assert_eq!(gate.try_enter(3), Some(3));
        assert_eq!(gate.try_enter(STRIPES + 5), Some(5), "reduced modulo");
        assert_eq!(gate.in_flight(), 2);
        assert!(!gate.is_closed());
        assert!(gate.close());
        assert!(!gate.close(), "second close reports already closed");
        assert!(gate.is_closed());
        for stripe in 0..STRIPES {
            assert_eq!(gate.try_enter(stripe), None, "every stripe is closed");
        }
        assert_eq!(gate.in_flight(), 2, "a refusal leaves no count behind");
        gate.exit(3);
        gate.exit(5);
        assert_eq!(gate.in_flight(), 0);
        assert!(gate.is_closed(), "draining keeps the flag");
    }

    /// A stripe the drain saw at zero is not looked at again: a refused
    /// dispatch caught there between its `+1` and its `-1` does not hold the
    /// drain up.
    #[test]
    fn a_drained_stripe_stays_drained() {
        let gate = LeaseGate::new();
        assert_eq!(gate.try_enter(2), Some(2));
        assert!(gate.close());
        assert_eq!(gate.first_live(0), 2, "one lease left");
        gate.exit(2);
        gate.force_enter(1);
        assert_eq!(gate.in_flight(), 1, "a refusal under way");
        assert_eq!(gate.first_live(2), STRIPES, "drained all the same");
        gate.exit(1);
        assert_eq!(gate.first_live(0), STRIPES);
    }

    #[test]
    fn stripes_sit_on_their_own_cache_lines() {
        assert_eq!(std::mem::align_of::<Stripe>(), 128);
        assert_eq!(std::mem::size_of::<LeaseGate>(), 128 * STRIPES);
    }
}

/// loom models: `RUSTFLAGS="--cfg vespera_loom" cargo test --release -p
/// vespera_inprocess --features runtime --lib loom_` (CI bounds
/// `LOOM_MAX_PREEMPTIONS`).
#[cfg(all(test, vespera_loom))]
mod loom_tests {
    use loom::cell::UnsafeCell;
    use loom::sync::Arc;
    use loom::thread;

    use super::*;

    /// Wait (yielding to the model scheduler) until no lease is live, stripe
    /// by stripe like `drain_in_flight`.
    fn drain(gate: &LeaseGate) {
        let mut live = gate.first_live(0);
        while live != STRIPES {
            thread::yield_now();
            live = gate.first_live(live);
        }
    }

    /// The shutdown contract: a dispatch is either refused or fully
    /// covered by the drain — the work it did under its lease
    /// happens-before the drain completing.  loom's `UnsafeCell` reports a
    /// data race if the drain could finish while an admitted dispatch is
    /// still (or invisibly) writing.  Two dispatchers on DIFFERENT stripes
    /// (0 and 1, so the closer's per-stripe order matters), one cell each;
    /// a refused dispatch must also see the gate closed.
    #[test]
    fn loom_drain_waits_for_every_admitted_dispatch() {
        loom::model(|| {
            let gate = Arc::new(LeaseGate::new());
            let cells = [
                Arc::new(UnsafeCell::new(0_u32)),
                Arc::new(UnsafeCell::new(0_u32)),
            ];

            let dispatchers: Vec<_> = cells
                .iter()
                .enumerate()
                .map(|(stripe, work)| {
                    let gate = Arc::clone(&gate);
                    let work = Arc::clone(work);
                    thread::spawn(move || {
                        let Some(stripe) = gate.try_enter(stripe) else {
                            assert!(gate.is_closed(), "a refusal implies is_closed");
                            return false;
                        };
                        // SAFETY: loom-checked — no other access may race this.
                        work.with_mut(|w| unsafe { *w = 1 });
                        gate.exit(stripe);
                        true
                    })
                })
                .collect();

            assert!(gate.close());
            drain(&gate);
            // After the drain no admitted dispatch may still be running, so
            // these reads must not race with the writes above.
            // SAFETY: loom-checked, as above.
            let seen = cells.map(|work| work.with(|w| unsafe { *w }));

            for (dispatcher, seen) in dispatchers.into_iter().zip(seen) {
                let admitted = dispatcher.join().unwrap();
                assert_eq!(
                    seen,
                    u32::from(admitted),
                    "drain missed an admitted dispatch"
                );
            }
            assert_eq!(gate.try_enter(0), None, "closed gate refuses");
            assert_eq!(gate.try_enter(1), None, "closed gate refuses");
            assert_eq!(gate.in_flight(), 0, "no lease leaks");
        });
    }

    /// A lease taken on stripe 1 and dropped on ANOTHER thread (a spawned
    /// task) decrements stripe 1: the drain never reads zero while it is
    /// live, and the count ends at zero.
    #[test]
    fn loom_a_lease_dropped_on_another_thread_releases_its_stripe() {
        loom::model(|| {
            let gate = Arc::new(LeaseGate::new());
            let work = Arc::new(UnsafeCell::new(0_u32));
            let entered = gate.try_enter(1);
            let mover = {
                let gate = Arc::clone(&gate);
                let work = Arc::clone(&work);
                thread::spawn(move || {
                    if let Some(stripe) = entered {
                        // SAFETY: loom-checked — the drain reads after.
                        work.with_mut(|w| unsafe { *w = 1 });
                        gate.exit(stripe);
                    }
                })
            };
            assert!(gate.close());
            drain(&gate);
            // SAFETY: loom-checked, as above.
            assert_eq!(work.with(|w| unsafe { *w }), 1, "the lease was admitted");
            mover.join().unwrap();
            assert_eq!(gate.in_flight(), 0);
        });
    }

    /// A dispatcher racing two closers: exactly one close wins, a
    /// refused entry backs out its count, and the words end at closed + 0.
    #[test]
    fn loom_racing_enters_and_closes_leave_no_count() {
        loom::model(|| {
            let gate = Arc::new(LeaseGate::new());
            let a = {
                let gate = Arc::clone(&gate);
                thread::spawn(move || {
                    if let Some(stripe) = gate.try_enter(1) {
                        gate.exit(stripe);
                    }
                })
            };
            let closer = {
                let gate = Arc::clone(&gate);
                thread::spawn(move || gate.close())
            };
            let first = gate.close();
            a.join().unwrap();
            let second = closer.join().unwrap();
            assert!(first ^ second, "exactly one close reports the transition");
            assert!(gate.is_closed());
            assert_eq!(gate.in_flight(), 0);
        });
    }
}
