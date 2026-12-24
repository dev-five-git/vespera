//! Host-driven cancellation of in-flight dispatch futures.
//!
//! An FFI host that spawns a dispatch and hands back a completion handle
//! (the JNI `dispatchAsync` `CompletableFuture`) needs a way to say "the
//! caller is gone, stop working": the HTTP client disconnected, an async
//! request timed out, or the caller cancelled its future.  [`cancellable`]
//! wraps a future and registers it under a non-zero `u64` token the host can
//! hold as a plain integer; [`cancel`] (from any thread) makes the wrapped
//! future resolve to `None` on its next poll — the inner future (and with it
//! the axum handler and everything it owns: DB connections, timers, spawned
//! child guards) is **dropped** right away instead of running to completion.
//!
//! Race-free by construction:
//! - the token is registered **before** the caller spawns the future, and the
//!   future deregisters it when it is dropped (completed, cancelled, or torn
//!   down with the runtime), so an entry can never outlive its future;
//! - cancelling a finished or unknown token is a harmless `false`;
//! - the entry is the [`Waker`] of the task the future waits in: [`cancel`]
//!   takes it out, counts the cancellation on the shard and wakes that task.
//!   Every poll looks at the count first and leaves its waker only in an entry
//!   that is still there, so a future that is not parked when the cancel
//!   lands finds out as well (the `loom_*` models below).
//!
//! The registry is sharded so concurrent registrations from many host
//! threads rarely contend on the same lock.  A registration allocates nothing
//! once its shard's map has room, and the wrapper stores the future once: the
//! whole of it is moved into the spawned task's one allocation.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::PoisonError,
    task::{Context, Poll, Waker},
};

// loom's twins in the model-checked build (see `runtime/gate.rs`).
#[cfg(all(test, vespera_loom))]
use loom::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};
#[cfg(not(all(test, vespera_loom)))]
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};

/// Registry shards.  Every async dispatch locks its shard twice (register,
/// then deregister or cancel; once more when it waits), from whichever
/// threads run it, so with few shards the threads collide on a lock.  Round 2
/// re-measured a standalone model of this registry (16 threads, register +
/// cancel per op, free-running, Windows host): 16 shards ~54 ns per operation
/// of wall time, 64 shards ~17 ns; one thread ~19 ns either way.  The earlier
/// figures (80 / 38 / 28 ns on a 12-core Ryzen) were not reproduced.  64
/// shards cost 8 KiB of statics.
#[cfg(not(all(test, vespera_loom)))]
const SHARDS: usize = 64;
/// One shard: the models race on one token.
#[cfg(all(test, vespera_loom))]
const SHARDS: usize = 1;

/// Live tokens and the waker [`cancel`] wakes ([`Waker::noop`] until the
/// future first waits).
type ShardMap = HashMap<u64, Waker, NoHash>;

/// Entries a shard map keeps room for once it is empty again (26 KiB for all
/// shards together).  A larger one is left over from a burst (~900 dispatches
/// in flight at once) and is given back: a map never shrinks by itself.
const KEPT_ENTRIES: usize = 14;

/// One registry shard, alone on its cache line(s): sequential tokens land
/// on adjacent shards, so unpadded mutexes (~48 B) would share lines and
/// bounce them between the threads registering / cancelling concurrently.
/// 128 B covers the adjacent-line prefetch pair of current x86 / Apple cores.
#[repr(align(128))]
struct Shard {
    entries: Mutex<ShardMap>,
    cancels: CancelCount,
}

/// How many entries [`cancel`] took out of the shard so far.  Every poll of
/// a registered future reads it, so it sits on the shard's second cache line,
/// away from the lock every registration writes.
#[repr(align(64))]
struct CancelCount(AtomicU64);

