//! Per-thread reusable Java byte-array buffers for the streaming JNI
//! dispatch paths.
//!
//! Split out of `jni_impl.rs` to keep that file within the project's
//! 1000-line source cap.  Each streaming direction (request pull / response
//! push) keeps one cached array reference per thread (strong up to 64 KiB,
//! weak above: see *Sizing*), leased for the
//! duration of a dispatch and marked reusable only after the streaming
//! future returns normally (on a panic the lease's `Drop` discards the
//! cached slot, so the next dispatch installs a fresh pooled buffer instead
//! of aliasing the Java array that may still be in flight — the in-flight
//! closure holds its own strong global ref to that array).
//!
//! # Sizing (retained memory)
//!
//! The cached arrays are GC roots that live as long as their thread, so a
//! fixed chunk-size array per thread (256 KiB by default) pinned up to
//! `2 × 256 KiB × threads` of Java heap (≈ 100 MiB for 200 servlet threads)
//! whatever the traffic.  The arrays are sized to the traffic instead:
//!
//! * **push** (response): starts at [`MIN_STREAMING_BUFFER_BYTES`] (16 KiB);
//!   `LocalPush` grows it within a dispatch the first time a frame does not
//!   fit (straight to the power of two holding the frame, capped at the
//!   chunk size), and the grown array replaces the cached one.
//! * **pull** (request): sized up front by [`pull_buffer_len`] from the
//!   request's `Content-Length` (the next power of two, clamped to
//!   `[16 KiB, chunk size]`; the chunk size when unknown), so a body that fits
//!   one chunk is still read in ONE `InputStream.read` and the inline
//!   small-body fast path (which has to see the EOF too) keeps working.  A
//!   cached array at least that large is reused.
//! * **shrink**: after [`SHRINK_AFTER_SMALL_DISPATCHES`] consecutive
//!   dispatches that needed at most half of the cached array, the slot is
//!   dropped and the next dispatch starts small again.
//! * **retention cap**: the shrink above only runs on a later STREAMING
//!   dispatch, and a servlet thread that streamed one large body may serve
//!   DIRECT / SYNC requests for the rest of its life.  So only an array of at
//!   most [`MAX_RETAINED_STREAMING_BUFFER_BYTES`] (64 KiB) is kept through a
//!   strong global reference.  A larger one is kept through a JNI **weak**
//!   global reference ([`Retained::Weak`]): the next streaming dispatch on the
//!   thread reuses it when the garbage collector has not reclaimed it since
//!   (a thread that streams continuously keeps reusing one array between two
//!   collections), and an idle thread pins nothing — the array is collected
//!   like any unreachable object, whatever the thread does afterwards.  What
//!   a thread can pin is therefore `2 × 64 KiB`, not `2 × chunk size` (8 MiB
//!   per direction at the largest configurable chunk).
//! * **exited threads**: their references go to a graveyard (see
//!   `ThreadSlot`) released by the next JNI entry on any thread —
//!   [`drain_graveyard`] runs from every dispatch symbol, streaming or not.

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use jni::objects::{JByteArray, Weak};
use jni::sys::jbyteArray;

use super::streaming_chunk_size;
use crate::daemon_env::GlobalRef;
use crate::raw_jni;

/// Smallest (and initial) per-thread streaming array.
pub const MIN_STREAMING_BUFFER_BYTES: usize = 16 * 1024;

/// Consecutive dispatches needing at most half of the cached array after
/// which the cached array is dropped (the next dispatch allocates small).
pub const SHRINK_AFTER_SMALL_DISPATCHES: u8 = 8;

/// Largest per-thread array kept through a STRONG global reference between
/// dispatches.  Larger arrays are kept weakly (see the module docs), so an
/// idle thread never pins more than this per direction.
pub const MAX_RETAINED_STREAMING_BUFFER_BYTES: usize = 64 * 1024;

/// Whether a cached array of `size` bytes is kept through a strong global
/// reference (`true`) or only a weak one the collector may clear (`false`).
pub const fn retained_strongly(size: usize) -> bool {
    size <= MAX_RETAINED_STREAMING_BUFFER_BYTES
}

/// Whether a free cached array of `cached` bytes must be replaced for a
/// dispatch wanting `wanted` bytes under a chunk size of `chunk`: it is too
/// small, or larger than the (re)configured chunk size.
pub const fn must_replace(cached: usize, wanted: usize, chunk: usize) -> bool {
    cached < wanted || cached > chunk
}

thread_local! {
    static STREAMING_PULL_BUFFER: ThreadSlot = const { ThreadSlot(RefCell::new(None)) };
    static STREAMING_PUSH_BUFFER: ThreadSlot = const { ThreadSlot(RefCell::new(None)) };
}

