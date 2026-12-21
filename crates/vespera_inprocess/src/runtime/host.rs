//! The driver loop of a host thread ([`super::RuntimeLease::block_on`]): its
//! wake-up flag, the waker over it, and how it waits between two polls.

use std::{
    future::Future,
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::{Duration, Instant},
};

use tokio::runtime::{Handle, RuntimeFlavor};

use crate::park::Parker;

/// How long a host thread waiting for a request producer it started spins
/// before it parks (see [`super::RuntimeLease::block_on`] and
/// `park::set_spin_waits`).
///
/// Long enough to cover a chunk read that is already running on the producer
/// thread (copying 256 KiB takes 10–20 µs), short enough that an upload
/// waiting on the network burns at most this much CPU per spin before it
/// sleeps.  Measured on the `hostpath` bench (1 MiB upload, 4 chunks, 5
/// interleaved rounds): parks per dispatch 1.0 → 0.01 and the dispatch
/// 20 µs → 12 µs.
///
/// A spin that ends without a chunk backs off (see `MAX_SPIN_BACKOFF`), so
/// a slow producer does not pay it on every chunk.
pub const PRODUCER_WAIT_SPIN: Duration = Duration::from_micros(50);

/// Spin hints between two looks at the clock while spinning.
const SPINS_PER_CLOCK_READ: u32 = 64;

/// Cap of the spin back-off: after `n` spins in a row that ended without a
/// wake-up the next `2^n - 1` waits of the dispatch park at once, up to
/// `2^6 - 1` = 63.
///
/// A producer blocked on the network (a chunk every millisecond, say) never
/// delivers within the spin, so without the back-off every chunk of every
/// such upload burned [`PRODUCER_WAIT_SPIN`] of CPU for nothing.  Measured
/// (release, 5 interleaved rounds, process CPU time of 256 concurrent
/// uploads of 200 chunks at 1 ms per chunk): 1.1 s without any spin, 3.3 s
/// spinning on every wait, 1.3 s with the back-off, at the same wall time.
/// With it the steady state spins on one wait in 64; a spin that does catch
/// a chunk resets the back-off, so an upload that turns fast spins again and
/// a fast one keeps the whole gain (1 MiB in 4 chunks, one thread: 34 µs
/// without a spin, 24 µs with it, backed off or not).
const MAX_SPIN_BACKOFF: u32 = 6;

/// How long a wait lasts before the driver looks at the thread's Tokio
/// context once (see [`super::RuntimeLease::block_on`]).  A dispatch that
/// never waits this long never pays for the look.
pub const FOREIGN_CONTEXT_PATIENCE: Duration = Duration::from_millis(100);

/// Panic message of a dispatch found waiting inside another current-thread
/// runtime's `block_on` (see [`super::RuntimeLease::block_on`]).
pub const FOREIGN_CURRENT_THREAD_MSG: &str = "vespera: a synchronous dispatch is waiting inside another current-thread Tokio \
     runtime's block_on on this thread; that runtime cannot make progress while the \
     dispatch blocks it (dispatch from outside the runtime, or from spawn_blocking)";

/// A host thread's wake-up flag and the [`Waker`] over it.
pub(super) struct HostParker {
    parker: Arc<Parker>,
    waker: Waker,
}

impl HostParker {
    pub(super) fn new() -> Self {
        let parker = Arc::new(Parker::new());
        let waker = Waker::from(Arc::clone(&parker));
        Self { parker, waker }
    }

    /// Poll `future` to completion on this thread, waiting on the parker
    /// between polls.  `shared` is the shared runtime's handle.
    pub(super) fn drive<F: Future>(&self, shared: &Handle, mut future: Pin<&mut F>) -> F::Output {
        let mut cx = Context::from_waker(&self.waker);
        // A spin request left by an earlier dispatch on this thread.
        crate::park::set_spin_waits(false);
        let mut waits = Waits::default();
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
            waits.wait(&self.parker, shared);
        }
    }
}

/// What one drive remembers between its waits.
#[derive(Default)]
struct Waits {
    /// The thread's context was looked at (once per drive, on its first
    /// wait longer than [`FOREIGN_CONTEXT_PATIENCE`]).
    context_checked: bool,
    /// Spins in a row that ended without a wake-up, capped at
    /// [`MAX_SPIN_BACKOFF`].
    spin_misses: u32,
    /// Waits left that park at once although a spin is requested.
    spin_skips: u32,
}

