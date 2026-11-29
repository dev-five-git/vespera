//! Per-thread reusable Java byte-array buffers for the streaming JNI
//! dispatch paths.
//!
//! Split out of `jni_impl.rs` to keep that file within the project's
//! 1000-line source cap.  Semantics are unchanged: each streaming
//! direction (request pull / response push) keeps one cached
//! `Global<JByteArray>` of the configured chunk size, leased for the
//! duration of a dispatch and marked reusable only after the streaming
//! future returns normally (on a panic the lease's `Drop` discards the
//! cached slot, so the next dispatch installs a fresh pooled buffer instead
//! of aliasing the Java array that may still be in flight — the in-flight
//! closure holds its own global ref to that array).

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use jni::objects::{Global, JByteArray};

use super::streaming_chunk_size;

thread_local! {
    static STREAMING_PULL_BUFFER: ThreadSlot = const { ThreadSlot(RefCell::new(None)) };
    static STREAMING_PUSH_BUFFER: ThreadSlot = const { ThreadSlot(RefCell::new(None)) };
}

/// Per-thread cache slot whose TLS destructor NEVER touches the JVM.
///
/// Dropping the last `Arc<Global<JByteArray>>` runs jni-rs `Global::drop`,
/// which attaches the current thread to issue `DeleteGlobalRef`.  Doing that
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

/// Global refs evicted by exiting threads, awaiting release on an attached
/// thread.  Holds at most one entry per exited thread that ever streamed, and
/// is emptied by every subsequent checkout.
static GRAVEYARD: Mutex<Vec<StreamingChunkBuffer>> = Mutex::new(Vec::new());

/// Set (under the [`GRAVEYARD`] lock) after a burial, cleared by the drain
/// that takes it: the per-checkout [`drain_graveyard`] then costs one shared
/// atomic load instead of a global lock round-trip while nothing is buried —
/// i.e. always, except right after a streaming thread exits.
static GRAVEYARD_PENDING: AtomicBool = AtomicBool::new(false);

fn bury(array: StreamingChunkBuffer) {
    let mut pending = Some(array);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut graveyard = GRAVEYARD.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(array) = pending.take() {
            graveyard.push(array);
            GRAVEYARD_PENDING.store(true, Ordering::Release);
        }
    }));
    // Push failed (poisoned allocator / unwinding): leak rather than run
    // `Global::drop` (an attach) inside a TLS destructor.
    if let Some(array) = pending {
        std::mem::forget(array);
    }
}

/// Release the refs buried by exited threads.  Called from
/// [`checkout_streaming_chunk_buffer`], i.e. on a JVM-attached thread inside a
/// JNI call, so `Global::drop` resolves the env via `GetEnv` without a fresh
/// attach.  The vec is taken under the lock and dropped outside it.
fn drain_graveyard() {
    // A burial racing this check is drained by the next checkout: its flag
    // is set after the push, so it is never lost.
    if !GRAVEYARD_PENDING.load(Ordering::Relaxed)
        || !GRAVEYARD_PENDING.swap(false, Ordering::Acquire)
    {
        return;
    }
    let buried = std::mem::take(&mut *GRAVEYARD.lock().unwrap_or_else(PoisonError::into_inner));
    drop(buried);
}

pub type StreamingChunkBuffer = Arc<Global<JByteArray<'static>>>;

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
    array: StreamingChunkBuffer,
    checked_out: bool,
}