/// Per-thread cache slot whose TLS destructor NEVER touches the JVM.
///
/// Dropping the last `Arc<GlobalRef>` attaches the current thread when it is
/// not attached, to issue `DeleteGlobalRef`.  Doing that
/// from a TLS destructor is unsound territory: the thread is mid-teardown, it
/// may already have been detached (a JVM thread exiting) and the VM may be
/// shutting down, and a panic there aborts the process.  So the destructor
/// only MOVES the cached array into [`GRAVEYARD`] (a lock + `Vec::push`, no
/// JNI); the array is released later by [`drain_graveyard`] on the next
/// checkout, from a thread that is attached by construction.  If even the
/// push fails, the array is deliberately leaked (`mem::forget`): leaking one
/// chunk-sized Java array per exiting thread is bounded and harmless, a
/// JNI call or panic inside a TLS destructor is not.
struct ThreadSlot(RefCell<Option<CachedStreamingChunkBuffer>>);

impl Drop for ThreadSlot {
    fn drop(&mut self) {
        if let Some(cached) = self.0.get_mut().take() {
            bury(cached.array);
        }
    }
}

/// Global (strong or weak) refs evicted by exiting threads, awaiting release
/// on an attached thread.  Holds at most two entries (pull + push) per exited
/// thread that ever streamed, and is emptied by the next JNI dispatch entry on
/// any thread ([`drain_graveyard`]).
static GRAVEYARD: Mutex<Vec<Retained>> = Mutex::new(Vec::new());

/// Set (under the [`GRAVEYARD`] lock) after a burial, cleared by the drain
/// that takes it: the per-dispatch [`drain_graveyard`] then costs one shared
/// atomic load instead of a global lock round-trip while nothing is buried —
/// i.e. always, except right after a streaming thread exits.
static GRAVEYARD_PENDING: AtomicBool = AtomicBool::new(false);

fn bury(array: Retained) {
    let mut pending = Some(array);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut graveyard = GRAVEYARD.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(array) = pending.take() {
            graveyard.push(array);
            GRAVEYARD_PENDING.store(true, Ordering::Release);
        }
    }));
    // Push failed (poisoned allocator / unwinding): leak rather than run
    // `GlobalRef::drop` / `Weak::drop` (an attach) inside a TLS destructor.
    if let Some(array) = pending {
        std::mem::forget(array);
    }
}

/// Release the refs buried by exited threads.  Called at the top of every
/// dispatch symbol — streaming or not: a thread pool that stopped streaming
/// must still release what its exited threads buried — i.e. on a
/// JVM-attached thread inside a JNI call, so `GlobalRef::drop` / `Weak::drop`
/// resolve the env via `GetEnv` without a fresh attach (`DeleteGlobalRef` and
/// `DeleteWeakGlobalRef` are exception-safe and create no local reference).
/// One relaxed atomic load while nothing is buried.
#[inline]
pub fn drain_graveyard() {
    // A burial racing this check is drained by the next dispatch: its flag
    // is set after the push, so it is never lost.
    if GRAVEYARD_PENDING.load(Ordering::Relaxed) {
        drain_graveyard_slow();
    }
}

/// The vec is taken under the lock and dropped outside it.
#[cold]
fn drain_graveyard_slow() {
    if !GRAVEYARD_PENDING.swap(false, Ordering::Acquire) {
        return;
    }
    // A panic here (a jni-rs assertion while deleting a ref) must not take
    // down the dispatch that happened to run the drain; whatever was not
    // released then is leaked, like a failed burial.
    let _ = std::panic::catch_unwind(|| {
        let buried = std::mem::take(&mut *GRAVEYARD.lock().unwrap_or_else(PoisonError::into_inner));
        drop(buried);
    });
}

/// A global reference to a Java `byte[]`, shared by the per-thread cache and
/// the dispatch using it.
pub type StreamingChunkBuffer = Arc<GlobalRef>;

