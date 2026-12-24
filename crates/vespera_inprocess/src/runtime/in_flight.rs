//! The async-dispatch admission cap shared by every foreign host — JNI
//! `dispatchAsync` (`vespera_jni`) and the C ABI's `vespera_dispatch_async`
//! ([`crate::ffi`]) draw from ONE cap:
//!
//! - [`InFlightCap`]: optimistic `fetch_add`, back out on overshoot.  Never
//!   admits more than `max` permits at once; an overshoot is transient, so a
//!   concurrent caller may be refused (a retryable `503`) even though, a
//!   moment later, a slot would have been free.  Kept free of Tokio so it can
//!   be model-checked with [loom].
//! - [`StripedCap`]: the process's cap, dealt out over one [`InFlightCap`]
//!   per stripe of the lease gate (`gate.rs`), so that callers on different
//!   threads do not all write one word twice per dispatch.  The stripes'
//!   shares add up to the cap: it is never exceeded, and a caller is refused
//!   only after it found every stripe full.
//! - [`async_max_in_flight`] / [`set_async_max_in_flight`]: the cap
//!   (`vespera.async.maxInFlight` / `VESPERA_ASYNC_MAX_IN_FLIGHT` /
//!   `vespera_configure_async_max_in_flight`), first-wins.
//! - [`try_acquire_async_permit`] / [`async_overloaded_wire`]: admit one
//!   async dispatch, or the `503` to answer instead.
//!
//! Under `--cfg vespera_loom` the unit-test build takes its atomics from
//! `loom` (see `gate.rs`); only the `loom_*` tests are meaningful there, and
//! a non-test build (this crate as a dependency) always uses `std` atomics.
//!
//! [loom]: https://docs.rs/loom

use std::sync::OnceLock;

#[cfg(all(test, vespera_loom))]
use loom::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(all(test, vespera_loom)))]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::gate::STRIPES;

/// Default cap on concurrently in-flight async dispatches.
///
/// An async dispatch returns immediately, so a caller that fires it in a
/// loop without its own backpressure would otherwise queue unbounded tasks
/// (and their request buffers) on the runtime.  4096 is far above realistic
/// in-process concurrency for a host (servlet pools are typically a few
/// hundred threads) yet bounds a runaway producer; excess calls complete
/// immediately with a retryable `503` wire response.  `0` disables the cap.
pub const DEFAULT_ASYNC_MAX_IN_FLIGHT: usize = 4096;
const MAX_ASYNC_MAX_IN_FLIGHT: usize = 1 << 24;

/// `503` body for an async dispatch rejected by the in-flight cap.
pub const ASYNC_OVERLOADED_MSG: &str = "too many in-flight async dispatches \
     (vespera.async.maxInFlight / VESPERA_ASYNC_MAX_IN_FLIGHT)";

static ASYNC_MAX_IN_FLIGHT: OnceLock<usize> = OnceLock::new();
/// The async in-flight counters + admission protocol (loom-checked).
#[cfg(not(all(test, vespera_loom)))]
static ASYNC_IN_FLIGHT: StripedCap = StripedCap::new();
/// loom atomics are not `const`-constructible; the loom build only runs the
/// `loom_*` models, which never touch the static.
#[cfg(all(test, vespera_loom))]
static ASYNC_IN_FLIGHT: std::sync::LazyLock<StripedCap> = std::sync::LazyLock::new(StripedCap::new);

/// [`InFlightCap`] on its own 128 B (the adjacent-line prefetch pair of
/// current x86 / Apple cores): every admit / release writes it, and no other
/// stripe or static may share that line.  The public type's layout is
/// unchanged.
#[repr(align(128))]
struct PaddedCap(InFlightCap);

/// The smallest cap that is dealt out over the stripes: 16 permits each.  A
/// smaller one is counted on stripe 0 alone: with so few slots the cap is
/// what holds the callers up, not the word that counts it, and a refusal then
/// looks at one word instead of all of them.
const MIN_STRIPED: usize = 16 * STRIPES;

/// One cap counted on [`STRIPES`] words (see the module docs).
struct StripedCap([PaddedCap; STRIPES]);

impl StripedCap {
    #[cfg(not(all(test, vespera_loom)))]
    const fn new() -> Self {
        Self([const { PaddedCap(InFlightCap::new()) }; STRIPES])
    }

