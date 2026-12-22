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
//! - the wake-up is a `tokio::sync::oneshot` whose sender lives in the
//!   registry: [`cancel`] removes and drops it, which wakes the receiver even
//!   when the future is not currently parked on it.
//!
//! The registry is sharded so concurrent registrations from many host
//! threads rarely contend on the same lock.

use std::{
    collections::HashMap,
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
};

use tokio::sync::oneshot;

/// Registry shards.  Every async dispatch locks its shard twice (register,
/// then deregister or cancel), from whichever threads run it, so with few
/// shards the threads collide on a lock.  Round 2 re-measured a standalone model
/// of this registry (16 threads, register + cancel per op, free-running,
/// Windows host): 16 shards ~54 ns per operation of wall time, 64 shards ~17 ns;
/// one thread ~19 ns either way.  The earlier figures (80 / 38 / 28 ns on a
/// 12-core Ryzen) were not reproduced.  64 shards cost 8 KiB of statics.
const SHARDS: usize = 64;

type ShardMap = HashMap<u64, oneshot::Sender<Infallible>, NoHash>;

/// One registry shard, alone on its cache line(s): sequential tokens land
/// on adjacent shards, so unpadded mutexes (~48 B) would share lines and
/// bounce them between the threads registering / cancelling concurrently.
/// 128 B covers the adjacent-line prefetch pair of current x86 / Apple cores.
#[repr(align(128))]
struct Shard(Mutex<ShardMap>);

impl Shard {
    fn lock(&self) -> std::sync::MutexGuard<'_, ShardMap> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

static REGISTRY: [Shard; SHARDS] =
    [const { Shard(Mutex::new(HashMap::with_hasher(NoHash))) }; SHARDS];

/// [`AtomicU64`] on its own cache line, apart from the shards it indexes.
#[repr(align(128))]
struct PaddedCounter(AtomicU64);

/// Start of the next unclaimed token block; starts at 1 so `0` can mean "not
/// cancellable" to hosts.
static NEXT_TOKEN: PaddedCounter = PaddedCounter(AtomicU64::new(1));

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
/// tag and turned each probe into a full key compare.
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
        self.0 = n;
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

/// Removes the token from the registry when the wrapped future is dropped,
/// on every path: completed, cancelled, or never polled.
struct Deregister(u64);

impl Drop for Deregister {
    fn drop(&mut self) {
        // The sender drops after the guard (statement end): never wake
        // under the shard lock.
        let sender = shard(self.0).lock().remove(&self.0);
        drop(sender);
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
    let (tx, mut rx) = oneshot::channel::<Infallible>();
    shard(token).lock().insert(token, tx);
    let guard = Deregister(token);
    let wrapped = async move {
        let _guard = guard;
        let mut future = std::pin::pin!(future);
        // On `None` this async block returns at once, dropping the pinned
        // inner future (and the guard) without polling it again.
        std::future::poll_fn(|cx| {
            // Cancellation wins over a simultaneously ready inner future:
            // the host already gave up on the result.  The sender is only
            // ever dropped (never sends), so a ready receiver means
            // "cancelled".
            if Pin::new(&mut rx).poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            future.as_mut().poll(cx).map(Some)
        })
        .await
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
    // Taken out under the lock, dropped (waking the future's task) after
    // it is released: the wake-up may run arbitrary waker code, which must
    // neither lengthen the critical section nor re-enter the shard.
    let sender = shard(token).lock().remove(&token);
    sender.is_some()
}

/// Number of currently registered (live, not yet cancelled) cancellable
/// futures across all shards — a diagnostic for leak checks.
pub fn cancellable_in_flight() -> usize {
    REGISTRY.iter().map(|s| s.lock().len()).sum()
}

#[cfg(test)]
mod tests {
    use std::{
        hash::{BuildHasher, Hasher},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use super::*;

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn registered(token: u64) -> bool {
        shard(token).lock().contains_key(&token)
    }

    /// `cancel` wakes the future's task only after releasing the shard lock:
    /// a waker that touches the registry (here: reads it) must not deadlock
    /// on a lock its own `cancel` still holds.
    #[test]
    fn cancel_wakes_outside_the_shard_lock() {
        struct RegistryWaker(Arc<AtomicBool>);
        impl std::task::Wake for RegistryWaker {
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
                let waker = std::task::Waker::from(Arc::new(RegistryWaker(woke)));
                let mut cx = std::task::Context::from_waker(&waker);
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
        assert_eq!(std::mem::align_of::<PaddedCounter>(), 128);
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

    /// `cancel` from another OS thread racing the future's own completion
    /// (the `AsyncDispatch.cancel0` vs runtime-worker race).  Either side may
    /// win — a late cancel can even report `true` while the output is
    /// `Some`, harmless because the host already gave up — but the entry is
    /// always gone afterwards and the registry / oneshot hand-off is
    /// race-free (run under Miri, which checks the latter).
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
        h.write_u64(42);
        assert_eq!(h.finish(), 42u64.wrapping_mul(FIBONACCI));
        let mut h = IdentityHasher::default();
        h.write(&[1, 2]);
        assert_eq!(h.finish(), ((1u64 << 8) ^ 2).wrapping_mul(FIBONACCI));
    }

    #[test]
    fn sequential_tokens_spread_over_the_top_seven_bits() {
        let tags: std::collections::HashSet<u64> = (1..=128u64)
            .map(|token| {
                let mut h = NoHash.build_hasher();
                h.write_u64(token);
                h.finish() >> 57
            })
            .collect();
        assert!(tags.len() > 64, "only {} distinct h2 tags", tags.len());
    }
}