/// How the per-thread cache holds its array between dispatches (see
/// [`retained_strongly`]).
pub enum Retained {
    /// At most [`MAX_RETAINED_STREAMING_BUFFER_BYTES`]: a GC root for the
    /// thread's life (the same global the dispatch uses).
    Strong(StreamingChunkBuffer),
    /// Larger: a weak global reference.  A dispatch holds its own strong
    /// reference for as long as the array is in use, so the collector can only
    /// reclaim the array between dispatches.
    Weak(Weak<JByteArray<'static>>),
}

/// The array of a push checkout.
pub enum PushArray {
    /// The cache's strong global (or a throwaway's).
    Global(StreamingChunkBuffer),
    /// A weakly cached array: a local reference of the native frame, which is
    /// where the whole response is written from.
    Local(jbyteArray),
}

/// The cache's reference for the local `array` of `size` bytes: for a
/// strongly retained size `existing` (the dispatch's strong global, when it
/// has one) or a fresh global, else a weak global.
pub fn retain_array(
    env: &jni::Env<'_>,
    array: &JByteArray<'_>,
    size: usize,
    existing: Option<&StreamingChunkBuffer>,
) -> jni::errors::Result<Retained> {
    if !retained_strongly(size) {
        return Ok(Retained::Weak(env.new_weak_ref(array)?));
    }
    Ok(Retained::Strong(match existing {
        Some(global) => Arc::clone(global),
        None => new_global_array(env, array.as_raw())?,
    }))
}

/// A global reference to `array` (a non-null local or weak one).
fn new_global_array(
    env: &jni::Env<'_>,
    array: jbyteArray,
) -> jni::errors::Result<StreamingChunkBuffer> {
    let vm = env.get_java_vm()?;
    // SAFETY: the env of the native method running on this thread, with no
    // exception pending; `array` is a live non-null reference.
    unsafe { GlobalRef::new(env.get_raw(), vm, array) }
        .map(Arc::new)
        .ok_or(jni::errors::Error::NullPtr("NewGlobalRef"))
}

/// A local `byte[]` of `size` bytes, which lives until the native method
/// returns.  `Err` leaves the `OutOfMemoryError` pending.
fn new_local_array<'local>(
    env: &jni::Env<'local>,
    size: usize,
) -> jni::errors::Result<JByteArray<'local>> {
    let size = jni::sys::jsize::try_from(size)
        .map_err(|_| jni::errors::Error::JniCall(jni::errors::JniError::InvalidArguments))?;
    // SAFETY: as in `new_global_array`; `size` is not negative.  The new
    // reference belongs to the current local frame.
    unsafe {
        let array = raw_jni::new_byte_array(env.get_raw(), size)
            .ok_or(jni::errors::Error::JavaException)?;
        Ok(JByteArray::from_raw(env, array))
    }
}

#[derive(Clone, Copy)]
pub enum StreamingBufferRole {
    Pull,
    Push,
}

impl StreamingBufferRole {
    fn with_cache<R>(
        self,
        callback: impl FnOnce(&RefCell<Option<CachedStreamingChunkBuffer>>) -> R,
    ) -> R {
        match self {
            Self::Pull => STREAMING_PULL_BUFFER.with(|slot| callback(&slot.0)),
            Self::Push => STREAMING_PUSH_BUFFER.with(|slot| callback(&slot.0)),
        }
    }
}

struct CachedStreamingChunkBuffer {
    size: usize,
    array: Retained,
    checked_out: bool,
    /// Consecutive released dispatches that needed at most half of `size`.
    small_streak: u8,
}

/// A checked-out streaming array: the array, its length, and the lease
/// (`None` for a throwaway array, see [`checkout`]).
pub struct CheckedOutBuffer<A = StreamingChunkBuffer> {
    pub array: A,
    pub len: usize,
    pub lease: Option<StreamingChunkBufferLease>,
}

// Released after the streaming future returns normally via
// [`Self::mark_reusable`], which flips `checked_out` back to `false`.
//
// If a panic instead unwinds through a dispatch — while the request producer
// may STILL be parked in `InputStream.read` on a `spawn_blocking` thread — the
// lease is dropped WITHOUT `mark_reusable`, and its [`Drop`] DISCARDS the
// cached slot entirely, so pooling recovers on the next dispatch.
//
// Discarding is safe against the still-running producer: the in-flight closure
// holds an `Arc` clone of the cached `GlobalRef`, so dropping the
// cache's `Arc` cannot delete the JVM global ref out from under the producer,
// and the next dispatch installs a brand-new buffer that can never alias the
// one still in flight.
pub struct StreamingChunkBufferLease {
    role: StreamingBufferRole,
    released: bool,
}

impl StreamingChunkBufferLease {
    const fn new(role: StreamingBufferRole) -> Self {
        Self {
            role,
            released: false,
        }
    }

    /// Release the lease after a dispatch that returned normally: the cached
    /// buffer (or `grown`, the larger array the dispatch switched to) is free
    /// for reuse by the next dispatch on this thread.  `needed` is the size
    /// this dispatch actually needed, the shrink policy's input.
    fn mark_reusable(mut self, needed: usize, grown: Option<(Retained, usize)>) {
        // References replaced here are dropped after the slot borrow ends
        // (their `Drop` makes a JNI call on this attached thread).
        let retired = self.role.with_cache(|cache| {
            let mut slot = cache.borrow_mut();
            let Some(cached) = slot.as_mut() else {
                // The slot was discarded meanwhile: keep nothing.
                return (grown.map(|(array, _)| array), None);
            };
            cached.checked_out = false;
            let replaced = grown.map(|(array, size)| {
                cached.size = size;
                cached.small_streak = 0;
                std::mem::replace(&mut cached.array, array)
            });
            cached.small_streak = next_small_streak(cached.small_streak, needed, cached.size);
            let shrunk = (cached.small_streak >= SHRINK_AFTER_SMALL_DISPATCHES)
                .then(|| slot.take())
                .flatten();
            (replaced, shrunk)
        });
        drop(retired);
        // Mark released so the `Drop` below is a no-op for this clean release.
        self.released = true;
    }
}