    #[cfg(all(test, vespera_loom))]
    fn new() -> Self {
        Self(std::array::from_fn(|_| PaddedCap(InFlightCap::new())))
    }

    /// Admit one call under `max` (`0` = unlimited, never counted), on the
    /// stripe `home` when it has room.  `refused` says that the caller's last
    /// try was.  Returns the stripe to try first the next time with the
    /// permit.
    fn admit(&'static self, home: usize, refused: bool, max: usize) -> Option<(usize, CapPermit)> {
        if max < MIN_STRIPED {
            return self.0[0].0.admit(max).map(|permit| (home, permit));
        }
        self.admit_striped(home, refused, max)
    }

    /// [`Self::admit`] for a cap of at least one permit per stripe.  Stripe
    /// `i` holds up to `(max + i) / STRIPES`: together exactly `max`.
    fn admit_striped(
        &'static self,
        home: usize,
        refused: bool,
        max: usize,
    ) -> Option<(usize, CapPermit)> {
        let share = |stripe: usize| (max + stripe) / STRIPES;
        let admit = |stripe: usize| {
            let permit = self.0[stripe].0.admit(share(stripe))?;
            Some((stripe, permit))
        };
        let at_home = if refused { None } else { admit(home) };
        at_home.or_else(|| {
            (0..STRIPES)
                .map(|step| (home + step) % STRIPES)
                // Looked at before it is written: a full stripe's cache line
                // stays with the threads that release there, and in an
                // overload with all the callers that look at every stripe.
                .filter(|&stripe| self.0[stripe].0.in_flight() < share(stripe))
                .find_map(admit)
        })
    }

    /// Permits currently counted (transient overshoots included).
    fn in_flight(&self) -> usize {
        self.0.iter().map(|cap| cap.0.in_flight()).sum()
    }
}

/// Cap on concurrently in-flight async dispatches (JNI + C ABI together).
/// Precedence: [`set_async_max_in_flight`], then
/// `VESPERA_ASYNC_MAX_IN_FLIGHT`, then [`DEFAULT_ASYNC_MAX_IN_FLIGHT`]
/// (4096).  `0` = unlimited.
#[must_use]
pub fn async_max_in_flight() -> usize {
    *ASYNC_MAX_IN_FLIGHT.get_or_init(|| {
        crate::config::read_env_clamped(
            "VESPERA_ASYNC_MAX_IN_FLIGHT",
            DEFAULT_ASYNC_MAX_IN_FLIGHT,
            0,
            MAX_ASYNC_MAX_IN_FLIGHT,
        )
    })
}

/// Override the async in-flight cap **before the first async dispatch**.
/// `0` = unlimited.  Returns `false` when already fixed.
pub fn set_async_max_in_flight(max: usize) -> bool {
    ASYNC_MAX_IN_FLIGHT
        .set(max.min(MAX_ASYNC_MAX_IN_FLIGHT))
        .is_ok()
}

/// Async dispatches currently holding an in-flight slot (admitted and not
/// yet completed, cancelled or dropped).  Always `0` while the cap is
/// disabled (`0` = unlimited admits without counting).  A diagnostic: a
/// cancelled dispatch must hand its slot back promptly.
#[must_use]
pub fn async_in_flight() -> usize {
    ASYNC_IN_FLIGHT.in_flight()
}

/// One admitted async-dispatch slot; releases it on drop (task completion,
/// a caught panic, or the runtime dropping the task at shutdown).
pub type AsyncPermit = CapPermit;

