//! Streaming closure factories and Java-side callback helpers.
//!
//! These helpers are shared by every `dispatch*Streaming*` JNI
//! entry symbol: the response-only and bidirectional ones in
//! [`crate::jni_impl`], the header-first ones in
//! [`crate::jni_impl_streaming_header`].  They are split out into
//! a sibling module so:
//!
//! * `jni_impl.rs` stays inside the repo's 1000-line file cap
//!   while keeping its `Java_..._dispatch*` symbols together.
//! * The `JMethodID` cache for the per-chunk `InputStream.read` /
//!   `OutputStream.write` calls and the repeated callback helpers
//!   (`Consumer.accept` / `CompletableFuture.complete`) stays beside
//!   the only call sites that rely on it.
//!
//! # Two kinds of callback (and why)
//!
//! * **Caller-thread callbacks** — the response push sink ([`LocalPush`]),
//!   the header callback ([`deliver_header_local`]) and the post-response
//!   `InputStream.close()` ([`close_input_stream_local`]).  `vespera_inprocess`
//!   takes them as plain `FnMut` / `FnOnce` with no `Send` / `'static` bound
//!   (`dispatch_streaming_with_outcome_async`,
//!   `dispatch_streaming_with_header_async`,
//!   `dispatch_bidirectional_streaming_with_header_closing`,
//!   `PendingDirectResponse::stream`), so they can only ever be called from
//!   the root future that `block_on` polls on the Java caller thread, inside
//!   the native method.  They therefore use that native method's own
//!   `JNIEnv` ([`LocalEnv`]) and its **local** references (the
//!   `OutputStream` / `Consumer` / `InputStream` arguments) directly: no
//!   `NewGlobalRef` per dispatch, no `GetEnv` + TLS access per chunk.
//!   [`LocalEnv`] holds a raw pointer, so it (and every closure capturing it)
//!   is `!Send`: a refactor that moved one of these callbacks to another
//!   thread fails to compile (`local_env_is_not_send` in `raw_jni.rs`).
//! * **Off-thread callbacks** — the request pull (a `spawn_blocking` thread,
//!   `P: Send + 'static`) and the `dispatchAsync` completion (a Tokio worker).
//!   They keep [`GlobalRef`]s and resolve their env per call through
//!   [`crate::daemon_env::with_cached_daemon_raw_env`] (one `GetEnv`).
//!
//! Both kinds call the JVM through [`crate::raw_jni`]: one raw call per JNI
//! function, plus exactly one `ExceptionCheck` after a Java upcall.
//!
//! The module is private (`mod streaming_closures` in `lib.rs`), so the
//! `pub` items here are visible only inside the crate.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jni::ids::JMethodID;
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::sys::{jbyteArray, jint, jmethodID, jobject};
use jni::{jni_sig, jni_str};

use crate::daemon_env::{GlobalRef, with_cached_daemon_raw_env};
use crate::jni_impl::streaming_buffer::StreamingChunkBuffer;
use crate::raw_jni::{self, LocalEnv, Thrown, obj_arg};

// The caller-thread response sink, split out to keep this file under the
// 1000-line cap.
#[path = "streaming_push.rs"]
mod push;
#[cfg(test)]
pub use push::write_segments;
pub use push::{LocalPush, PushReport, write_output_local};

/// A method ID stays valid until its class is unloaded, and the bootstrap
/// loader's (`java.*`) never are: no reference to the class is kept.
struct CachedMethod(JMethodID);

impl CachedMethod {
    /// `None` leaves the exception of the failed lookup pending.
    // By value: `NativeImageMetadataTest` reads `jni_sig!(..)` as the argument.
    #[allow(clippy::needless_pass_by_value)]
    fn resolve(
        env: LocalEnv<'_>,
        class: &JNIStr,
        name: &JNIStr,
        sig: MethodSignature<'_, '_>,
    ) -> Option<Self> {
        let class = env.find_class(class)?;
        // SAFETY: the current thread's env; `class` is a local ref only used
        // here (its deletion allows an exception pending).
        unsafe {
            let method = env.get_method_id(class, name, &sig);
            raw_jni::delete_local_ref(env.raw(), class);
            method.map(Self)
        }
    }

    const fn raw(&self) -> jmethodID {
        self.0.into_raw()
    }
}