impl Waits {
    /// Wait for the next wake-up: park, after a bounded spin while the
    /// thread waits on a request producer ([`PRODUCER_WAIT_SPIN`]).
    fn wait(&mut self, parker: &Parker, shared: &Handle) {
        self.wait_checking(parker, FOREIGN_CONTEXT_PATIENCE, || {
            refuse_foreign_current_thread(shared);
        });
    }

    /// [`Self::wait`] with its two parameters spelled out: the first wait of
    /// the drive that lasts `patience` runs `check` once, then goes on
    /// waiting.  (Tests pass a zero patience and a `check` of their own, so
    /// none of them depends on how long a thread takes to get somewhere.)
    fn wait_checking(&mut self, parker: &Parker, patience: Duration, check: impl FnOnce()) {
        if crate::park::spin_waits() && self.spin(parker) {
            return;
        }
        if self.context_checked {
            return parker.park();
        }
        if !parker.park_timeout(patience) {
            self.context_checked = true;
            check();
            parker.park();
        }
    }

    /// Spin for up to [`PRODUCER_WAIT_SPIN`] unless backing off; `true` when
    /// a wake-up was consumed.
    fn spin(&mut self, parker: &Parker) -> bool {
        if self.spin_skips > 0 {
            self.spin_skips -= 1;
            return false;
        }
        let started = Instant::now();
        let mut spins = 0_u32;
        let woken = parker.spin(|| {
            spins = spins.wrapping_add(1);
            !spins.is_multiple_of(SPINS_PER_CLOCK_READ) || started.elapsed() < PRODUCER_WAIT_SPIN
        });
        if woken {
            self.spin_misses = 0;
        } else {
            self.spin_misses = (self.spin_misses + 1).min(MAX_SPIN_BACKOFF);
            self.spin_skips = (1 << self.spin_misses) - 1;
        }
        woken
    }
}

/// Panics when this thread is inside the `block_on` of another runtime of
/// the current-thread flavor.
///
/// A host thread that stays entered ([`super::RuntimeLease::block_on`]) skips
/// the look at its context, so a dispatch it makes from inside ANOTHER
/// runtime's `block_on` is polled under that runtime.  With a current-thread
/// runtime that cannot work: its timers, its I/O and the tasks spawned on it
/// (the dispatch deadline included) only advance inside the very `block_on`
/// this dispatch is blocking, so a wait on any of them never ends.  Tokio's
/// own `block_on` refuses the nesting with a panic; this restores that
/// outcome (a host's guard answers its `500` panic wire) for a dispatch that
/// has been waiting for [`FOREIGN_CONTEXT_PATIENCE`], instead of a hang.
///
/// Left alone, because the dispatch does not stop them:
///
/// * a multi-thread runtime — its workers keep it moving;
/// * a current-thread runtime the thread merely ENTERED (it holds an
///   `EnterGuard`, no `block_on`): whichever thread drives that runtime
///   still does, so a handler that is simply slower than the patience
///   completes ([`blocks_its_runtime`]).
///
/// What the probe cannot tell is WHICH runtime's `block_on` the thread is
/// in: with a current-thread runtime's guard held on top of ANOTHER
/// current-thread runtime's `block_on` the dispatch is refused as well,
/// although the runtime it is polled under is driven elsewhere.  It does
/// block the `block_on` below it, which is what Tokio refuses too.
fn refuse_foreign_current_thread(shared: &Handle) {
    let foreign = Handle::try_current().is_ok_and(|current| {
        current.id() != shared.id() && current.runtime_flavor() == RuntimeFlavor::CurrentThread
    });
    assert!(
        !(foreign && blocks_its_runtime()),
        "{FOREIGN_CURRENT_THREAD_MSG}"
    );
}

/// Whether this thread is inside a runtime section that must not block: the
/// `block_on` of a current-thread runtime (`Runtime::block_on`, which is
/// what drives it), one of its tasks, or a `LocalSet`.
///
/// Tokio keeps that state private, so it is read through two public
/// behaviors:
///
/// 1. [`inside_a_scheduler`], which does not panic and answers for the
///    `block_on` of a current-thread runtime — the case the refusal exists
///    for.  The refusal is then the ONLY panic of the dispatch: a panic hook
///    (the default one, or a host's that aborts the process) sees
///    [`FOREIGN_CURRENT_THREAD_MSG`] and nothing else.
/// 2. `block_in_place`, which runs its closure anywhere blocking is allowed
///    (outside every runtime, under a bare `EnterGuard`, inside
///    `Handle::block_on`) and panics where it is not — its documented
///    contract, so this half does not depend on how Tokio delivers a yield.
///    It is only asked when the first answered "no", which is where it does
///    not panic either; the cases it alone catches (a `LocalSet` driven by
///    `Handle::block_on` or by a multi-thread runtime's `block_on`, a
///    second thread inside the `block_on` of a current-thread runtime that
///    another thread is driving) cost one probe panic, which goes through the
///    panic hook right before the caller's own refusal.  With `panic =
///    "abort"` that probe ends the process, like the refusal that would
///    follow it and like the panic of Tokio's own `block_on` there.
///    Where it does not panic inside a multi-thread runtime's `block_on` (or
///    `Handle::block_on`), Tokio leaves the rest of that one poll without a
///    cooperative budget, as after any `block_in_place` there (measured: 128
///    budgeted operations before, unlimited after, 128 again on the next
///    poll).  The thread is the host's and no worker, so nothing is starved;
///    it is reached once per shutdown, or once per drive that outwaited the
///    patience under a foreign current-thread guard.
pub(super) fn blocks_its_runtime() -> bool {
    inside_a_scheduler() || std::panic::catch_unwind(|| tokio::task::block_in_place(|| ())).is_err()
}