// Released after the streaming future returns normally via
// [`Self::mark_reusable`], which flips `checked_out` back to `false`.
//
// If a panic instead unwinds through a dispatch — while the request producer
// may STILL be parked in `InputStream.read` on a `spawn_blocking` thread — the
// lease is dropped WITHOUT `mark_reusable`, and its [`Drop`] DISCARDS the
// cached slot entirely.  The prior behaviour left the slot `checked_out`
// forever, which permanently disabled pooling on that OS thread: every later
// stream on a panic-touched (pooled servlet) thread then allocated a throwaway
// Java array.  Discarding instead lets pooling recover on the next dispatch.
//
// Discarding is safe against the still-running producer: the in-flight closure
// holds an `Arc` clone of the cached `Global<JByteArray>`, so dropping the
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
    /// buffer is free for reuse by the next dispatch on this thread.
    fn mark_reusable(mut self) {
        self.role.with_cache(|cache| {
            if let Some(cached) = cache.borrow_mut().as_mut() {
                cached.checked_out = false;
            }
        });
        // Mark released so the `Drop` below is a no-op for this clean release.
        self.released = true;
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
        self.role.with_cache(|cache| {
            *cache.borrow_mut() = None;
        });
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
/// of aliasing the one the detached producer may still fill.
pub fn release_pull_lease(lease: Option<StreamingChunkBufferLease>, producer_dropped: bool) {
    if producer_dropped {
        mark_streaming_buffer_reusable(lease);
    } else {
        drop(lease);
    }
}

fn new_streaming_chunk_buffer(
    env: &mut jni::Env<'_>,
    size: usize,
) -> jni::errors::Result<StreamingChunkBuffer> {
    let local = env.new_byte_array(size)?;
    Ok(Arc::new(env.new_global_ref(&local)?))
}

pub fn checkout_streaming_chunk_buffer(
    env: &mut jni::Env<'_>,
    role: StreamingBufferRole,
) -> jni::errors::Result<(StreamingChunkBuffer, Option<StreamingChunkBufferLease>)> {
    drain_graveyard();
    let size = streaming_chunk_size();
    role.with_cache(|cache| {
        let mut slot = cache.borrow_mut();
        // Three outcomes, decided by the cached slot's state:
        match slot.as_mut() {
            // Still checked out — a concurrent dispatch on this thread holds
            // it. Hand back a throwaway, unpooled buffer and leave the cache
            // untouched so we never alias a Java array that may still be in
            // flight. (A dispatch that panicked mid-stream does not leave the
            // slot checked out: its lease's `Drop` clears the slot.)
            Some(cached) if cached.checked_out => {
                return Ok((new_streaming_chunk_buffer(env, size)?, None));
            }
            // Free to reuse — refresh the backing array only if the configured
            // chunk size changed, then lease it back to the caller.
            Some(cached) => {
                if cached.size != size {
                    cached.array = new_streaming_chunk_buffer(env, size)?;
                    cached.size = size;
                }
                let dispatch_array = Arc::clone(&cached.array);
                cached.checked_out = true;
                return Ok((dispatch_array, Some(StreamingChunkBufferLease::new(role))));
            }
            // Empty slot — fall through to install a fresh cached buffer.
            None => {}
        }
        let array = new_streaming_chunk_buffer(env, size)?;
        let dispatch_array = Arc::clone(&array);
        *slot = Some(CachedStreamingChunkBuffer {
            size,
            array,
            checked_out: true,
        });
        Ok((dispatch_array, Some(StreamingChunkBufferLease::new(role))))
    })
}

pub fn mark_streaming_buffer_reusable(lease: Option<StreamingChunkBufferLease>) {
    if let Some(lease) = lease {
        lease.mark_reusable();
    }
}

/// The pull + push per-thread chunk buffers (and their leases) acquired
/// together for one bidirectional streaming dispatch.
pub struct PullPushBuffers {
    pub pull_buf: StreamingChunkBuffer,
    pub pull_buf_lease: Option<StreamingChunkBufferLease>,
    pub push_buf: StreamingChunkBuffer,
    pub push_buf_lease: Option<StreamingChunkBufferLease>,
}

/// Check out the pull + push chunk buffers for a bidirectional stream in
/// one step.  Pull and push run concurrently on different threads, so each
/// direction gets its own per-thread cached buffer.
///
/// If the push checkout fails after the pull buffer was already leased, the
/// pull lease is released before returning the error so a half-acquired pair
/// never leaks a leased buffer (which would force the next dispatch to
/// allocate a fresh array).  Centralising this cleanup keeps the invariant in
/// one place instead of duplicating it across every bidirectional entry point.
pub fn checkout_pull_push_buffers(env: &mut jni::Env<'_>) -> jni::errors::Result<PullPushBuffers> {
    let (pull_buf, pull_buf_lease) =
        checkout_streaming_chunk_buffer(env, StreamingBufferRole::Pull)?;
    let (push_buf, push_buf_lease) =
        match checkout_streaming_chunk_buffer(env, StreamingBufferRole::Push) {
            Ok(checked_out) => checked_out,
            Err(err) => {
                mark_streaming_buffer_reusable(pull_buf_lease);
                return Err(err);
            }
        };
    Ok(PullPushBuffers {
        pull_buf,
        pull_buf_lease,
        push_buf,
        push_buf_lease,
    })
}