/// The six cached `java.*` callback method IDs (see [`METHOD_CACHE`]).
pub struct MethodCache {
    input_stream_read: CachedMethod,
    input_stream_close: CachedMethod,
    output_stream_write: CachedMethod,
    output_stream_flush: CachedMethod,
    consumer_accept: CachedMethod,
    future_complete: CachedMethod,
}

impl MethodCache {
    /// `None` leaves the exception of the failed lookup pending.
    fn resolve(env: LocalEnv<'_>) -> Option<Self> {
        Some(Self {
            input_stream_read: CachedMethod::resolve(
                env,
                jni_str!("java/io/InputStream"),
                jni_str!("read"),
                jni_sig!("([B)I"),
            )?,
            input_stream_close: CachedMethod::resolve(
                env,
                jni_str!("java/io/InputStream"),
                jni_str!("close"),
                jni_sig!("()V"),
            )?,
            output_stream_write: CachedMethod::resolve(
                env,
                jni_str!("java/io/OutputStream"),
                jni_str!("write"),
                jni_sig!("([BII)V"),
            )?,
            output_stream_flush: CachedMethod::resolve(
                env,
                jni_str!("java/io/OutputStream"),
                jni_str!("flush"),
                jni_sig!("()V"),
            )?,
            consumer_accept: CachedMethod::resolve(
                env,
                jni_str!("java/util/function/Consumer"),
                jni_str!("accept"),
                jni_sig!("(Ljava/lang/Object;)V"),
            )?,
            future_complete: CachedMethod::resolve(
                env,
                jni_str!("java/util/concurrent/CompletableFuture"),
                jni_str!("complete"),
                jni_sig!("(Ljava/lang/Object;)Z"),
            )?,
        })
    }
}

/// Process-global cache of the six `java.*` callback method IDs
/// (`InputStream.read` / `close`, `OutputStream.write` / `flush`,
/// `Consumer.accept`, `CompletableFuture.complete`).
///
/// **Single-JVM-per-process invariant (deliberate).** The cached `JMethodID`s
/// are JVM-local, and this `OnceLock` is
/// keyed only by the process — NOT by `JavaVM`. This is sound because:
///
/// * HotSpot supports exactly one JVM per OS process — `JNI_CreateJavaVM`
///   fails on a second call — so a second `JavaVM` whose IDs could differ
///   cannot exist alongside the cached one.
/// * Every cached class (`InputStream`, `OutputStream`, `Consumer`,
///   `CompletableFuture`) is a bootstrap `java.*` class that never unloads,
///   so the cached IDs stay valid for the process lifetime.
static METHOD_CACHE: OnceLock<MethodCache> = OnceLock::new();

const ZERO_READ_YIELD_THRESHOLD: u32 = 16;
const ZERO_READ_BACKOFF_STEP: Duration = Duration::from_micros(50);
const ZERO_READ_BACKOFF_CAP: Duration = Duration::from_millis(1);
/// Total silence after which a run of empty (`0`) `InputStream.read` results
/// aborts the request body.  The abort is not a count: a read that is still
/// blocked has no bound here (the stream may stay open with no data for any
/// length of time, the keep-open contract), and only an unbroken run of
/// `0`-returning reads lasting this long is treated as a stalled stream
/// (matches the inprocess producer's budget).
const ZERO_READ_SILENCE_BUDGET: Duration = Duration::from_secs(10);

/// Whether a run of empty reads that began at `started` has been silent for
/// at least [`ZERO_READ_SILENCE_BUDGET`] by `now`.
fn zero_read_silence_exhausted(started: std::time::Instant, now: std::time::Instant) -> bool {
    now.saturating_duration_since(started) >= ZERO_READ_SILENCE_BUDGET
}

fn zero_read_backoff(consecutive_empty_reads: u32) -> Option<Duration> {
    let over_threshold = consecutive_empty_reads.checked_sub(ZERO_READ_YIELD_THRESHOLD)?;
    // The `+ 1` cannot overflow: `over_threshold` is at most
    // `u32::MAX - ZERO_READ_YIELD_THRESHOLD` because the caller's counter
    // saturates at `u32::MAX` instead of wrapping. `saturating_add` is a
    // defensive guard that keeps this arithmetic panic-free if that bound
    // ever changes.
    let step_count = over_threshold.saturating_add(1);
    Some((ZERO_READ_BACKOFF_STEP * step_count).min(ZERO_READ_BACKOFF_CAP))
}