impl Shard {
    #[cfg(not(all(test, vespera_loom)))]
    const fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::with_hasher(NoHash)),
            cancels: CancelCount(AtomicU64::new(0)),
        }
    }

    #[cfg(all(test, vespera_loom))]
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::with_hasher(NoHash)),
            cancels: CancelCount(AtomicU64::new(0)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ShardMap> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take `token`'s entry out, counting it when it is `cancelled`.  The
    /// caller wakes or drops the waker, so that runs after the lock is
    /// released: it may be arbitrary code, which must neither lengthen the
    /// critical section nor re-enter the shard.
    fn take(&self, token: u64, cancelled: bool) -> Option<Waker> {
        let mut entries = self.lock();
        let waker = entries.remove(&token);
        if cancelled && waker.is_some() {
            self.cancels.0.fetch_add(1, Ordering::Relaxed);
        }
        let burst = (entries.is_empty() && entries.capacity() > KEPT_ENTRIES)
            .then(|| std::mem::take(&mut *entries));
        drop(entries);
        drop(burst);
        waker
    }
}

#[cfg(not(all(test, vespera_loom)))]
static REGISTRY: [Shard; SHARDS] = [const { Shard::new() }; SHARDS];
// Built anew for every execution of a model.
#[cfg(all(test, vespera_loom))]
loom::lazy_static! {
    static ref REGISTRY: [Shard; SHARDS] = std::array::from_fn(|_| Shard::new());
}

/// An [`AtomicU64`](std::sync::atomic::AtomicU64) on its own cache line,
/// apart from the shards it indexes (always `std`'s: no model claims tokens).
#[repr(align(128))]
struct PaddedCounter(std::sync::atomic::AtomicU64);

/// Start of the next unclaimed token block; starts at 1 so `0` can mean "not
/// cancellable" to hosts.
static NEXT_TOKEN: PaddedCounter = PaddedCounter(std::sync::atomic::AtomicU64::new(1));

/// Tokens a thread claims from [`NEXT_TOKEN`] at once: one shared RMW per
/// block instead of one per async dispatch.  Tokens stay unique (blocks never
/// overlap) and non-zero; a thread's consecutive tokens still fall on
/// consecutive shards.
const TOKEN_BLOCK: u64 = 1024;

thread_local! {
    /// This thread's unused token range `next..end` (empty until its first
    /// registration).
    static TOKENS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// A fresh, never-before-issued, non-zero token.
fn next_token() -> u64 {
    // Each claim advances by one more than a block: the next block then starts
    // on the next shard (`token % SHARDS`) instead of on the same one. Blocks
    // stride `TOKEN_BLOCK` apart, all congruent mod SHARDS, so the j-th token of
    // every thread's block landed on one shard and threads in step collided
    // (round 2, R2-CANCEL-1). The skipped token is never issued.
    let claim_block = || NEXT_TOKEN.0.fetch_add(TOKEN_BLOCK + 1, Ordering::Relaxed);
    // `with`, not `try_with`: a `const` `Cell` has no destructor, so it is
    // reachable for the whole life of the thread.
    TOKENS.with(|range| {
        let (mut next, mut end) = range.get();
        if next == end {
            next = claim_block();
            end = next + TOKEN_BLOCK;
        }
        range.set((next + 1, end));
        next
    })
}

/// Tokens are unique sequential integers, so they need no real hashing —
/// one Fibonacci multiply is enough; a trivial hasher also keeps the shard
/// maps `const`-constructible.
#[derive(Clone, Copy, Default)]
struct NoHash;

impl std::hash::BuildHasher for NoHash {
    type Hasher = IdentityHasher;

    fn build_hasher(&self) -> IdentityHasher {
        IdentityHasher(0)
    }
}

#[derive(Default)]
struct IdentityHasher(u64);

/// `2^64 / φ` (odd): multiplying by it spreads sequential keys over the
/// TOP bits too.  hashbrown takes its 7-bit control tag (`h2`) from the top
/// bits of the hash, so a bare identity hash gave every small token the same
/// tag and turned each probe into a full key compare.  Consecutive keys keep
/// different LOW bits, from which hashbrown takes the bucket.
const FIBONACCI: u64 = 0x9E37_79B9_7F4A_7C15;

impl std::hash::Hasher for IdentityHasher {
    fn finish(&self) -> u64 {
        self.0.wrapping_mul(FIBONACCI)
    }

    fn write(&mut self, bytes: &[u8]) {
        // Only `write_u64` is ever used (keys are `u64`); fold any other
        // input so the hasher stays total.
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        // The tokens of a map are all equal modulo `SHARDS`.  Hashed whole
        // they had equal low bits, so in a map of up to `SHARDS` buckets every
        // one started at the same bucket: one long run to probe, in which
        // (once it fills a group of 16) each removal leaves a tombstone.
        self.0 = n / SHARDS as u64;
    }
}

fn shard(token: u64) -> &'static Shard {
    // `SHARDS` is a power of two; the modulo keeps the index in range.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the value is reduced modulo SHARDS (64) first"
    )]
    &REGISTRY[(token % SHARDS as u64) as usize]
}