/// The shrink streak after a dispatch that needed `needed` bytes of a cached
/// array of `size`: one more when it needed at most half (and the array is
/// above the minimum), else reset.
pub const fn next_small_streak(streak: u8, needed: usize, size: usize) -> u8 {
    if size > MIN_STREAMING_BUFFER_BYTES && needed <= size / 2 {
        streak.saturating_add(1)
    } else {
        0
    }
}

impl Drop for StreamingChunkBufferLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        // Dropped WITHOUT `mark_reusable` — a panic unwound through the
        // streaming dispatch.  Discard the cached slot (see the type doc) so
        // the next dispatch reinstalls a fresh pooled buffer instead of
        // forever allocating throwaways; the in-flight closure's own global
        // ref keeps the array alive, so clearing the cache reference here can
        // never alias or free a buffer still in flight.
        let discarded = self.role.with_cache(|cache| cache.borrow_mut().take());
        drop(discarded);
    }
}

/// Release a pull lease after a bidirectional dispatch, honouring a request
/// producer that may have been DETACHED (bounded join, see
/// `vespera_inprocess::REQUEST_PRODUCER_JOIN_GRACE`) while still parked in
/// `InputStream.read` writing into the pull array.
///
/// `producer_dropped` is `true` when the pull closure (which owns the array
/// reference handed to Java) has been dropped.  Only then is the cached array
/// provably idle and safe to reuse; otherwise the lease is dropped un-released,
/// which DISCARDS the slot so the next dispatch installs a fresh array instead
/// of aliasing the one the detached producer may still fill.  `needed` is the
/// pull size the dispatch asked for.
pub fn release_pull_lease(
    lease: Option<StreamingChunkBufferLease>,
    needed: usize,
    producer_dropped: bool,
) {
    if producer_dropped {
        mark_streaming_buffer_reusable(lease, needed, None);
    } else {
        drop(lease);
    }
}

fn new_streaming_chunk_buffer(
    env: &mut jni::Env<'_>,
    size: usize,
) -> jni::errors::Result<StreamingChunkBuffer> {
    let local = new_local_array(env, size)?;
    new_global_array(env, local.as_raw())
}

/// A fresh `byte[]` of `size` bytes for the cache: the dispatch's strong
/// global and the cache's own reference to the same array ([`retain_array`]).
fn new_cached_buffer(
    env: &mut jni::Env<'_>,
    size: usize,
) -> jni::errors::Result<(StreamingChunkBuffer, Retained)> {
    let local = new_local_array(env, size)?;
    let global = new_global_array(env, local.as_raw())?;
    let retained = retain_array(env, &local, size, Some(&global))?;
    Ok((global, retained))
}

/// Check out a request-pull array of at least `wanted` bytes (see
/// [`checkout`]): always a global reference, the pull runs on any thread.
pub fn checkout_pull_buffer(
    env: &mut jni::Env<'_>,
    wanted: usize,
) -> jni::errors::Result<CheckedOutBuffer> {
    checkout(
        env,
        StreamingBufferRole::Pull,
        wanted,
        |array| array,
        |env, cached| new_global_array(env, cached).ok(),
    )
}

/// Check out a response-push array (see [`checkout`]); `LocalPush` grows it.
pub fn checkout_push_buffer(
    env: &mut jni::Env<'_>,
) -> jni::errors::Result<CheckedOutBuffer<PushArray>> {
    checkout(
        env,
        StreamingBufferRole::Push,
        MIN_STREAMING_BUFFER_BYTES,
        PushArray::Global,
        // SAFETY: as in `new_global_array`.
        |env, cached| unsafe {
            raw_jni::new_local_ref(env.get_raw(), cached).map(PushArray::Local)
        },
    )
}