/// The method cache, resolving it on first use.  Every streaming setup
/// (`jni_impl_support::setup_stream` / `setup_full_stream`) runs this on the
/// caller thread and hands the result to its callbacks.  The async symbols
/// (`AsyncDispatch.dispatch0` / `dispatchPollFirst0`) do NOT: their completion
/// ([`complete_future`]) resolves it when no streaming dispatch did before.
///
/// `None` (cleared) when a lookup failed, typically with no memory left: the
/// caller's callbacks look their method up by name (`LocalEnv::call_method`,
/// which allocates nothing in the Java heap), and the next dispatch resolves
/// the cache again.
pub fn method_cache(env: LocalEnv<'_>) -> Option<&'static MethodCache> {
    METHOD_CACHE.get().or_else(|| {
        let resolved = MethodCache::resolve(env);
        if resolved.is_none() {
            env.clear_exception();
        }
        resolved.map(|cache| METHOD_CACHE.get_or_init(|| cache))
    })
}

/// Build the request-body pull closure shared by the two
/// full-streaming JNI entry points.
///
/// Runs on a Tokio `spawn_blocking` thread (or, for the first pulls of
/// a small body, inline on the caller thread), so it keeps global
/// references and resolves the env per chunk with one `GetEnv`.  Per data
/// chunk: `GetEnv` + `CallIntMethodA` + one `ExceptionCheck` +
/// `GetByteArrayRegion` (4 raw JNI calls).  The EOF read releases both
/// references through the env it has.
///
/// The Java-side chunk buffer (`buf`, `buf_len` bytes, sized by the caller
/// from the request's `Content-Length`, see
/// `streaming_buffer::pull_buffer_len`) is allocated **once** and reused for
/// every chunk.  Bytes are copied out with
/// [`crate::jni_buf::read_byte_array_in_bounds`] straight into a `Vec`'s
/// uninitialised spare capacity (no zero fill), and **only the `n` bytes
/// actually read** are copied.
pub fn make_pull_closure(
    stream: GlobalRef,
    buf: StreamingChunkBuffer,
    buf_len: usize,
    methods: Option<&'static MethodCache>,
) -> impl FnMut() -> vespera_inprocess::RequestChunk + Send + 'static {
    use vespera_inprocess::RequestChunk;
    let mut consecutive_empty_reads = 0_u32;
    // When the current run of empty reads began (`None` = no run).
    let mut empty_run_started: Option<std::time::Instant> = None;
    let mut source = Some((stream, buf));
    move || -> RequestChunk {
        let Some((stream, buf)) = &source else {
            return RequestChunk::End;
        };
        let vm = stream.vm().clone();
        let (stream_raw, buf_raw): (jobject, jbyteArray) = (stream.as_raw(), buf.as_raw());
        let result = with_cached_daemon_raw_env(&vm, |env: LocalEnv<'_>| {
            // A thrown `read()` (cleared by the helper) aborts the request
            // body: a truncated upload must be rejected, never read as EOF or
            // a chunk.  No `ExceptionDescribe`: a client-aborted upload is
            // routine; the Java side logs it at DEBUG.
            // SAFETY: `env` is this thread's env (from the daemon wrapper),
            // clean on entry (`CLEAN`: every callback on this thread leaves
            // it so); `stream_raw` / `buf_raw` are live global refs (the
            // closure owns both) of an `InputStream` and a `byte[]`.
            let Ok(n) = (unsafe { input_stream_read(env, methods, stream_raw, buf_raw) }) else {
                return RequestChunk::Error;
            };
            // InputStream.read(byte[]) contract: -1 = EOF, 0 = empty read
            // that MUST be retried.  Only -1 is EOF: any other negative value
            // is a contract violation, and treating it as EOF would accept a
            // truncated upload as complete.
            if n == -1 {
                if let Some((stream, buf)) = source.take() {
                    stream.delete(env);
                    if let Some(buf) = Arc::into_inner(buf) {
                        buf.delete(env);
                    }
                }
                return RequestChunk::End;
            }
            if n < 0 {
                return RequestChunk::Error;
            }
            if n == 0 {
                consecutive_empty_reads = consecutive_empty_reads.saturating_add(1);
                let now = std::time::Instant::now();
                let started = *empty_run_started.get_or_insert(now);
                // Only a long unbroken silence aborts; short runs back off
                // (bounded) and keep the stream open.
                if zero_read_silence_exhausted(started, now) {
                    return RequestChunk::Error;
                }
                if let Some(delay) = zero_read_backoff(consecutive_empty_reads) {
                    std::thread::sleep(delay);
                }
                return RequestChunk::Data(Vec::new());
            }
            consecutive_empty_reads = 0;
            empty_run_started = None;
            // `n > 0` here, so a positive `jint` always fits `usize`; no
            // panic site on this FFI hot path.
            let Ok(n) = usize::try_from(n) else {
                return RequestChunk::Error;
            };
            // `InputStream.read(byte[])` MUST return at most the buffer
            // length; a larger value is a contract violation (a buggy or
            // hostile stream): ABORT instead of clamping to a "valid" read.
            // It is also what makes the region read below in bounds.
            if n > buf_len {
                return RequestChunk::Error;
            }
            // SAFETY: as above; `n <= buf_len == length(buf)`, so the region
            // is in bounds and the read cannot throw.
            unsafe { crate::jni_buf::read_byte_array_in_bounds(env.raw(), buf_raw, n) }
                .map_or(RequestChunk::Error, RequestChunk::Data)
        });
        // A failed attach (VM shutting down) aborts the request body instead
        // of being mistaken for a clean EOF.
        result.unwrap_or(RequestChunk::Error)
    }
}

