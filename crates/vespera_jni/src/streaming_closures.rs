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
//!   thread fails to compile (`local_env_is_not_send` below).
//! * **Off-thread callbacks** — the request pull (a `spawn_blocking` thread,
//!   `P: Send + 'static`) and the `dispatchAsync` completion (a Tokio worker).
//!   They keep `Global` references and resolve their env per call through
//!   [`crate::daemon_env::with_cached_daemon_raw_env`] (one `GetEnv`).
//!
//! Both kinds call the JVM through [`crate::raw_jni`]: one raw call per JNI
//! function, plus exactly one `ExceptionCheck` after a Java upcall.
//!
//! The module is private (`mod streaming_closures` in `lib.rs`), so the
//! `pub` items here are visible only inside the crate.

use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jni::ids::JMethodID;
use jni::objects::{JByteArray, JClass, JObject};
use jni::refs::Global;
use jni::signature::MethodSignature;
use jni::strings::JNIStr;
use jni::sys::{JNIEnv, jbyteArray, jint, jobject};
use jni::{JValue, jni_sig, jni_str};

use crate::daemon_env::with_cached_daemon_raw_env;
use crate::jni_impl::clear_pending_exception;
use crate::raw_jni::{self, Thrown, obj_arg};

// The caller-thread response sink, split out to keep this file under the
// 1000-line cap.
#[path = "streaming_push.rs"]
mod push;
#[cfg(test)]
pub use push::write_segments;
pub use push::{LocalPush, PushReport};

struct CachedMethod {
    _class: Global<JClass<'static>>,
    method_id: JMethodID,
}

impl CachedMethod {
    fn resolve<'sig, 'sig_args, C, N, S>(
        env: &mut jni::Env<'_>,
        class_name: C,
        method_name: N,
        method_sig: S,
    ) -> jni::errors::Result<Self>
    where
        C: AsRef<JNIStr>,
        N: AsRef<JNIStr>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>,
    {
        let class = env.find_class(class_name)?;
        let method_id = env.get_method_id(&class, method_name, method_sig)?;
        let class = env.new_global_ref(&class)?;
        Ok(Self {
            _class: class,
            method_id,
        })
    }