/// Admit one async dispatch, or `None` when the in-flight cap is reached
/// (the caller answers [`async_overloaded_wire`] immediately).
#[must_use]
pub fn try_acquire_async_permit() -> Option<AsyncPermit> {
    thread_local! {
        /// Whether this thread's last try was refused.
        static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let home = super::thread_stripe();
    let admitted = ASYNC_IN_FLIGHT.admit(home, REFUSED.get(), async_max_in_flight());
    REFUSED.set(admitted.is_none());
    let (stripe, permit) = admitted?;
    if stripe != home {
        // A thread with many dispatches in flight stays where it found room,
        // instead of searching from its full stripe on every one.
        super::move_to_stripe(stripe);
    }
    Some(permit)
}

/// `503` wire response for an async dispatch rejected by the in-flight cap.
#[must_use]
pub fn async_overloaded_wire() -> Vec<u8> {
    crate::error_wire(503, ASYNC_OVERLOADED_MSG)
}

/// Concurrency cap: a counter plus the admit/release protocol around it.
pub struct InFlightCap {
    count: AtomicUsize,
}

impl InFlightCap {
    /// An empty cap (no permit held).
    #[cfg(not(all(test, vespera_loom)))]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
        }
    }

    #[cfg(all(test, vespera_loom))]
    pub fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
        }
    }

    /// Admit one call under `max` (`0` = unlimited, never counted), or
    /// `None` when `max` permits are already held.
    pub fn admit(&'static self, max: usize) -> Option<CapPermit> {
        if max == 0 {
            return Some(CapPermit { cap: None });
        }
        let previous = self.count.fetch_add(1, Ordering::AcqRel);
        if previous >= max {
            self.count.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(CapPermit { cap: Some(self) })
    }

    /// Permits currently counted (transient overshoots included).
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }
}

#[cfg(not(all(test, vespera_loom)))]
impl Default for InFlightCap {
    fn default() -> Self {
        Self::new()
    }
}

/// One admitted slot of an [`InFlightCap`]; released on drop.
#[must_use = "the permit holds its slot only while it is alive"]
pub struct CapPermit {
    /// `None` when admitted uncapped.
    cap: Option<&'static InFlightCap>,
}