/// `InputStream.read(byte[])` (cached: `CallIntMethodA` + one
/// `ExceptionCheck`).  `Err` = it threw (cleared).
///
/// # Safety
///
/// `raw_jni` common contract; `stream` is a non-null `InputStream`, `buf` a
/// non-null `byte[]`.
unsafe fn input_stream_read(
    env: LocalEnv<'_>,
    methods: Option<&'static MethodCache>,
    stream: jobject,
    buf: jbyteArray,
) -> Result<jint, Thrown> {
    // SAFETY: `read` is `InputStream.read`, `([B)I`; one object argument.
    let call = |read| unsafe { raw_jni::call_int_method(env.raw(), stream, read, &[obj_arg(buf)]) };
    if let Some(cache) = methods {
        return call(cache.input_stream_read.raw());
    }
    // SAFETY: forwarded.
    unsafe { env.call_method(stream, jni_str!("read"), jni_sig!("([B)I"), call) }
        .unwrap_or(Err(Thrown))
}

/// Deliver the response header through the caller's **local** `Consumer`
/// ref on the native method's env: `NewByteArray` + `SetByteArrayRegion` +
/// `CallVoidMethodA` + one `ExceptionCheck` (4 raw JNI calls).  The header
/// array (a few hundred bytes, one per dispatch) stays a local ref of the
/// native frame, freed when the native method returns.  `true` when `accept`
/// returned normally; a failed allocation or a throwing consumer (both
/// cleared) is `false` — a throwing header consumer is a FAILURE, so the body
/// is never streamed over a header Java did not accept.
pub fn deliver_header_local(
    env: LocalEnv<'_>,
    consumer: jobject,
    methods: Option<&'static MethodCache>,
    header: &[u8],
) -> bool {
    // SAFETY: caller thread inside the native method (`LocalEnv`), clean on
    // entry; `consumer` is the caller's non-null local `Consumer` ref.
    local_byte_array(env, header)
        .is_some_and(|array| unsafe { consumer_accept(env, methods, consumer, array) }.is_ok())
}

/// `bytes` as a Java `byte[]`, a local ref of the current frame; `None` when
/// it could not be allocated (cleared).
pub fn local_byte_array(env: LocalEnv<'_>, bytes: &[u8]) -> Option<jbyteArray> {
    local_byte_array_of(env, [bytes, &[]])
}

/// [`local_byte_array`] of two pieces, one behind the other.
fn local_byte_array_of(env: LocalEnv<'_>, pieces: [&[u8]; 2]) -> Option<jbyteArray> {
    // SAFETY: the current thread's env, clean on entry.
    let array = unsafe { raw_jni::byte_array_from_pieces(env.raw(), pieces) }.ok();
    if array.is_none() {
        env.clear_exception();
    }
    array
}

