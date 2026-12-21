//! The driver loop of a host thread ([`super::RuntimeLease::block_on`]): its
//! wake-up flag, the waker over it, and how it waits between two polls.

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Waker},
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
/// A spin that ends without a chunk backs off (see [`MAX_SPIN_BACKOFF`]), so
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
/// context once (see [`refuse_foreign_current_thread`]).  A dispatch that
/// never waits this long never pays for the look.
pub const FOREIGN_CONTEXT_PATIENCE: Duration = Duration::from_millis(100);

/// Panic message of a dispatch found waiting inside another current-thread
/// runtime's `block_on` (see [`refuse_foreign_current_thread`]).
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
        if crate::park::spin_waits() && self.spin(parker) {
            return;
        }
        if self.context_checked {
            return parker.park();
        }
        if !parker.park_timeout(FOREIGN_CONTEXT_PATIENCE) {
            self.context_checked = true;
            refuse_foreign_current_thread(shared);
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

/// Panics when the thread's current Tokio context is another runtime of the
/// current-thread flavor.
///
/// A host thread that stays entered ([`super::RuntimeLease::block_on`]) skips
/// the look at its context, so a dispatch it makes from inside ANOTHER
/// runtime's `block_on` is polled under that runtime.  With a current-thread
/// runtime that cannot work: its timers, its I/O and the tasks spawned on it
/// (the dispatch deadline included) only advance inside the very `block_on`
/// this dispatch is blocking, so a wait on any of them never ends.  Tokio's
/// own `block_on` refuses the nesting with a panic; this restores that
/// outcome (a host's guard answers its `500` panic wire) for a dispatch that
/// has been waiting for [`FOREIGN_CONTEXT_PATIENCE`], instead of a hang.  A
/// multi-thread runtime is left alone: its workers keep it moving.
fn refuse_foreign_current_thread(shared: &Handle) {
    let foreign = Handle::try_current().is_ok_and(|current| {
        current.id() != shared.id() && current.runtime_flavor() == RuntimeFlavor::CurrentThread
    });
    assert!(!foreign, "{FOREIGN_CURRENT_THREAD_MSG}");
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
    /// spins first: a pending wake is consumed either way, and a wake that
    /// comes later than the spin still releases the parked thread.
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
            let late = host.waker.clone();
            let waker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                late.wake();
            });
            let started = Instant::now();
            waits.wait(&host.parker, shared.handle());
            assert!(started.elapsed() >= PRODUCER_WAIT_SPIN, "spun, then parked");
            waker.join().unwrap();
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

    /// A long wait looks at the context once: nothing happens outside any
    /// context, under the shared runtime, or under a foreign multi-thread
    /// runtime, and later waits park without a timeout.
    #[test]
    fn a_long_wait_checks_the_context_once() {
        std::thread::spawn(|| {
            let shared = multi_thread();
            let host = HostParker::new();
            let wake_later = || {
                let late = host.waker.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(FOREIGN_CONTEXT_PATIENCE + Duration::from_millis(50));
                    late.wake();
                })
            };
            let mut waits = Waits::default();
            let waker = wake_later();
            waits.wait(&host.parker, shared.handle());
            assert!(waits.context_checked, "no context at all is fine");
            waker.join().unwrap();
            host.waker.wake_by_ref();
            waits.wait(&host.parker, shared.handle());

            let foreign = multi_thread();
            for context in [&shared, &foreign] {
                let _guard = context.enter();
                let mut waits = Waits::default();
                let waker = wake_later();
                waits.wait(&host.parker, shared.handle());
                assert!(waits.context_checked);
                waker.join().unwrap();
            }
        })
        .join()
        .unwrap();
    }

    /// Only a foreign current-thread context is refused.
    #[test]
    fn a_foreign_current_thread_context_is_refused() {
        let shared = multi_thread();
        let foreign = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        refuse_foreign_current_thread(shared.handle());
        {
            let _guard = foreign.enter();
            // The current-thread runtime IS the shared one here.
            refuse_foreign_current_thread(foreign.handle());
        }
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = foreign.enter();
            refuse_foreign_current_thread(shared.handle());
        }));
        let message = *refused.unwrap_err().downcast::<String>().unwrap();
        assert_eq!(message, FOREIGN_CURRENT_THREAD_MSG);
    }
}