/// Whether a Tokio scheduler is running its loop on this thread right now:
/// the `block_on` of a current-thread runtime (or a multi-thread worker,
/// which a host thread never is).
///
/// `tokio::task::yield_now` hands its waker to that scheduler, which wakes it
/// after the poll; without one — outside every runtime, under a bare
/// `EnterGuard`, inside `Handle::block_on` or a multi-thread runtime's
/// `block_on` — it wakes the waker before it returns.  So one poll of it with
/// a waker of our own tells the two apart, without a panic.  (The waker a
/// scheduler kept is woken, to no effect, and released when that scheduler
/// next runs, or dropped with it when the refusal unwinds out of the
/// `block_on`: a probe leaves nothing behind.)
///
/// This is how Tokio delivers a yield, not a documented contract: the
/// manifests ask for Tokio 1.55 or later, and the test
/// `tokio_hands_a_yield_to_the_scheduler_and_to_nothing_else` fails when a
/// release this workspace moves to delivers it differently.  A Tokio that
/// woke the waker at once everywhere would only bring back the probe panic
/// of [`blocks_its_runtime`]'s second half; one that kept it everywhere would
/// refuse a slow dispatch under any foreign current-thread context and hand
/// every shutdown of an entered host thread to the background thread.
fn inside_a_scheduler() -> bool {
    struct Woken(AtomicBool);
    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let woken = Arc::new(Woken(AtomicBool::new(false)));
    poll_a_yield(&Waker::from(Arc::clone(&woken)));
    !woken.0.load(Ordering::Relaxed)
}