/// `Consumer.accept(arg)` (cached: `CallVoidMethodA` + one `ExceptionCheck`).
///
/// # Safety
///
/// `raw_jni` common contract; `consumer` is a non-null `Consumer`, `arg` a
/// live reference.
unsafe fn consumer_accept(
    env: LocalEnv<'_>,
    methods: Option<&'static MethodCache>,
    consumer: jobject,
    arg: jobject,
) -> Result<(), Thrown> {
    // SAFETY: `accept` is `Consumer.accept`, `(Ljava/lang/Object;)V`; one
    // object argument.
    let call =
        |accept| unsafe { raw_jni::call_void_method(env.raw(), consumer, accept, &[obj_arg(arg)]) };
    if let Some(cache) = methods {
        return call(cache.consumer_accept.raw());
    }
    // SAFETY: forwarded.
    unsafe {
        env.call_method(
            consumer,
            jni_str!("accept"),
            jni_sig!("(Ljava/lang/Object;)V"),
            call,
        )
    }
    .unwrap_or(Err(Thrown))
}

/// A response-body callback, type-erased at the `vespera_inprocess`
/// boundary.
///
/// The streaming entry points of `vespera_inprocess` are generic over their
/// callbacks, so every distinct closure type instantiated its own copy of
/// the (large) streaming state machines — once per JNI symbol.  Passing
/// `&mut dyn FnMut` instead (the generic API accepts it: `&mut F` is
/// `FnMut` for any `F: FnMut`) makes all symbols share one instantiation of
/// each; the cost is one indirect call per chunk, next to a JNI upcall.
pub type DynChunk<'a> = &'a mut dyn FnMut(&[u8]) -> std::ops::ControlFlow<()>;

/// The header callback, type-erased like [`DynChunk`].
pub type DynHeader<'a> = &'a mut dyn FnMut(&[u8]);

/// The `request_close` callback of the bidirectional symbols: one named
/// factory, so both symbols pass the SAME closure type (one instantiation of
/// the bidirectional state machine, see [`DynChunk`]) without boxing it.
pub fn close_on_finish<'a>(
    env: LocalEnv<'a>,
    stream: jobject,
    methods: Option<&'static MethodCache>,
) -> impl FnOnce() + 'a {
    move || close_input_stream_local(env, stream, methods)
}

/// Best-effort `InputStream.close()` through the caller's **local** ref —
/// invoked after a bidirectional dispatch finishes to unblock a request
/// producer parked in a blocking `read`, so the dispatch cannot hang on a
/// stuck upload.  `CallVoidMethodA` + one `ExceptionCheck` (2 raw JNI calls);
/// an `IOException` from closing an already-broken stream is cleared.
pub fn close_input_stream_local(
    env: LocalEnv<'_>,
    stream: jobject,
    methods: Option<&'static MethodCache>,
) {
    // SAFETY: caller thread inside the native method (`LocalEnv`; the
    // `request_close` callback is a non-`Send` `FnOnce` called by the root
    // future), clean on entry; `stream` is the caller's non-null local
    // `InputStream` ref.
    let _ = unsafe { input_stream_close(env, methods, stream) };
}

/// `InputStream.close()` (cached: `CallVoidMethodA` + one `ExceptionCheck`).
///
/// # Safety
///
/// `raw_jni` common contract; `stream` is a non-null `InputStream`.
unsafe fn input_stream_close(
    env: LocalEnv<'_>,
    methods: Option<&'static MethodCache>,
    stream: jobject,
) -> Result<(), Thrown> {
    // SAFETY: `close` is `InputStream.close`, `()V`.
    let call = |close| unsafe { raw_jni::call_void_method(env.raw(), stream, close, &[]) };
    if let Some(cache) = methods {
        return call(cache.input_stream_close.raw());
    }
    // SAFETY: forwarded.
    unsafe { env.call_method(stream, jni_str!("close"), jni_sig!("()V"), call) }
        .unwrap_or(Err(Thrown))
}

/// Whether a [`complete_future`] attempt actually reached
/// `CompletableFuture.complete(byte[])` on the Java side.
///
/// `dispatchAsync`'s always-complete fallback needs this distinction:
/// its retry with a tiny error payload only makes sense when the first
/// attempt never reached Java (allocating the response `byte[]` failed,
/// e.g. OOM on a large response, or the by-name lookup of the method did).
/// Once `complete()` HAS been invoked,
/// retrying re-enters the very same Java method — it cannot resolve a
/// future whose own `complete()` throws, and it breaks the
/// "`complete()` is invoked at most once per dispatch" contract that
/// `AsyncDispatchExceptionHygieneTest` locks from the Java side.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompleteAttempt {
    /// `complete()` was invoked on the Java future: it resolved the
    /// future, found it already resolved, or threw. The caller must NOT
    /// invoke it again.
    Invoked,
    /// The response `byte[]` could not be allocated (or the method not be
    /// looked up), so `complete()` was never reached and the future is still
    /// unresolved — a retry with a smaller payload is worthwhile.
    NotReached,
}