/// What [`Waker::will_wake`] compares: equal for two wakers of one task.
fn identity(waker: &Waker) -> [usize; 2] {
    [
        waker.data().addr(),
        std::ptr::from_ref(waker.vtable()).addr(),
    ]
}

/// A token's registry entry, as the wrapped future knows it.  Takes the entry
/// out when dropped, on every path: completed, cancelled, or never polled.
struct Registration {
    /// `0` once the entry is gone.
    token: u64,
    /// The shard's [`CancelCount`] when the entry was last seen in place.
    seen: u64,
    /// [`identity`] of the waker in the entry.  That clone keeps its task
    /// allocated, so no other task can have the same address meanwhile.
    waker: [usize; 2],
}

impl Registration {
    fn new(token: u64) -> Self {
        let shard = shard(token);
        let mut entries = shard.lock();
        entries.insert(token, Waker::noop().clone());
        // Read under the lock: a cancel of this token counts after it.
        let seen = shard.cancels.0.load(Ordering::Relaxed);
        drop(entries);
        Self {
            token,
            seen,
            waker: identity(Waker::noop()),
        }
    }

    /// Whether [`cancel`] took the entry out.  One load unless some token of
    /// the shard was cancelled since the last look.
    fn cancelled(&mut self) -> bool {
        let shard = shard(self.token);
        // `Relaxed`: a cancel this poll has to see happened before it (the
        // wake-up it answers, or whatever else ordered the two); one that
        // merely races it is found by `park`, under the lock.
        if shard.cancels.0.load(Ordering::Relaxed) == self.seen {
            return false;
        }
        let entries = shard.lock();
        self.seen = shard.cancels.0.load(Ordering::Relaxed);
        if entries.contains_key(&self.token) {
            return false;
        }
        self.token = 0;
        true
    }

    /// Leave the waiting task's `waker` in the entry (once per task: later
    /// polls find it there).  `true` when the entry is gone, cancelled
    /// meanwhile: nothing would wake the task.
    fn park(&mut self, waker: &Waker) -> bool {
        let identity = identity(waker);
        if identity == self.waker {
            return false;
        }
        // Declared before the lock guard, so what it ends up holding (the
        // replaced waker) is dropped after the unlock: cloning and dropping
        // run the executor's code.
        let mut waker = waker.clone();
        self.waker = identity;
        let mut entries = shard(self.token).lock();
        if let Some(entry) = entries.get_mut(&self.token) {
            std::mem::swap(entry, &mut waker);
            return false;
        }
        self.token = 0;
        true
    }

    /// Take the entry out if it is still there.
    fn end(&mut self) {
        if self.token != 0 {
            drop(shard(self.token).take(self.token, false));
            self.token = 0;
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.end();
    }
}

pin_project_lite::pin_project! {
    /// The future [`cancellable`] returns.  Hand-written: an `async` block would
    /// store `future` twice, as the value it captures and as the pinned local it
    /// moves it to, and double the size of the spawned task.
    struct Cancellable<F> {
        // `None` once it finished or was cancelled.
        #[pin]
        future: Option<F>,
        registration: Registration,
    }
}

impl<F: Future> Future for Cancellable<F> {
    type Output = Option<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let (mut future, registration) = (this.future, this.registration);
        let inner = future.as_mut().as_pin_mut();
        let inner = inner.expect("a cancellable future was polled after it finished");
        // Cancellation wins over a simultaneously ready inner future: the
        // host already gave up on the result.
        let output = if registration.cancelled() {
            None
        } else {
            match inner.poll(cx) {
                Poll::Ready(output) => Some(output),
                Poll::Pending if registration.park(cx.waker()) => None,
                Poll::Pending => return Poll::Pending,
            }
        };
        // The inner future and the entry are gone before the caller goes on.
        future.set(None);
        registration.end();
        Poll::Ready(output)
    }
}