    fn raw(&self) -> jni::sys::jmethodID {
        // `_class` pins the Java class for as long as this method ID is cached:
        // JNI method IDs can be invalidated if their class unloads.
        self.method_id.into_raw()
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
    fn resolve(env: &mut jni::Env<'_>) -> jni::errors::Result<Self> {
        env.with_local_frame::<_, _, jni::errors::Error>(16, |env| {
            Ok(Self {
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
        })
    }
}

/// Process-global cache of the six `java.*` callback method IDs
/// (`InputStream.read` / `close`, `OutputStream.write` / `flush`,
/// `Consumer.accept`, `CompletableFuture.complete`).
///
/// **Single-JVM-per-process invariant (deliberate).** The cached `JMethodID`s
/// and their pinning `Global<JClass>` are JVM-local, and this `OnceLock` is
/// keyed only by the process — NOT by `JavaVM`. This is sound because:
///
/// * HotSpot supports exactly one JVM per OS process — `JNI_CreateJavaVM`
///   fails on a second call — so a second `JavaVM` whose IDs could differ
///   cannot exist alongside the cached one.
/// * Every cached class (`InputStream`, `OutputStream`, `Consumer`,
///   `CompletableFuture`) is a bootstrap `java.*` class that never unloads,
///   so the cached IDs stay valid for the process lifetime.
///
/// When the one-time resolution fails (OOM while resolving), every call
/// takes the checked by-name fallback (`env.call_method`) instead.
enum MethodCacheState {
    Ready(MethodCache),
    Failed,
}

static METHOD_CACHE: OnceLock<MethodCacheState> = OnceLock::new();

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

/// The method cache, resolving it on first use through `env`.  Every
/// streaming setup (`jni_impl_support::setup_stream` / `setup_full_stream`)
/// runs this on the caller thread and hands the result to its callbacks.
/// The async symbols (`AsyncDispatch.dispatch0` / `dispatchPollFirst0`) do
/// NOT: their completion resolves it from the worker thread on first use
/// ([`method_cache_raw`]) when no streaming dispatch resolved it before.
/// `None` = resolution failed for good.
pub fn method_cache(env: &mut jni::Env<'_>) -> Option<&'static MethodCache> {
    let state = METHOD_CACHE.get_or_init(|| {
        MethodCache::resolve(env).map_or_else(
            |_| {
                // Cache init is best-effort.  If class lookup, method lookup,
                // or global-ref promotion fails, clear only that init-time
                // exception; callers take the by-name fallback.
                clear_pending_exception(env);
                MethodCacheState::Failed
            },
            MethodCacheState::Ready,
        )
    });
    match state {
        MethodCacheState::Ready(cache) => Some(cache),
        MethodCacheState::Failed => None,
    }
}

/// [`method_cache`] from a raw env: one `OnceLock` load once resolved; the
/// first resolution (only when no caller-thread setup resolved it first)
/// goes through a temporary [`with_env_view`].
///
/// # Safety
///
/// `env` is the current thread's attached env with no exception pending.
unsafe fn method_cache_raw(env: *mut JNIEnv) -> Option<&'static MethodCache> {
    match METHOD_CACHE.get() {
        Some(MethodCacheState::Ready(cache)) => Some(cache),
        Some(MethodCacheState::Failed) => None,
        // SAFETY: forwarded.
        None => unsafe { with_env_view(env, method_cache) },
    }
}

/// Cold paths only: run `f` with a `jni::Env` view of the raw `env`.
///
/// # Safety
///
/// `env` is the current thread's attached env.  The guard is built with
/// `AttachGuard::from_unowned` (it never detaches), lives on this stack frame
/// only and is dropped before returning — the same borrowed-env shape the
/// previous per-chunk `daemon_env` wrapper used on every call.
unsafe fn with_env_view<T>(env: *mut JNIEnv, f: impl FnOnce(&mut jni::Env<'_>) -> T) -> T {
    // SAFETY: see the function contract.
    let mut guard = unsafe { jni::AttachGuard::from_unowned(env) };
    f(guard.borrow_env_mut())
}

/// The `JNIEnv` of the native method currently running on this thread, for
/// the caller-thread callbacks (see the module docs).
///
/// # Safety argument
///
/// * **Thread:** the raw pointer makes `LocalEnv` (and every closure that
///   captures it) `!Send` and `!Sync` (`local_env_is_not_send`), so it is
///   only ever used on the thread whose native method created it; the
///   `vespera_inprocess` callbacks it is captured by carry no `Send` bound
///   and run on the `block_on` caller thread.
/// * **Lifetime:** `'a` is the native method's local-frame lifetime (taken
///   from `jni::Env<'a>`), so a callback holding it — and the local refs of
///   the same frame it uses — cannot outlive the native call.
/// * **Exceptions:** every helper that drives it leaves the thread with no
///   pending exception (the `raw_jni` `CLEAN` invariant), which is what the
///   next callback (or the native method's own tail) relies on.
#[derive(Clone, Copy)]
pub struct LocalEnv<'a> {
    ptr: *mut JNIEnv,
    _frame: PhantomData<&'a ()>,
}

impl<'a> LocalEnv<'a> {
    /// The env of the native method that owns `env`.
    pub fn of(env: &jni::Env<'a>) -> Self {
        Self {
            ptr: env.get_raw(),
            _frame: PhantomData,
        }
    }
}

/// Build the request-body pull closure shared by the two
/// full-streaming JNI entry points.
///
/// Runs on a Tokio `spawn_blocking` thread (or, for the first two pulls of
/// a small body, inline on the caller thread), so it keeps `Global`
/// references and resolves the env per chunk with one `GetEnv`.  Per data
/// chunk: `GetEnv` + `CallIntMethodA` + one `ExceptionCheck` +
/// `GetByteArrayRegion` (4 raw JNI calls; the EOF read 3).
///
/// The Java-side chunk buffer (`buf`, `buf_len` bytes, sized by the caller
/// from the request's `Content-Length`, see
/// `streaming_buffer::pull_buffer_len`) is allocated **once** and reused for
/// every chunk.  Bytes are copied out with
/// [`crate::jni_buf::read_byte_array_in_bounds`] straight into a `Vec`'s
/// uninitialised spare capacity (no zero fill), and **only the `n` bytes
/// actually read** are copied.
pub fn make_pull_closure(
    jvm: jni::JavaVM,
    stream: Arc<Global<JObject<'static>>>,
    buf: Arc<Global<JByteArray<'static>>>,
    buf_len: usize,
    methods: Option<&'static MethodCache>,
) -> impl FnMut() -> vespera_inprocess::RequestChunk + Send + 'static {
    use vespera_inprocess::RequestChunk;
    let mut consecutive_empty_reads = 0_u32;
    // When the current run of empty reads began (`None` = no run).
    let mut empty_run_started: Option<std::time::Instant> = None;
    move || -> RequestChunk {
        let stream_raw = stream.as_ref().as_raw();
        let buf_raw: jbyteArray = buf.as_ref().as_raw();
        let result = with_cached_daemon_raw_env(&jvm, |env| {
            // A thrown `read()` (cleared by the helper) aborts the request
            // body: a truncated upload must be rejected, never read as EOF or
            // a chunk.  No `ExceptionDescribe`: a client-aborted upload is
            // routine; the Java side logs it at DEBUG.
            // SAFETY: `env` is this thread's env (from the daemon wrapper),
            // clean on entry (`CLEAN`: every callback on this thread leaves
            // it so); `stream_raw` / `buf_raw` are live global refs (the
            // closure owns both `Global`s) of an `InputStream` and a `byte[]`.
            let Ok(n) = (unsafe { input_stream_read(env, methods, stream_raw, buf_raw) }) else {
                return RequestChunk::Error;
            };
            // InputStream.read(byte[]) contract: -1 = EOF, 0 = empty read
            // that MUST be retried.  Only -1 is EOF: any other negative value
            // is a contract violation, and treating it as EOF would accept a
            // truncated upload as complete.
            if n == -1 {
                consecutive_empty_reads = 0;
                empty_run_started = None;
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
            unsafe { crate::jni_buf::read_byte_array_in_bounds(env, buf_raw, n) }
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
    env: *mut JNIEnv,
    methods: Option<&'static MethodCache>,
    stream: jobject,
    buf: jbyteArray,
) -> Result<jint, Thrown> {
    if let Some(cache) = methods {
        // SAFETY: the method ID was resolved on `java.io.InputStream` with
        // signature `([B)I` and its class is pinned; one `jobject` argument.
        return unsafe {
            raw_jni::call_int_method(env, stream, cache.input_stream_read.raw(), &[obj_arg(buf)])
        };
    }
    // SAFETY: forwarded (cold by-name fallback).
    unsafe {
        with_env_view(env, |env| {
            let stream = JObject::from_raw(env, stream);
            let buf = JObject::from_raw(env, buf);
            let read = env.call_method(
                &stream,
                jni_str!("read"),
                jni_sig!("([B)I"),
                &[JValue::Object(&buf)],
            );
            fallback_result(env, read.and_then(jni::JValueOwned::i))
        })
    }
}

/// Map a checked `env.call_method` result to the raw helpers' shape,
/// clearing whatever it left pending (`CLEAN`).
fn fallback_result<T>(env: &mut jni::Env<'_>, result: jni::errors::Result<T>) -> Result<T, Thrown> {
    let thrown = env.exception_check();
    if thrown {
        env.exception_clear();
    }
    match result {
        Ok(value) if !thrown => Ok(value),
        _ => Err(Thrown),
    }
}

/// Deliver the response header through the caller's **local** `Consumer`
/// ref on the native method's env: `NewByteArray` + `SetByteArrayRegion` +
/// `CallVoidMethodA` + one `ExceptionCheck` + `DeleteLocalRef` (5 raw JNI
/// calls).  `true` when `accept` returned normally; a failed allocation or a
/// throwing consumer (both cleared) is `false` — a throwing header consumer
/// is a FAILURE, so the body is never streamed over a header Java did not
/// accept.
pub fn deliver_header_local(
    env: LocalEnv<'_>,
    consumer: jobject,
    methods: Option<&'static MethodCache>,
    header: &[u8],
) -> bool {
    let env = env.ptr;
    // SAFETY: caller thread inside the native method (`LocalEnv`), clean on
    // entry; `consumer` is the caller's non-null local `Consumer` ref.
    unsafe {
        let Ok(array) = raw_jni::byte_array_from_slice(env, header) else {
            let _ = raw_jni::take_exception(env);
            return false;
        };
        let accepted = consumer_accept(env, methods, consumer, array);
        // The header array is the only local ref created; free it now rather
        // than at native return.
        raw_jni::delete_local_ref(env, array);
        accepted.is_ok()
    }
}

/// `Consumer.accept(arg)` (cached: `CallVoidMethodA` + one `ExceptionCheck`).
///
/// # Safety
///
/// `raw_jni` common contract; `consumer` is a non-null `Consumer`, `arg` a
/// live reference.
unsafe fn consumer_accept(
    env: *mut JNIEnv,
    methods: Option<&'static MethodCache>,
    consumer: jobject,
    arg: jobject,
) -> Result<(), Thrown> {
    if let Some(cache) = methods {
        // SAFETY: resolved on `java.util.function.Consumer` as
        // `(Ljava/lang/Object;)V` (class pinned); one object argument.
        return unsafe {
            raw_jni::call_void_method(env, consumer, cache.consumer_accept.raw(), &[obj_arg(arg)])
        };
    }
    // SAFETY: forwarded (cold by-name fallback).
    unsafe {
        with_env_view(env, |env| {
            let consumer = JObject::from_raw(env, consumer);
            let arg = JObject::from_raw(env, arg);
            let accepted = env.call_method(
                &consumer,
                jni_str!("accept"),
                jni_sig!("(Ljava/lang/Object;)V"),
                &[JValue::Object(&arg)],
            );
            fallback_result(env, accepted.map(|_| ()))
        })
    }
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
    let _ = unsafe { input_stream_close(env.ptr, methods, stream) };
}

/// `InputStream.close()` (cached: `CallVoidMethodA` + one `ExceptionCheck`).
///
/// # Safety
///
/// `raw_jni` common contract; `stream` is a non-null `InputStream`.
unsafe fn input_stream_close(
    env: *mut JNIEnv,
    methods: Option<&'static MethodCache>,
    stream: jobject,
) -> Result<(), Thrown> {
    if let Some(cache) = methods {
        // SAFETY: resolved on `java.io.InputStream` as `()V` (class pinned).
        return unsafe {
            raw_jni::call_void_method(env, stream, cache.input_stream_close.raw(), &[])
        };
    }
    // SAFETY: forwarded (cold by-name fallback).
    unsafe {
        with_env_view(env, |env| {
            let stream = JObject::from_raw(env, stream);
            let closed = env.call_method(&stream, jni_str!("close"), jni_sig!("()V"), &[]);
            fallback_result(env, closed.map(|_| ()))
        })
    }
}

/// Run the cold-path scrub → `byte_array_from_slice` → `invoke` → scrub
/// recipe shared by [`call_header_consumer_local`] and
/// [`write_output_local`] ([`complete_future_local`] carries its own copy:
/// it reports whether `complete()` was reached).
///
/// 1. Scrub any pending exception from the failed JNI call that routed
///    us here — `byte_array_from_slice` must NOT be invoked with an
///    exception in flight.
/// 2. Allocate the Java `byte[]` for `bytes`.  If allocation ITSELF
///    leaves a pending exception (e.g. OOM), scrub it before surfacing
///    the error so it does not leak into the caller's next JNI call.
/// 3. Invoke `invoke(env, &arr_obj)` to deliver the array.
/// 4. Scrub on BOTH success and failure so a throwing consumer cannot
///    poison the thread's next JNI call.
/// 5. Propagate `invoke`'s result verbatim.
fn cold_path_byte_array_call<F>(
    env: &mut jni::Env<'_>,
    bytes: &[u8],
    invoke: F,
) -> jni::errors::Result<()>
where
    F: FnOnce(&mut jni::Env<'_>, &JObject<'_>) -> jni::errors::Result<()>,
{
    clear_pending_exception(env);
    let arr = match env.byte_array_from_slice(bytes) {
        Ok(arr) => arr,
        Err(e) => {
            clear_pending_exception(env);
            return Err(e);
        }
    };
    let arr_obj: JObject = arr.into();
    let result = invoke(env, &arr_obj);
    clear_pending_exception(env);
    result
}

/// Fire `Consumer.accept(byte[])` through a **local** consumer reference,
/// for the cold setup-failure / fallback paths of the streaming-with-header
/// dispatchers that run on the JNI entry thread.
///
/// Uses the checked `call_method` (no cached `JMethodID`) — these paths are
/// rare (oversized / failed ingress read, or a buffer-checkout failure during
/// setup), and it delivers the mandatory single header callback even when
/// the allocation that failed was the setup's — upholding the "header
/// consumer invoked exactly once on every code path" contract.
pub fn call_header_consumer_local(
    env: &mut jni::Env<'_>,
    consumer: &JObject<'_>,
    header_bytes: &[u8],
) -> jni::errors::Result<()> {
    cold_path_byte_array_call(env, header_bytes, |env, arr_obj| {
        env.call_method(
            consumer,
            jni_str!("accept"),
            jni_sig!("(Ljava/lang/Object;)V"),
            &[JValue::Object(arr_obj)],
        )
        .map(|_| ())
    })
}

/// Write a locally built response body to an `OutputStream` through a
/// **local** reference: the body half of the header-first fallbacks (see
/// `notify_local_wire` in `jni_impl_streaming_header.rs`).  Like
/// [`call_header_consumer_local`] it uses the checked `call_method` and
/// clears any exception the write raised, so the caller decides what to
/// surface.
pub fn write_output_local(
    env: &mut jni::Env<'_>,
    stream: &JObject<'_>,
    body: &[u8],
) -> jni::errors::Result<()> {
    cold_path_byte_array_call(env, body, |env, arr_obj| {
        env.call_method(
            stream,
            jni_str!("write"),
            jni_sig!("([B)V"),
            &[JValue::Object(arr_obj)],
        )
        .map(|_| ())
    })
}

/// Complete a `CompletableFuture` via a **local** reference, for the
/// cold error / fallback paths of `dispatchAsync` that run on the JNI
/// entry thread (where the original `future` local ref is still valid).
///
/// Uses the checked `call_method` — these paths are rare (oversized
/// request, JNI conversion failure, VM-promotion / scheduling failure),
/// so they do not need the cached-`JMethodID` fast path that
/// [`complete_future`] uses for the per-dispatch hot completion on the
/// worker thread.
///
/// The outcome mirrors [`complete_future`]: `ArrayAllocFailed` means the
/// payload `byte[]` could not be allocated, so `complete()` never ran and the
/// caller may retry with a smaller payload; `Invoked` means `complete()` ran
/// (it resolved the future, found it resolved, or threw) and must not be
/// repeated.
pub fn complete_future_local(
    env: &mut jni::Env<'_>,
    future: &JObject<'_>,
    bytes: &[u8],
) -> CompleteAttempt {
    clear_pending_exception(env);
    let attempt =
        env.byte_array_from_slice(bytes)
            .map_or(CompleteAttempt::ArrayAllocFailed, |arr| {
                let arr_obj: JObject = arr.into();
                let _ = env.call_method(
                    future,
                    jni_str!("complete"),
                    jni_sig!("(Ljava/lang/Object;)Z"),
                    &[JValue::Object(&arr_obj)],
                );
                CompleteAttempt::Invoked
            });
    clear_pending_exception(env);
    attempt
}

/// Whether a [`complete_future`] attempt actually reached
/// `CompletableFuture.complete(byte[])` on the Java side.
///
/// `dispatchAsync`'s always-complete fallback needs this distinction:
/// its retry with a tiny error payload only makes sense when the first
/// attempt never reached Java (allocating the response `byte[]` failed,
/// e.g. OOM on a large response). Once `complete()` HAS been invoked,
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
    /// The response `byte[]` could not be allocated, so `complete()` was
    /// never reached and the future is still unresolved — a retry with a
    /// smaller payload is worthwhile.
    ArrayAllocFailed,
}

/// Call `CompletableFuture.complete(byte[])` from a worker thread (the
/// `dispatchAsync` completion) and leave the thread clean.
///
/// `NewByteArray` + `SetByteArrayRegion` + `CallBooleanMethodA` + one
/// `ExceptionCheck` + `DeleteLocalRef` (5 raw JNI calls; plus the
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
pub unsafe fn complete_future(env: *mut JNIEnv, future: jobject, bytes: &[u8]) -> CompleteAttempt {
    // SAFETY: see the function contract.
    unsafe {
        let Ok(array) = raw_jni::byte_array_from_slice(env, bytes) else {
            // OOM (pending, cleared here) or a payload too long for Java.
            let _ = raw_jni::take_exception(env);
            return CompleteAttempt::ArrayAllocFailed;
        };
        match method_cache_raw(env) {
            Some(cache) => {
                // Resolved on `java.util.concurrent.CompletableFuture` as
                // `(Ljava/lang/Object;)Z` (class pinned); one object argument.
                // A throw is cleared by the helper and still means "invoked".
                let _ = raw_jni::call_boolean_method(
                    env,
                    future,
                    cache.future_complete.raw(),
                    &[obj_arg(array)],
                );
            }
            None => with_env_view(env, |env| {
                let future = JObject::from_raw(env, future);
                let array = JObject::from_raw(env, array);
                let completed = env.call_method(
                    &future,
                    jni_str!("complete"),
                    jni_sig!("(Ljava/lang/Object;)Z"),
                    &[JValue::Object(&array)],
                );
                let _ = fallback_result(env, completed.map(|_| ()));
            }),
        }
        raw_jni::delete_local_ref(env, array);
        CompleteAttempt::Invoked
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::time::Instant;

    use super::{
        LocalEnv, ZERO_READ_SILENCE_BUDGET, zero_read_backoff, zero_read_silence_exhausted,
    };

    /// `LocalEnv` — and so every caller-thread callback capturing it — must
    /// stay `!Send` and `!Sync`: those callbacks use the native method's own
    /// env and local refs, which are valid on that thread only.  This fails
    /// to compile (ambiguous impl) the day it becomes `Send` or `Sync`, e.g.
    /// if the raw pointer were replaced by a `Send` wrapper.
    #[test]
    fn local_env_is_not_send() {
        trait AmbiguousIfSend<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}
        trait AmbiguousIfSync<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}

        <LocalEnv<'static> as AmbiguousIfSend<_>>::check();
        <LocalEnv<'static> as AmbiguousIfSync<_>>::check();
    }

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