/// Call `CompletableFuture.complete(byte[])` with the wire response the two
/// pieces are, from a worker thread (the `dispatchAsync` completion) or on the
/// JNI entry thread (a dispatch that was never spawned), and leave the thread
/// clean.
///
/// `NewByteArray` + `SetByteArrayRegion` + `CallBooleanMethodA` + one
/// `ExceptionCheck` + `DeleteLocalRef` (5 raw JNI calls, one more
/// `SetByteArrayRegion` for a second piece; plus the
/// daemon wrapper's `GetEnv`).  The explicit `DeleteLocalRef` of the single
/// `byte[]` replaces the previous per-completion `PushLocalFrame` /
/// `PopLocalFrame`: on a daemon-attached worker there is no native frame to
/// free locals, so the one local this creates must be deleted, and it is the
/// only one.
///
/// A throwing `complete()` is reported as [`CompleteAttempt::Invoked`]
/// (cleared): the throw surfaces only AFTER the Java method has run.
///
/// # Safety
///
/// `raw_jni` common contract (`env` is this thread's env, clean); `future`
/// is a live non-null `CompletableFuture` reference.
pub unsafe fn complete_future(
    env: LocalEnv<'_>,
    future: jobject,
    pieces: [&[u8]; 2],
) -> CompleteAttempt {
    let Some(array) = local_byte_array_of(env, pieces) else {
        return CompleteAttempt::NotReached;
    };
    // A throw is cleared by the helper and still means "invoked".
    // SAFETY: `complete` is `CompletableFuture.complete`,
    // `(Ljava/lang/Object;)Z`; one object argument.
    let call = |complete| unsafe {
        raw_jni::call_boolean_method(env.raw(), future, complete, &[obj_arg(array)])
    };
    let invoked = method_cache(env).map_or_else(
        // SAFETY: forwarded.
        || unsafe {
            env.call_method(
                future,
                jni_str!("complete"),
                jni_sig!("(Ljava/lang/Object;)Z"),
                call,
            )
        },
        |cache| Some(call(cache.future_complete.raw())),
    );
    // SAFETY: the local ref created above, not used again.
    unsafe { raw_jni::delete_local_ref(env.raw(), array) };
    match invoked {
        Some(_) => CompleteAttempt::Invoked,
        None => CompleteAttempt::NotReached,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::time::Instant;

    use super::{ZERO_READ_SILENCE_BUDGET, zero_read_backoff, zero_read_silence_exhausted};

    #[test]
    fn zero_read_backoff_starts_after_repeated_empty_reads() {
        // Given: a JNI InputStream that repeatedly reports empty reads.
        // When: the count reaches the JNI-side threshold.
        // Then: the pull closure stays on the fast path below the threshold,
        // then sleeps with a tiny capped backoff instead of busy-yielding forever.
        assert_eq!(zero_read_backoff(15), None);
        assert_eq!(zero_read_backoff(16), Some(Duration::from_micros(50)));
        assert_eq!(zero_read_backoff(35), Some(Duration::from_millis(1)));
    }

    #[test]
    fn empty_reads_abort_only_after_the_total_silence_budget() {
        // Given: an empty-read run that began at a fixed instant.
        let started = Instant::now();
        // Then: many empty reads within the budget keep the stream open,
        // however many there were (no count cap).
        assert!(!zero_read_silence_exhausted(
            started,
            started + ZERO_READ_SILENCE_BUDGET.saturating_sub(Duration::from_millis(1))
        ));
        // And: the budget of unbroken silence aborts it.
        assert!(zero_read_silence_exhausted(
            started,
            started + ZERO_READ_SILENCE_BUDGET
        ));
        // A clock that did not advance (or went backwards) never aborts.
        assert!(!zero_read_silence_exhausted(started, started));
        assert!(!zero_read_silence_exhausted(
            started + Duration::from_secs(1),
            started
        ));
    }
}