/// Wrap `future` so the host can cancel it with [`cancel`].
///
/// Returns the non-zero token and a future that resolves to `Some(output)`
/// when `future` completes, or to `None` once the token was cancelled (the
/// inner future is dropped at that point, without being polled again).
/// Register-then-spawn: the token is live as soon as this returns, so the
/// host may cancel even before the returned future is first polled.
pub fn cancellable<F: Future>(future: F) -> (u64, impl Future<Output = Option<F::Output>>) {
    let token = next_token();
    let wrapped = Cancellable {
        future: Some(future),
        registration: Registration::new(token),
    };
    (token, wrapped)
}

/// Cancel the future registered under `token` (see [`cancellable`]).
///
/// Returns `true` when the registration was still live when cancelled: its
/// future is woken now and drops the inner work, resolving to `None` on its
/// next poll. A cancel racing the future's own completion from another
/// thread may still see the output delivered as `Some`; the host has given
/// up on it either way, so that is harmless.
/// Returns `false` for `0`, an unknown token, or one whose future already
/// finished or was dropped: cancelling late is always harmless.
pub fn cancel(token: u64) -> bool {
    shard(token).take(token, true).map(Waker::wake).is_some()
}

/// Number of currently registered (live, not yet cancelled) cancellable
/// futures across all shards — a diagnostic for leak checks.
pub fn cancellable_in_flight() -> usize {
    REGISTRY.iter().map(|s| s.lock().len()).sum()
}