/// One poll of `tokio::task::yield_now` with `waker` (see
/// [`inside_a_scheduler`]).
fn poll_a_yield(waker: &Waker) {
    let _pending = pin!(tokio::task::yield_now()).poll(&mut Context::from_waker(waker));
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use super::*;

    fn multi_thread() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap()
    }

    /// The host wait parks at once without a spin request, and with one
    /// spins first: a pending wake is consumed either way, and a spin that
    /// caught nothing is followed by the park (which a later wake ends).
    #[test]
    fn host_wait_spins_only_while_a_producer_is_awaited() {
        std::thread::spawn(|| {
            let shared = multi_thread();
            let host = HostParker::new();
            let mut waits = Waits::default();
            host.waker.wake_by_ref();
            waits.wait(&host.parker, shared.handle());

            crate::park::set_spin_waits(true);
            host.waker.wake_by_ref();
            waits.wait(&host.parker, shared.handle());
            assert_eq!((waits.spin_misses, waits.spin_skips), (0, 0));
            // No wake is pending: the spin runs out, the wait goes on to
            // park, and the wake that ends it comes from the check (so it
            // cannot land before the spin, however the threads are scheduled).
            let started = Instant::now();
            let mut checked = false;
            waits.wait_checking(&host.parker, Duration::ZERO, || {
                checked = true;
                host.waker.wake_by_ref();
            });
            assert!(started.elapsed() >= PRODUCER_WAIT_SPIN, "spun, then parked");
            assert!(checked && waits.context_checked);
            assert_eq!((waits.spin_misses, waits.spin_skips), (1, 1));
            crate::park::set_spin_waits(false);
        })
        .join()
        .unwrap();
    }

    /// Spins that catch nothing back off: after `n` misses in a row the next
    /// `2^n - 1` waits do not spin, capped at 63; one spin that catches a
    /// wake-up resets it.
    #[test]
    fn a_spin_that_catches_nothing_backs_off() {
        std::thread::spawn(|| {
            let host = HostParker::new();
            let mut waits = Waits::default();
            let mut spun = Vec::new();
            for _ in 0..200 {
                let skipped = waits.spin_skips > 0;
                assert!(!waits.spin(&host.parker), "no wake-up is pending");
                spun.push(!skipped);
            }
            let spins: Vec<usize> = (0..200).filter(|wait| spun[*wait]).collect();
            // 1 skipped after the first miss, then 3, 7, 15, 31, 63, 63, …
            assert_eq!(spins, [0, 2, 6, 14, 30, 62, 126, 190]);
            assert_eq!(waits.spin_misses, MAX_SPIN_BACKOFF);

            // The next spin that is due catches a wake-up: no back-off left.
            waits.spin_skips = 0;
            host.waker.wake_by_ref();
            assert!(waits.spin(&host.parker));
            assert_eq!((waits.spin_misses, waits.spin_skips), (0, 0));
        })
        .join()
        .unwrap();
    }

    /// A wait that outlasts the patience runs the check once per drive and
    /// then parks; a wait that is woken in time never runs it, and later
    /// waits of the drive park without a timeout.
    #[test]
    fn a_long_wait_checks_the_context_once() {
        std::thread::spawn(|| {
            let host = HostParker::new();
            let mut waits = Waits::default();
            // Woken before the patience is over (a pending wake): no check.
            let mut checks = 0;
            host.waker.wake_by_ref();
            waits.wait_checking(&host.parker, Duration::ZERO, || checks += 1);
            assert!(!waits.context_checked);
            assert_eq!(checks, 0, "woken in time");
            // Nothing pending: the patience (zero here) runs out, the check
            // runs — and wakes the park that follows it.
            waits.wait_checking(&host.parker, Duration::ZERO, || {
                checks += 1;
                host.waker.wake_by_ref();
            });
            assert!(waits.context_checked);
            assert_eq!(checks, 1);
            // Checked: the next wait parks straight away, whatever its patience.
            host.waker.wake_by_ref();
            waits.wait_checking(&host.parker, Duration::ZERO, || checks += 1);
            assert_eq!(checks, 1, "checked once per drive");

            // The real wait, with the real patience and the real check: no
            // context at all, the shared runtime and a foreign multi-thread
            // one are all left alone.  The wake is released by time alone,
            // and the wait ends whether it lands before the patience is over
            // (a stalled test thread) or after it.
            let shared = multi_thread();
            let foreign = multi_thread();
            for context in [None, Some(&shared), Some(&foreign)] {
                let _guard = context.map(tokio::runtime::Runtime::enter);
                let mut waits = Waits::default();
                let late = host.waker.clone();
                let waker = std::thread::spawn(move || {
                    std::thread::sleep(FOREIGN_CONTEXT_PATIENCE * 2);
                    late.wake();
                });
                waits.wait(&host.parker, shared.handle());
                waker.join().unwrap();
            }
        })
        .join()
        .unwrap();
    }

    /// Only the `block_on` of a foreign current-thread runtime is refused.
    #[test]
    fn a_foreign_current_thread_block_on_is_refused() {
        let shared = multi_thread();
        let other = multi_thread();
        let foreign = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        refuse_foreign_current_thread(shared.handle());
        assert!(!blocks_its_runtime(), "no runtime at all");
        {
            // Entered only: whoever drives that runtime is not blocked here.
            let _guard = foreign.enter();
            assert!(!blocks_its_runtime());
            refuse_foreign_current_thread(shared.handle());
            // The current-thread runtime IS the shared one here.
            refuse_foreign_current_thread(foreign.handle());
        }
        // Inside its `block_on`, when it is the shared runtime itself…
        foreign.block_on(async { refuse_foreign_current_thread(foreign.handle()) });
        // …under a multi-thread runtime entered on top of it…
        foreign.block_on(async {
            let _guard = shared.enter();
            refuse_foreign_current_thread(other.handle());
        });
        // …and inside a multi-thread runtime's `block_on` with the
        // current-thread one merely entered: none of them is refused.
        shared.block_on(async {
            let _guard = foreign.enter();
            assert!(!blocks_its_runtime());
        });
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            foreign.block_on(async { refuse_foreign_current_thread(shared.handle()) });
        }));
        let message = *refused.unwrap_err().downcast::<String>().unwrap();
        assert_eq!(message, FOREIGN_CURRENT_THREAD_MSG);
        // The refusal left the thread outside every runtime again.
        assert!(!blocks_its_runtime());
        assert!(Handle::try_current().is_err());
    }

    /// The two halves of the probe.  The scheduler one answers, without a
    /// panic, for the `block_on` of a current-thread runtime and its tasks —
    /// and for nothing else; `block_in_place` answers for the sections that
    /// forbid blocking without a scheduler of their own.
    #[test]
    fn the_probe_finds_a_block_on_without_a_panic() {
        let multi = multi_thread();
        let single = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(!inside_a_scheduler(), "no runtime at all");
        {
            let _guard = single.enter();
            assert!(!inside_a_scheduler(), "a bare guard");
        }
        multi.block_on(async { assert!(!inside_a_scheduler()) });
        // `Handle::block_on` does not drive the runtime: blocking is allowed.
        single.handle().block_on(async {
            assert!(!inside_a_scheduler());
            assert!(!blocks_its_runtime());
        });
        single.block_on(async {
            assert!(inside_a_scheduler());
            assert!(blocks_its_runtime());
            tokio::spawn(async { assert!(inside_a_scheduler(), "one of its tasks") })
                .await
                .unwrap();
            // Still found under a multi-thread guard held on top of it.
            let _guard = multi.enter();
            assert!(inside_a_scheduler());
        });
        // A `LocalSet` forbids blocking wherever it runs; under a
        // multi-thread `block_on` no scheduler loop is on this thread, so
        // `block_in_place` is what reports it.
        let local = tokio::task::LocalSet::new();
        multi.block_on(local.run_until(async {
            assert!(!inside_a_scheduler());
            assert!(blocks_its_runtime());
        }));
        assert!(!blocks_its_runtime());
        // A worker of a multi-thread runtime runs a scheduler loop too (no
        // host thread is one).
        let on_a_worker = multi.spawn(async { inside_a_scheduler() });
        assert!(multi.block_on(on_a_worker).unwrap());
    }

    /// The Tokio behavior [`inside_a_scheduler`] reads (it is no documented
    /// contract, so a Tokio upgrade that changes it must fail here, by name):
    /// one poll of `yield_now` wakes its waker before it returns and keeps no
    /// clone of it wherever no scheduler loop runs on the thread; inside the
    /// `block_on` of a current-thread runtime the scheduler keeps the waker,
    /// wakes it on its next turn and lets go of it — also when the `block_on`
    /// is left by an unwind, as a refused dispatch leaves it.  So a probe
    /// costs a scheduler one wake-up to nobody and leaks nothing.
    #[test]
    fn tokio_hands_a_yield_to_the_scheduler_and_to_nothing_else() {
        const CHANGED: &str = "Tokio changed how `yield_now` delivers its wake-up, which \
             `inside_a_scheduler` (runtime/host.rs) reads: re-check the refusal probe \
             before moving to this Tokio release";
        #[derive(Default)]
        struct Wakes(std::sync::atomic::AtomicUsize);
        impl Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        /// One probe poll with a waker of its own, the waker dropped.
        fn probe() -> Arc<Wakes> {
            let wakes = Arc::new(Wakes::default());
            poll_a_yield(&Waker::from(Arc::clone(&wakes)));
            wakes
        }
        /// (wake-ups received, clones of the waker still alive).
        fn seen(wakes: &Arc<Wakes>) -> (usize, usize) {
            (
                wakes.0.load(Ordering::Relaxed),
                Arc::strong_count(wakes) - 1,
            )
        }
        let multi = multi_thread();
        let single = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();

        // No scheduler loop on the thread: woken at once, nothing kept.
        assert_eq!(seen(&probe()), (1, 0), "no runtime: {CHANGED}");
        {
            let _guard = single.enter();
            assert_eq!(seen(&probe()), (1, 0), "a bare guard: {CHANGED}");
        }
        multi.block_on(async { assert_eq!(seen(&probe()), (1, 0), "multi-thread: {CHANGED}") });
        single
            .handle()
            .block_on(async { assert_eq!(seen(&probe()), (1, 0), "Handle::block_on: {CHANGED}") });

        // The `block_on` of a current-thread runtime: its scheduler keeps
        // every probe's waker for its next turn, then wakes and releases it.
        single.block_on(async {
            let kept = [probe(), probe(), probe()];
            for wakes in &kept {
                assert_eq!(seen(wakes), (0, 1), "kept by the scheduler: {CHANGED}");
            }
            tokio::task::yield_now().await;
            for wakes in &kept {
                assert_eq!(seen(wakes), (1, 0), "woken and released: {CHANGED}");
            }
        });
        // Left by an unwind (the refusal): the scheduler drops what it kept.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            single.block_on(async { std::panic::resume_unwind(Box::new(probe())) })
        }));
        let kept = unwound.unwrap_err().downcast::<Arc<Wakes>>().unwrap();
        assert_eq!(seen(&kept).1, 0, "dropped with the block_on: {CHANGED}");
    }
}