/// Check out a streaming array of at least `wanted` bytes (clamped to
/// `[MIN_STREAMING_BUFFER_BYTES, chunk size]`) for `role`.  `strong` wraps a
/// global reference; `revive` makes a strong reference from a weakly cached
/// one (`None`: the collector reclaimed the array).
fn checkout<A>(
    env: &mut jni::Env<'_>,
    role: StreamingBufferRole,
    wanted: usize,
    strong: impl Fn(StreamingChunkBuffer) -> A,
    revive: impl Fn(&jni::Env<'_>, jbyteArray) -> Option<A>,
) -> jni::errors::Result<CheckedOutBuffer<A>> {
    drain_graveyard();
    let chunk = streaming_chunk_size();
    let wanted = wanted.clamp(MIN_STREAMING_BUFFER_BYTES.min(chunk), chunk);
    role.with_cache(|cache| {
        let mut slot = cache.borrow_mut();
        match slot.as_mut() {
            // Still checked out — a concurrent (re-entrant) dispatch on this
            // thread holds it. Hand back a throwaway, unpooled buffer and
            // leave the cache untouched so we never alias a Java array that
            // may still be in flight.
            Some(cached) if cached.checked_out => {
                return Ok(CheckedOutBuffer {
                    array: strong(new_streaming_chunk_buffer(env, wanted)?),
                    len: wanted,
                    lease: None,
                });
            }
            // Free to reuse — replace the backing array only when it is too
            // small for this dispatch, larger than the configured chunk
            // size, or (weakly held) reclaimed by the collector meanwhile;
            // then lease it back to the caller.
            Some(cached) => {
                let reused = if must_replace(cached.size, wanted, chunk) {
                    None
                } else {
                    match &cached.array {
                        Retained::Strong(array) => Some(strong(Arc::clone(array))),
                        Retained::Weak(array) => revive(env, array.as_raw()),
                    }
                };
                let array = if let Some(array) = reused {
                    array
                } else {
                    let (array, retained) = new_cached_buffer(env, wanted)?;
                    // The replaced reference is deleted here, on this
                    // attached thread; the slot is not checked out, so it is
                    // never the only reference to an array in flight.
                    cached.array = retained;
                    cached.size = wanted;
                    cached.small_streak = 0;
                    strong(array)
                };
                cached.checked_out = true;
                return Ok(CheckedOutBuffer {
                    array,
                    len: cached.size,
                    lease: Some(StreamingChunkBufferLease::new(role)),
                });
            }
            // Empty slot — fall through to install a fresh cached buffer.
            None => {}
        }
        let (dispatch_array, array) = new_cached_buffer(env, wanted)?;
        *slot = Some(CachedStreamingChunkBuffer {
            size: wanted,
            array,
            checked_out: true,
            small_streak: 0,
        });
        Ok(CheckedOutBuffer {
            array: strong(dispatch_array),
            len: wanted,
            lease: Some(StreamingChunkBufferLease::new(role)),
        })
    })
}

/// Release a lease after a dispatch that returned normally (see
/// [`StreamingChunkBufferLease::mark_reusable`]).
pub fn mark_streaming_buffer_reusable(
    lease: Option<StreamingChunkBufferLease>,
    needed: usize,
    grown: Option<(Retained, usize)>,
) {
    if let Some(lease) = lease {
        lease.mark_reusable(needed, grown);
    }
}

/// Release a push lease with the report of its finished `LocalPush`.
pub fn release_push_lease(
    lease: Option<StreamingChunkBufferLease>,
    report: crate::streaming_closures::PushReport,
) {
    mark_streaming_buffer_reusable(lease, report.needed, report.grown);
}

/// The pull array length for a request whose wire header is `header_wire`:
/// the next power of two of its `Content-Length`, clamped to
/// `[MIN_STREAMING_BUFFER_BYTES, chunk]`; `chunk` when it declares none.
pub fn pull_buffer_len(header_wire: &[u8], chunk: usize) -> usize {
    declared_content_length(header_wire).map_or(chunk, |len| {
        usize::try_from(len)
            .ok()
            .and_then(usize::checked_next_power_of_two)
            .unwrap_or(usize::MAX)
            .clamp(MIN_STREAMING_BUFFER_BYTES.min(chunk), chunk)
    })
}

/// A cheap scan of the request wire header JSON for a `content-length`
/// header value (`"content-length":"<digits>"`, the shape the Java codec
/// writes; name matched ASCII case-insensitively).
///
/// It only SIZES the pull array: a wrong or missing answer costs extra
/// `InputStream.read` round trips (too small) or retained bytes (too large),
/// never correctness — every read is bounded by the actual array length.  So
/// a full JSON parse (done again by the dispatch itself, inside
/// `vespera_inprocess`, which does not hand the parsed header back) is not
/// worth it.
///
/// The scan runs once per bidirectional dispatch over the whole header, so it
/// is vectorised: `memchr::memmem` finds each `":"` (the only case-free part
/// of the key: one candidate per string-valued member, i.e. per header), and
/// only the 15 bytes before a candidate are compared case-insensitively with
/// the name.  The previous `windows(18)` scan compared a window at every byte
/// offset (see the `content_length_scan_micro_bench` numbers).
pub fn declared_content_length(header_wire: &[u8]) -> Option<u64> {
    const NAME: &[u8] = b"\"content-length";
    const SEPARATOR: &[u8] = b"\":\"";
    static SEPARATORS: std::sync::LazyLock<memchr::memmem::Finder<'static>> =
        std::sync::LazyLock::new(|| memchr::memmem::Finder::new(SEPARATOR));
    let pos = SEPARATORS.find_iter(header_wire).find(|&pos| {
        pos.checked_sub(NAME.len())
            .is_some_and(|start| header_wire[start..pos].eq_ignore_ascii_case(NAME))
    })?;
    let digits = &header_wire[pos + SEPARATOR.len()..];
    let end = digits.iter().position(|b| !b.is_ascii_digit())?;
    if end == 0 || digits[end] != b'"' {
        return None;
    }
    std::str::from_utf8(&digits[..end]).ok()?.parse().ok()
}

/// The pull + push per-thread chunk buffers (and their leases) acquired
/// together for one bidirectional streaming dispatch.
pub struct PullPushBuffers {
    pub pull: CheckedOutBuffer,
    /// The pull size this dispatch asked for (the shrink policy input).
    pub pull_wanted: usize,
    pub push: CheckedOutBuffer<PushArray>,
}

/// Check out the pull (sized `pull_wanted`) + push chunk buffers for a
/// bidirectional stream in one step.  Pull and push run concurrently on
/// different threads, so each direction gets its own per-thread cached
/// buffer.
///
/// If the push checkout fails after the pull buffer was already leased, the
/// pull lease is released before returning the error so a half-acquired pair
/// never leaks a leased buffer.
pub fn checkout_pull_push_buffers(
    env: &mut jni::Env<'_>,
    pull_wanted: usize,
) -> jni::errors::Result<PullPushBuffers> {
    let pull = checkout_pull_buffer(env, pull_wanted)?;
    let push = match checkout_push_buffer(env) {
        Ok(checked_out) => checked_out,
        Err(err) => {
            mark_streaming_buffer_reusable(pull.lease, pull_wanted, None);
            return Err(err);
        }
    };
    Ok(PullPushBuffers {
        pull,
        pull_wanted,
        push,
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{
        GRAVEYARD_PENDING, MAX_RETAINED_STREAMING_BUFFER_BYTES, MIN_STREAMING_BUFFER_BYTES,
        SHRINK_AFTER_SMALL_DISPATCHES, declared_content_length, drain_graveyard, must_replace,
        next_small_streak, pull_buffer_len, retained_strongly,
    };

    const CHUNK: usize = 256 * 1024;

    fn wire(json: &str) -> Vec<u8> {
        let mut wire = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
        wire.extend_from_slice(json.as_bytes());
        wire
    }

    #[rstest]
    #[case::java_codec(
        r#"{"v":1,"method":"POST","path":"/e","headers":{"content-length":"65536"}}"#,
        Some(65_536)
    )]
    #[case::mixed_case(r#"{"headers":{"Content-Length":"12"}}"#, Some(12))]
    #[case::absent(r#"{"v":1,"method":"POST","path":"/e","headers":{}}"#, None)]
    #[case::empty_value(r#"{"headers":{"content-length":""}}"#, None)]
    #[case::not_a_number(r#"{"headers":{"content-length":"12x"}}"#, None)]
    #[case::truncated(r#"{"headers":{"content-length":"12"#, None)]
    #[case::overflowing(r#"{"headers":{"content-length":"99999999999999999999999"}}"#, None)]
    fn content_length_scan(#[case] json: &str, #[case] expected: Option<u64>) {
        assert_eq!(declared_content_length(&wire(json)), expected);
    }

    #[rstest]
    #[case::unknown(None, CHUNK)]
    #[case::tiny(Some(64), MIN_STREAMING_BUFFER_BYTES)]
    #[case::exact_power(Some(65_536), 65_536)]
    #[case::rounds_up(Some(65_537), 131_072)]
    #[case::at_chunk(Some(262_144), CHUNK)]
    #[case::above_chunk(Some(10_000_000), CHUNK)]
    #[case::zero(Some(0), MIN_STREAMING_BUFFER_BYTES)]
    fn pull_buffer_sizing(#[case] content_length: Option<u64>, #[case] expected: usize) {
        let json = content_length.map_or_else(
            || r#"{"headers":{}}"#.to_owned(),
            |len| format!(r#"{{"headers":{{"content-length":"{len}"}}}}"#),
        );
        assert_eq!(pull_buffer_len(&wire(&json), CHUNK), expected);
    }

    /// A configured chunk below the 16 KiB minimum wins (the clamp's upper
    /// bound): the array never exceeds the chunk size.
    #[test]
    fn pull_buffer_never_exceeds_a_small_chunk() {
        let json = r#"{"headers":{"content-length":"1000000"}}"#;
        assert_eq!(pull_buffer_len(&wire(json), 4096), 4096);
        assert_eq!(pull_buffer_len(&wire(r#"{"headers":{}}"#), 4096), 4096);
    }

    /// The scan this module used before `memchr::memmem`: the oracle of the
    /// differential test and the baseline of the micro-bench below.
    fn declared_content_length_scalar(header_wire: &[u8]) -> Option<u64> {
        const KEY: &[u8] = b"\"content-length\":\"";
        let pos = header_wire
            .windows(KEY.len())
            .position(|window| window.eq_ignore_ascii_case(KEY))?;
        let digits = &header_wire[pos + KEY.len()..];
        let end = digits.iter().position(|b| !b.is_ascii_digit())?;
        if end == 0 || digits[end] != b'"' {
            return None;
        }
        std::str::from_utf8(&digits[..end]).ok()?.parse().ok()
    }

    /// A request wire header of about `target` bytes in the Java codec's
    /// shape, with `content-length` as its LAST header (the worst case: the
    /// whole header is scanned) when `declared` is set.
    fn sized_header(target: usize, declared: Option<u64>) -> Vec<u8> {
        use std::fmt::Write as _;

        let mut json = String::from(r#"{"v":1,"method":"POST","path":"/upload","headers":{"#);
        let mut n = 0;
        while json.len() + 48 < target {
            let _ = write!(json, r#""x-forwarded-header-{n}":"value-{n}-abcdefghij","#);
            n += 1;
        }
        json.push_str(r#""content-type":"application/octet-stream""#);
        if let Some(len) = declared {
            let _ = write!(json, r#","content-length":"{len}""#);
        }
        json.push_str("}}");
        wire(&json)
    }

    /// The vectorised scan answers exactly what the scalar one did.
    #[rstest]
    #[case::java_codec(r#"{"headers":{"a":"b","content-length":"65536"}}"#)]
    #[case::mixed_case(r#"{"headers":{"Content-LENGTH":"12"}}"#)]
    #[case::absent(r#"{"v":1,"method":"POST","path":"/e","headers":{}}"#)]
    #[case::empty_value(r#"{"headers":{"content-length":""}}"#)]
    #[case::not_a_number(r#"{"headers":{"content-length":"12x"}}"#)]
    #[case::truncated(r#"{"headers":{"content-length":"12"#)]
    #[case::first_wins(r#"{"headers":{"content-length":"x","Content-Length":"7"}}"#)]
    #[case::name_suffix_only(r#"{"headers":{"x-content-length":"9"}}"#)]
    #[case::name_at_the_start(r#""content-length":"3""#)]
    #[case::separator_at_the_start(r#"":"3""#)]
    #[case::escaped_in_a_value(r#"{"headers":{"a":"\"content-length\":\"5\""}}"#)]
    #[case::empty("")]
    fn the_scan_matches_the_scalar_scan(#[case] json: &str) {
        let wire = wire(json);
        assert_eq!(
            declared_content_length(&wire),
            declared_content_length_scalar(&wire)
        );
        // Without the length prefix too (a candidate at offset 0).
        assert_eq!(
            declared_content_length(json.as_bytes()),
            declared_content_length_scalar(json.as_bytes())
        );
    }

    #[rstest]
    #[case::small(256)]
    #[case::typical(2 * 1024)]
    #[case::large(8 * 1024)]
    fn the_scan_matches_on_sized_headers(#[case] target: usize) {
        for declared in [None, Some(0), Some(65_536), Some(u64::MAX)] {
            let header = sized_header(target, declared);
            assert_eq!(declared_content_length(&header), declared);
            assert_eq!(declared_content_length_scalar(&header), declared);
        }
    }

    /// Differential run: header-like byte soup glued from the pieces the scan
    /// looks at (the name in both cases, cut short and doubled, separators
    /// that overlap, digits, quotes, escapes).  `memmem` reports
    /// non-overlapping `":"` candidates, so `":":"` is where a candidate
    /// could be skipped; none that follows the name ever is.
    #[test]
    fn the_scan_matches_the_scalar_scan_on_header_soup() {
        const PIECES: [&str; 20] = [
            "\"content-length\":\"",
            "\"Content-Length\":\"",
            "\"content-length",
            "content-length",
            "ontent-length\":\"",
            "\":\"",
            "\":",
            ":\"",
            "\"",
            ":",
            "0",
            "42",
            "18446744073709551615",
            "18446744073709551616",
            "x",
            "\\",
            ",",
            "{",
            "\"}",
            "\"content-lengt",
        ];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % bound as u64).unwrap()
        };
        let (mut found, mut soup) = (0_u32, Vec::new());
        for _ in 0..50_000 {
            soup.clear();
            for _ in 0..=next(9) {
                soup.extend_from_slice(PIECES[next(PIECES.len())].as_bytes());
            }
            let scalar = declared_content_length_scalar(&soup);
            assert_eq!(
                declared_content_length(&soup),
                scalar,
                "{:?}",
                String::from_utf8_lossy(&soup)
            );
            found += u32::from(scalar.is_some());
        }
        assert!(found > 500, "only {found} soups declared a length");
    }

    /// Micro-bench of the per-dispatch header scan (not a test: timings).
    /// `cargo test -p vespera_jni --release --lib content_length_scan_micro_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "micro-benchmark: run explicitly with --release --ignored --nocapture"]
    fn content_length_scan_micro_bench() {
        fn time(scan: fn(&[u8]) -> Option<u64>, header: &[u8]) -> f64 {
            const ITERS: u32 = 200_000;
            let mut best = f64::MAX;
            for _ in 0..7 {
                let started = std::time::Instant::now();
                for _ in 0..ITERS {
                    std::hint::black_box(scan(std::hint::black_box(header)));
                }
                best = best.min(started.elapsed().as_secs_f64() * 1e9 / f64::from(ITERS));
            }
            best
        }
        for target in [256, 2 * 1024, 8 * 1024] {
            for declared in [Some(65_536), None] {
                let header = sized_header(target, declared);
                println!(
                    "header {:>5} B, content-length {:<7}: scalar {:>8.1} ns, memmem {:>7.1} ns",
                    header.len(),
                    if declared.is_some() { "last" } else { "absent" },
                    time(declared_content_length_scalar, &header),
                    time(declared_content_length, &header),
                );
            }
        }
    }

    /// Only arrays up to 64 KiB stay GC roots between dispatches; anything
    /// larger (up to the 8 MiB maximum chunk) is held weakly.
    #[rstest]
    #[case::minimum(MIN_STREAMING_BUFFER_BYTES, true)]
    #[case::at_the_cap(MAX_RETAINED_STREAMING_BUFFER_BYTES, true)]
    #[case::just_above(MAX_RETAINED_STREAMING_BUFFER_BYTES + 1, false)]
    #[case::next_power(128 * 1024, false)]
    #[case::default_chunk(CHUNK, false)]
    #[case::largest_chunk(8 * 1024 * 1024, false)]
    #[case::small_configured_chunk(4096, true)]
    fn only_small_arrays_are_retained_strongly(#[case] size: usize, #[case] strong: bool) {
        assert_eq!(retained_strongly(size), strong);
    }

    /// Every pull size the sizing policy can ask for is either strongly
    /// retained and at most 64 KiB, or weak: a thread never pins more.
    #[rstest]
    #[case::unknown_length(None)]
    #[case::small(Some(1_000))]
    #[case::at_the_cap(Some(65_536))]
    #[case::above_the_cap(Some(65_537))]
    #[case::huge(Some(1 << 30))]
    fn a_pull_array_pins_at_most_the_retention_cap(#[case] content_length: Option<u64>) {
        let json = content_length.map_or_else(
            || r#"{"headers":{}}"#.to_owned(),
            |len| format!(r#"{{"headers":{{"content-length":"{len}"}}}}"#),
        );
        let size = pull_buffer_len(&wire(&json), CHUNK);
        assert!(!retained_strongly(size) || size <= MAX_RETAINED_STREAMING_BUFFER_BYTES);
        assert_eq!(
            retained_strongly(size),
            content_length.is_some_and(|len| len <= 65_536)
        );
    }

    #[rstest]
    #[case::fits(65_536, 16_384, CHUNK, false)]
    #[case::exact(65_536, 65_536, CHUNK, false)]
    #[case::too_small(16_384, 65_536, CHUNK, true)]
    #[case::chunk_was_lowered(CHUNK, 4096, 4096, true)]
    #[case::at_the_chunk(CHUNK, CHUNK, CHUNK, false)]
    fn a_cached_array_is_replaced_only_when_unusable(
        #[case] cached: usize,
        #[case] wanted: usize,
        #[case] chunk: usize,
        #[case] replace: bool,
    ) {
        assert_eq!(must_replace(cached, wanted, chunk), replace);
    }

    /// Draining an empty graveyard is the no-JNI fast path every dispatch
    /// symbol runs (nothing was buried in this JVM-free test process).
    #[test]
    fn draining_an_empty_graveyard_is_a_no_op() {
        drain_graveyard();
        drain_graveyard();
        assert!(!GRAVEYARD_PENDING.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn shrink_streak_counts_only_small_dispatches_above_the_minimum() {
        // A 256 KiB array used for 100-byte events: counts towards a shrink.
        assert_eq!(next_small_streak(0, 100, CHUNK), 1);
        // Needing more than half resets.
        assert_eq!(next_small_streak(5, CHUNK / 2 + 1, CHUNK), 0);
        // Exactly half still counts.
        assert_eq!(next_small_streak(5, CHUNK / 2, CHUNK), 6);
        // The minimum-size array never shrinks further.
        assert_eq!(next_small_streak(5, 1, MIN_STREAMING_BUFFER_BYTES), 0);
        // Saturates instead of wrapping.
        assert_eq!(next_small_streak(u8::MAX, 1, CHUNK), u8::MAX);
        let mut streak = 0;
        for _ in 0..SHRINK_AFTER_SMALL_DISPATCHES {
            streak = next_small_streak(streak, 100, CHUNK);
        }
        assert_eq!(streak, SHRINK_AFTER_SMALL_DISPATCHES);
    }
}