impl Drop for CapPermit {
    fn drop(&mut self) {
        if let Some(cap) = self.cap {
            cap.count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use super::*;

    #[test]
    fn cap_counts_and_releases_slots() {
        static CAP: InFlightCap = InFlightCap::new();
        let first = CAP.admit(2).expect("slot 1");
        let second = CAP.admit(2).expect("slot 2");
        assert!(CAP.admit(2).is_none(), "third call is rejected");
        assert_eq!(CAP.in_flight(), 2, "a rejection leaks no slot");
        drop(first);
        let third = CAP.admit(2).expect("a released slot is reusable");
        drop((second, third));
        assert_eq!(CAP.in_flight(), 0);
        assert!(CAP.admit(0).is_some(), "0 = unlimited");
        assert_eq!(CAP.in_flight(), 0, "unlimited is not counted");
        assert_eq!(InFlightCap::default().in_flight(), 0);
    }

    /// Every permit of the cap can be taken, by callers that all start on one
    /// stripe too, and not one more; a slot freed on any stripe is found.
    #[test]
    fn the_stripes_together_admit_exactly_the_cap() {
        static CAP: StripedCap = StripedCap::new();
        // Not a multiple of the stripe count: the shares differ by one.
        const MAX: usize = MIN_STRIPED + 7;
        let mut home = 5;
        let mut permits = Vec::new();
        while let Some((stripe, permit)) = CAP.admit(home, false, MAX) {
            home = stripe;
            permits.push(permit);
        }
        assert_eq!(permits.len(), MAX);
        assert_eq!(CAP.in_flight(), MAX, "a rejection leaks no slot");
        for refused in [false, true] {
            assert!(CAP.admit(home, refused, MAX).is_none());
            drop(permits.swap_remove(MAX / 2));
            let (stripe, found) = CAP.admit(home, refused, MAX).expect("the freed slot");
            permits.push(found);
            // Its own stripe has room: a refused caller finds that first.
            permits.retain(|permit| !std::ptr::eq(permit.cap.unwrap(), &raw const CAP.0[stripe].0));
            let (again, found) = CAP.admit(stripe, refused, MAX).expect("room at home");
            assert_eq!(again, stripe);
            permits.push(found);
            while let Some((_, permit)) = CAP.admit(stripe, refused, MAX) {
                permits.push(permit);
            }
            assert_eq!(permits.len(), MAX);
        }
        drop(permits);
        assert_eq!(CAP.in_flight(), 0);
    }

    /// A small cap is counted on one word, whatever stripe its callers are on.
    #[test]
    fn a_small_cap_is_not_dealt_out() {
        static CAP: StripedCap = StripedCap::new();
        let (stripe, only) = CAP.admit(9, false, 1).expect("slot 1");
        assert_eq!(stripe, 9, "the caller stays on its stripe");
        assert!(CAP.admit(3, false, 1).is_none());
        assert_eq!(CAP.in_flight(), 1);
        drop(only);
        assert!(CAP.admit(3, true, 1).is_some());
        assert!(CAP.admit(3, false, 0).is_some(), "0 = unlimited");
        assert_eq!(CAP.in_flight(), 0);
    }

    /// A thread with more dispatches in flight than its stripe holds moves to
    /// the one that had room, so it searches once, not on every dispatch.
    #[test]
    fn a_thread_whose_stripe_is_full_moves_on() {
        std::thread::spawn(|| {
            let home = super::super::thread_stripe();
            let share = async_max_in_flight() / STRIPES + 1;
            let permits: Vec<_> = (0..=share)
                .map(|_| try_acquire_async_permit().expect("under the cap"))
                .collect();
            assert_ne!(super::super::thread_stripe(), home);
            assert!(async_in_flight() > share);
            drop(permits);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_counters_sit_on_their_own_cache_lines() {
        assert_eq!(std::mem::align_of::<PaddedCap>(), 128);
        assert_eq!(std::mem::size_of::<StripedCap>(), 128 * STRIPES);
        assert_eq!(
            std::mem::size_of::<InFlightCap>(),
            std::mem::size_of::<usize>(),
            "the public type keeps its layout"
        );
    }

    #[test]
    fn async_overloaded_wire_is_503() {
        let wire = async_overloaded_wire();
        let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        let header = std::str::from_utf8(&wire[4..4 + len]).unwrap();
        assert!(header.contains("\"status\":503"), "{header}");
        assert!(wire.ends_with(ASYNC_OVERLOADED_MSG.as_bytes()));
    }
}

/// loom models: `RUSTFLAGS="--cfg vespera_loom" cargo test --release -p
/// vespera_inprocess --features runtime --lib loom_` (CI bounds
/// `LOOM_MAX_PREEMPTIONS`).
#[cfg(all(test, vespera_loom))]
mod loom_tests {
    use loom::sync::Arc;
    use loom::sync::atomic::AtomicUsize;
    use loom::thread;

    use super::*;

    /// The async cap never has more than `max` permits live at once, and
    /// every permit / refusal returns its count.
    #[test]
    fn loom_cap_never_exceeds_max_and_never_leaks() {
        loom::model(|| {
            const MAX: usize = 1;
            let cap: &'static InFlightCap = Box::leak(Box::new(InFlightCap::new()));
            let live = Arc::new(AtomicUsize::new(0));
            let caller = |live: Arc<AtomicUsize>| {
                thread::spawn(move || {
                    if let Some(permit) = cap.admit(MAX) {
                        let holders = live.fetch_add(1, Ordering::SeqCst) + 1;
                        assert!(holders <= MAX, "{holders} permits live, cap {MAX}");
                        live.fetch_sub(1, Ordering::SeqCst);
                        drop(permit);
                    }
                })
            };
            let a = caller(Arc::clone(&live));
            let b = caller(Arc::clone(&live));
            caller(live).join().unwrap();
            a.join().unwrap();
            b.join().unwrap();
            assert_eq!(cap.in_flight(), 0, "a permit or refusal leaked a slot");
        });
    }

    /// The same for the cap dealt out over two stripes, with callers that
    /// start on either, one refused before: together they never hold more than
    /// `max`, and both slots can be taken again afterwards, from one stripe
    /// too.
    #[test]
    fn loom_striped_cap_never_exceeds_max_and_never_leaks() {
        loom::model(|| {
            const MAX: usize = STRIPES;
            let cap: &'static StripedCap = Box::leak(Box::new(StripedCap::new()));
            let live = Arc::new(AtomicUsize::new(0));
            let callers = [(0, false), (1, false), (0, true)].map(|(home, refused)| {
                let live = Arc::clone(&live);
                thread::spawn(move || {
                    if let Some((_, permit)) = cap.admit_striped(home, refused, MAX) {
                        let holders = live.fetch_add(1, Ordering::SeqCst) + 1;
                        assert!(holders <= MAX, "{holders} permits live, cap {MAX}");
                        live.fetch_sub(1, Ordering::SeqCst);
                        drop(permit);
                    }
                })
            });
            for caller in callers {
                caller.join().unwrap();
            }
            assert_eq!(cap.in_flight(), 0, "a permit or refusal leaked a slot");
            let both = [false, true].map(|refused| cap.admit_striped(0, refused, MAX));
            assert!(both.iter().all(Option::is_some));
            assert!(cap.admit_striped(1, true, MAX).is_none());
        });
    }
}