#[cfg(all(test, not(vespera_loom)))]
mod tests {
    use std::{
        hash::{BuildHasher, Hasher},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize},
        },
        task::Wake,
    };

    use super::*;

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Counts its wake-ups; its reference count tells how many clones live.
    #[derive(Default)]
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn registered(token: u64) -> bool {
        shard(token).lock().contains_key(&token)
    }

    /// Pending `waits` times, then ready with `7`.
    fn waiting(mut waits: u32) -> impl Future<Output = u32> {
        std::future::poll_fn(move |_| {
            if waits == 0 {
                return Poll::Ready(7);
            }
            waits -= 1;
            Poll::Pending
        })
    }

    /// `cancel` wakes the future's task only after releasing the shard lock:
    /// a waker that touches the registry (here: reads it) must not deadlock
    /// on a lock its own `cancel` still holds.
    #[test]
    fn cancel_wakes_outside_the_shard_lock() {
        struct RegistryWaker(Arc<AtomicBool>);
        impl Wake for RegistryWaker {
            fn wake(self: Arc<Self>) {
                let _ = cancellable_in_flight();
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let woke = Arc::new(AtomicBool::new(false));
        let (token, fut) = cancellable(std::future::pending::<()>());
        let worker = std::thread::spawn({
            let woke = Arc::clone(&woke);
            move || {
                let waker = Waker::from(Arc::new(RegistryWaker(woke)));
                let mut cx = Context::from_waker(&waker);
                let mut fut = std::pin::pin!(fut);
                assert!(fut.as_mut().poll(&mut cx).is_pending());
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || done_tx.send(cancel(token)));
                let cancelled = done_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("cancel deadlocked waking under the shard lock");
                assert!(cancelled);
                assert_eq!(fut.as_mut().poll(&mut cx), Poll::Ready(None));
            }
        });
        worker.join().unwrap();
        assert!(woke.load(Ordering::SeqCst));
        assert!(!registered(token));
    }

    #[test]
    fn shards_and_counter_sit_on_their_own_cache_lines() {
        assert_eq!(std::mem::align_of::<Shard>(), 128);
        assert_eq!(std::mem::size_of::<Shard>(), 128);
        assert_eq!(std::mem::align_of::<PaddedCounter>(), 128);
        // The count every poll reads is not on the line of the lock.
        let line = |offset: usize| offset / 64;
        assert_ne!(
            line(std::mem::offset_of!(Shard, entries)),
            line(std::mem::offset_of!(Shard, cancels))
        );
    }

    #[tokio::test]
    async fn completes_with_output_and_deregisters() {
        let (token, fut) = cancellable(async { 7 });
        assert_ne!(token, 0);
        assert!(registered(token));
        assert_eq!(fut.await, Some(7));
        assert!(!registered(token), "finished futures deregister");
        assert!(!cancel(token), "cancelling a finished dispatch is a no-op");
    }

    #[tokio::test]
    async fn cancel_drops_the_pending_inner_future_promptly() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(Arc::clone(&dropped));
        let (token, fut) = cancellable(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        let task = tokio::spawn(fut);
        tokio::task::yield_now().await;
        assert!(!dropped.load(Ordering::SeqCst));
        assert!(cancel(token));
        assert_eq!(task.await.unwrap(), None);
        assert!(dropped.load(Ordering::SeqCst), "inner future dropped");
        assert!(!registered(token));
        assert!(!cancel(token), "second cancel is a no-op");
    }

    #[tokio::test]
    async fn cancel_before_first_poll_never_runs_the_inner_future() {
        let ran = Arc::new(AtomicBool::new(false));
        let ran2 = Arc::clone(&ran);
        let (token, fut) = cancellable(async move { ran2.store(true, Ordering::SeqCst) });
        assert!(cancel(token));
        assert_eq!(fut.await, None);
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn dropping_an_unpolled_future_deregisters() {
        let (token, fut) = cancellable(async {});
        assert!(registered(token));
        // Other tests run concurrently, so only a lower bound is stable.
        assert!(cancellable_in_flight() >= 1);
        drop(fut);
        assert!(!registered(token));
    }

    /// A dispatch that waits leaves ONE clone of its waker behind, however
    /// often it is polled, and one that then finishes by itself takes it back
    /// without waking the task that has just completed.  The inner future is
    /// gone by the time the output is out.
    #[test]
    fn a_finished_wait_wakes_nobody_and_leaves_nothing() {
        let task = Arc::new(Wakes::default());
        let waker = Waker::from(Arc::clone(&task));
        let mut cx = Context::from_waker(&waker);
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(Arc::clone(&dropped));
        let mut inner = waiting(3);
        let (token, fut) = cancellable(std::future::poll_fn(move |cx| {
            assert!(!flag.0.load(Ordering::SeqCst), "polled while it lives");
            Pin::new(&mut inner).poll(cx)
        }));
        let mut fut = std::pin::pin!(fut);
        assert_eq!(Arc::strong_count(&task), 2);
        for _ in 0..3 {
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            assert_eq!(Arc::strong_count(&task), 3, "one clone in the registry");
        }
        assert_eq!(fut.as_mut().poll(&mut cx), Poll::Ready(Some(7)));
        assert!(dropped.load(Ordering::SeqCst), "inner future dropped");
        assert!(!registered(token));
        assert_eq!(Arc::strong_count(&task), 2, "the clone is gone");
        assert_eq!(task.0.load(Ordering::SeqCst), 0, "nobody was woken");
    }

    /// A future polled by another task (moved between executors, or held in a
    /// `select!` of a new one) is woken where it waits now.
    #[test]
    fn cancel_wakes_the_task_that_polled_last() {
        let (first, last) = (Arc::new(Wakes::default()), Arc::new(Wakes::default()));
        let (token, fut) = cancellable(std::future::pending::<()>());
        let mut fut = std::pin::pin!(fut);
        for task in [&first, &last] {
            let waker = Waker::from(Arc::clone(task));
            let mut cx = Context::from_waker(&waker);
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(Arc::strong_count(&first), 1, "the stale waker is dropped");
        assert!(cancel(token));
        assert_eq!(first.0.load(Ordering::SeqCst), 0);
        assert_eq!(last.0.load(Ordering::SeqCst), 1);
    }

    /// The cancel lands while the inner future is being polled: the poll
    /// finds the entry gone when it wants to leave its waker there.
    #[test]
    fn a_cancel_during_the_poll_ends_that_poll() {
        let own_token = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let target = Arc::clone(&own_token);
        let (token, fut) = cancellable(std::future::poll_fn(move |_| {
            assert!(cancel(target.load(Ordering::SeqCst)));
            Poll::<()>::Pending
        }));
        own_token.store(token, Ordering::SeqCst);
        let waker = Waker::from(Arc::new(Wakes::default()));
        let mut cx = Context::from_waker(&waker);
        assert_eq!(std::pin::pin!(fut).poll(&mut cx), Poll::Ready(None));
        assert!(!registered(token));
    }

    /// Cancelling one token leaves the other futures of its shard alone; each
    /// looks its own entry up once and goes on.
    #[test]
    fn a_neighbour_in_the_shard_is_not_cancelled() {
        let (token, fut) = cancellable(waiting(2));
        let mut fut = std::pin::pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        let neighbour = loop {
            let (other, other_fut) = cancellable(std::future::pending::<()>());
            if std::ptr::eq(shard(other), shard(token)) {
                break (other, other_fut);
            }
        };
        assert!(cancel(neighbour.0));
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        assert!(registered(token));
        assert_eq!(fut.as_mut().poll(&mut cx), Poll::Ready(Some(7)));
    }

    #[test]
    #[should_panic(expected = "polled after it finished")]
    fn polling_a_finished_future_panics() {
        let (_, fut) = cancellable(async {});
        let mut fut = std::pin::pin!(fut);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(fut.as_mut().poll(&mut cx).is_ready());
        let _ = fut.as_mut().poll(&mut cx);
    }

    /// The spawned task holds the dispatch future once: the wrapper adds a
    /// few words, not a second copy.
    #[test]
    fn the_wrapper_stores_the_future_once() {
        let large = [0_u8; 4096];
        let future = async move {
            std::future::pending::<()>().await;
            std::hint::black_box(&large);
        };
        let plain = std::mem::size_of_val(&future);
        let (_, wrapped) = cancellable(future);
        let wrapped = std::mem::size_of_val(&wrapped);
        assert!(wrapped <= plain + 48, "{plain} B wrapped into {wrapped} B");
    }

    /// The room a burst made is given back once the shard is empty; an
    /// ordinary load keeps its room, so it allocates nothing.
    #[test]
    fn a_shard_gives_the_room_of_a_burst_back() {
        let shard = Shard::new();
        let fill_and_drain = |tokens: usize| {
            // Tokens of one shard, as in the registry.
            let tokens = (1..=tokens).map(|k| (k * SHARDS) as u64);
            for token in tokens.clone() {
                shard.lock().insert(token, Waker::noop().clone());
            }
            for token in tokens {
                assert!(shard.take(token, false).is_some());
            }
            shard.lock().capacity()
        };
        assert_eq!(fill_and_drain(1000), 0);
        assert_eq!(fill_and_drain(KEPT_ENTRIES + 2), 0);
        // Half of `KEPT_ENTRIES`: a map this small keeps no tombstones, which
        // would count as used room (larger ones do on some CPUs).
        assert_eq!(fill_and_drain(KEPT_ENTRIES / 2), KEPT_ENTRIES / 2);
        assert_eq!(shard.cancels.0.load(Ordering::SeqCst), 0);
    }

    /// `cancel` from another OS thread racing the future's own completion
    /// (the `AsyncDispatch.cancel0` vs runtime-worker race).  Either side may
    /// win — a late cancel can even report `true` while the output is
    /// `Some`, harmless because the host already gave up — but the entry is
    /// always gone afterwards (the `loom_*` models explore every order; Miri
    /// runs this one).
    #[test]
    fn cancel_racing_completion_from_another_thread_leaves_no_entry() {
        for _ in 0..4 {
            let (token, fut) = cancellable(async { 7 });
            let racer = std::thread::spawn(move || cancel(token));
            let output = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime")
                .block_on(fut);
            let won = racer.join().unwrap();
            assert!(output == Some(7) || (output.is_none() && won));
            assert!(!registered(token));
        }
    }

    /// Tokens come from per-thread blocks: unique across threads, never 0,
    /// consecutive within a thread (so they still spread over the shards),
    /// and a thread crossing a block boundary claims a fresh block.
    #[test]
    fn tokens_are_unique_across_threads_and_blocks() {
        let per_thread = usize::try_from(TOKEN_BLOCK).unwrap() + 3;
        let issued: Vec<Vec<u64>> = (0..4)
            .map(|_| std::thread::spawn(move || (0..per_thread).map(|_| next_token()).collect()))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        let mut all: Vec<u64> = issued.iter().flatten().copied().collect();
        assert!(all.iter().all(|&t| t != 0));
        for tokens in &issued {
            assert_eq!(tokens[1], tokens[0] + 1, "consecutive within a block");
        }
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 4 * per_thread, "no token issued twice");
    }

    /// The j-th token of 16 consecutive blocks must land on many shards, or
    /// threads doing their j-th registration in step collide on one lock (the
    /// blocks used to start on one shard: round 2, R2-CANCEL-1).
    #[test]
    fn the_same_offset_of_different_blocks_spreads_over_the_shards() {
        for offset in 0..8u64 {
            let shards: std::collections::HashSet<usize> = (0..16u64)
                .map(|block| {
                    let start = 1 + block * (TOKEN_BLOCK + 1);
                    std::ptr::from_ref(shard(start + offset)) as usize
                })
                .collect();
            assert!(
                shards.len() >= 12,
                "offset {offset}: 16 blocks use only {} shards",
                shards.len()
            );
        }
    }

    #[test]
    fn unknown_and_zero_tokens_are_not_cancellable() {
        assert!(!cancel(0));
        assert!(!cancel(u64::MAX));
    }

    #[test]
    fn identity_hasher_is_total() {
        let mut h = NoHash.build_hasher();
        h.write_u64(42 * SHARDS as u64);
        assert_eq!(h.finish(), 42u64.wrapping_mul(FIBONACCI));
        let mut h = IdentityHasher::default();
        h.write(&[1, 2]);
        assert_eq!(h.finish(), ((1u64 << 8) ^ 2).wrapping_mul(FIBONACCI));
    }

    /// Neighbouring tokens of one shard differ in the top bits (hashbrown's
    /// tag) and in the low ones (its bucket).
    #[test]
    fn the_tokens_of_a_shard_spread_over_tags_and_buckets() {
        let hashes = (1..=128u64).map(|k| NoHash.hash_one(k * SHARDS as u64 + 5));
        let spread = |bits: fn(u64) -> u64| {
            let distinct: std::collections::HashSet<u64> = hashes.clone().map(bits).collect();
            distinct.len()
        };
        let tags = spread(|hash| hash >> 57);
        assert!(tags > 64, "only {tags} distinct h2 tags");
        assert_eq!(spread(|hash| hash % 128), 128, "one bucket each");
    }
}

/// loom models: `RUSTFLAGS="--cfg vespera_loom" cargo test --release -p
/// vespera_inprocess --lib loom_`.  They run the real registry, future and
/// [`cancel`]; only the token is given, not claimed.
#[cfg(all(test, vespera_loom))]
mod loom_tests {
    use loom::sync::Condvar;
    use loom::thread;
    use std::sync::Arc;

    use super::*;

    const TOKEN: u64 = 1;

    fn registered<F>(future: F) -> Cancellable<F> {
        Cancellable {
            future: Some(future),
            registration: Registration::new(TOKEN),
        }
    }

    /// What an executor's waker wakes.  Not a `park::Parker`: loom takes an
    /// `unpark` of a thread that waits for a lock for the lock, and panics.
    struct Task {
        woken: Mutex<bool>,
        changed: Condvar,
    }

    impl Task {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                woken: Mutex::new(false),
                changed: Condvar::new(),
            })
        }

        fn sleep(&self) {
            let mut woken = self.woken.lock().unwrap();
            while !*woken {
                woken = self.changed.wait(woken).unwrap();
            }
            *woken = false;
        }
    }

    impl std::task::Wake for Task {
        fn wake(self: Arc<Self>) {
            *self.woken.lock().unwrap() = true;
            self.changed.notify_one();
        }
    }

    /// Poll, and sleep until woken between two polls, like an executor: loom
    /// reports a deadlock when a wake-up is lost.
    fn drive<F: Future>(mut future: Pin<Box<F>>) -> F::Output {
        let task = Task::new();
        let waker = Waker::from(Arc::clone(&task));
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                return output;
            }
            task.sleep();
        }
    }

    /// Waits for `done`, the way a channel does: leave the waker, then look
    /// again.
    struct Event {
        done: loom::sync::atomic::AtomicBool,
        waker: Mutex<Option<Waker>>,
    }

    impl Event {
        fn new() -> Self {
            Self {
                done: loom::sync::atomic::AtomicBool::new(false),
                waker: Mutex::new(None),
            }
        }

        fn poll(&self, cx: &Context<'_>) -> Poll<u32> {
            *self.waker.lock().unwrap() = Some(cx.waker().clone());
            if self.done.load(Ordering::Acquire) {
                Poll::Ready(7)
            } else {
                Poll::Pending
            }
        }

        fn set(&self) {
            self.done.store(true, Ordering::Release);
            let waker = self.waker.lock().unwrap().take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    /// A cancel ends a future that waits for good, wherever it lands: before
    /// the first poll, during a poll, between the poll and the sleep, or
    /// while the task sleeps.
    #[test]
    fn loom_a_cancel_always_ends_a_waiting_future() {
        loom::model(|| {
            let future = Box::pin(registered(std::future::pending::<()>()));
            let owner = thread::spawn(move || drive(future));
            assert!(cancel(TOKEN), "registered until it is cancelled");
            assert_eq!(owner.join().unwrap(), None);
            assert_eq!(cancellable_in_flight(), 0);
            assert!(!cancel(TOKEN));
        });
    }

    /// A cancel racing the inner future's own wake-up: the task never sleeps
    /// through both, the output is lost only to a cancel that took the entry,
    /// and no entry stays behind.
    #[test]
    fn loom_a_cancel_racing_the_completion_leaves_nothing() {
        loom::model(|| {
            let event = Arc::new(Event::new());
            let inner = {
                let event = Arc::clone(&event);
                std::future::poll_fn(move |cx| event.poll(cx))
            };
            let future = Box::pin(registered(inner));
            let owner = thread::spawn(move || drive(future));
            let canceller = thread::spawn(|| cancel(TOKEN));
            event.set();
            let output = owner.join().unwrap();
            let cancelled = canceller.join().unwrap();
            assert!(output == Some(7) || (output.is_none() && cancelled));
            assert_eq!(cancellable_in_flight(), 0);
        });
    }

    /// The future moves to another task between two polls while it is being
    /// cancelled: the cancel wakes the task that waits, or that task's own
    /// poll finds the entry gone.
    #[test]
    fn loom_a_cancel_finds_the_task_that_polled_last() {
        loom::model(|| {
            let mut future = Box::pin(registered(std::future::pending::<()>()));
            let canceller = thread::spawn(|| cancel(TOKEN));
            let first = Waker::from(Task::new());
            let polled = future.as_mut().poll(&mut Context::from_waker(&first));
            if polled.is_pending() {
                let owner = thread::spawn(move || drive(future));
                assert_eq!(owner.join().unwrap(), None);
            }
            assert!(canceller.join().unwrap());
            assert_eq!(cancellable_in_flight(), 0);
        });
    }
}
