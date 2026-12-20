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
//! The module is private (`mod streaming_closures` in `lib.rs`), so the
//! `pub` items here are visible only inside the crate: none is re-exported
//! from the crate root.  The JNI ABI surface (the `Java_...` symbols) is
//! spread over [`crate::jni_impl`] and its `jni_impl_*` sibling modules.

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jni::ids::JMethodID;
use jni::objects::{JClass, JObject};
use jni::refs::Global;
use jni::signature::{MethodSignature, Primitive, ReturnType};
use jni::strings::JNIStr;
use jni::sys::{jint, jvalue};
use jni::{JValue, JValueOwned, jni_sig, jni_str};

use crate::daemon_env::with_cached_daemon_env_no_frame;
use crate::jni_impl::{clear_pending_exception, streaming_chunk_size, take_pending_exception};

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

    fn method_id(&self) -> JMethodID {
        // `_class` pins the Java class for as long as this method ID is cached:
        // JNI method IDs can be invalidated if their class unloads.
        self.method_id
    }
}

struct MethodCache {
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
/// * [`crate::daemon_env`] never reuses a cached `Env`: every call resolves
///   the current thread's env through `GetEnv` on the requested `JavaVM`, and
///   compares the raw `JavaVM` pointer of its own recorded attachment only on
///   the attach path (a record for a different VM is detached first).
///
/// A per-call `JavaVM` check is intentionally NOT added: it would require a
/// `GetJavaVM` JNI call on every streaming chunk — the exact per-chunk JNI
/// cost this cache exists to eliminate — to guard against a multi-JVM
/// configuration the platform already forbids. Trading hot-path throughput
/// for that guard would be a net regression.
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
    // ever changes (cf. `make_push_closure`'s `i32::try_from(...).unwrap_or(...)`
    // and `make_pull_closure`'s `usize::try_from` fallback).
    let step_count = over_threshold.saturating_add(1);
    Some((ZERO_READ_BACKOFF_STEP * step_count).min(ZERO_READ_BACKOFF_CAP))
}

fn method_cache(env: &mut jni::Env<'_>) -> Option<&'static MethodCache> {
    // `OnceLock::get_or_init` serialises concurrent first callers so exactly one
    // initializer runs (matching `RUNTIME_WORKER_THREADS`, `MAX_REQUEST_BYTES`,
    // `STREAMING_CHUNK_BYTES`, and `DEFAULT_ROUTER` elsewhere in the workspace).
    // The fast path after initialisation is a single relaxed load, identical to
    // the previous `get()` early-return.
    let state = METHOD_CACHE.get_or_init(|| {
        MethodCache::resolve(env).map_or_else(
            |_| {
                // Cache init is best-effort.  If class lookup, method lookup,
                // or global-ref promotion fails, clear only that init-time
                // exception and run the exact old string-based call path below.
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

/// One-line receiver-null predicate on the streaming hot path, called
/// once per cached-`JMethodID` wrapper (six methods: `InputStream.read`,
/// `InputStream.close`, `OutputStream.write`, `OutputStream.flush`,
/// `Consumer.accept`, `CompletableFuture.complete`).
/// `#[inline]` matches the file's discipline for one-line predicates
/// ([`take_pending_exception`], `header_value_from_owner` /
/// `parse_method_or_405` / `invalid_request_err` / `header_value_to_owned`
/// across the crate) and locks the guarantee that codegen stays
/// byte-identical to the prior inline `!raw.is_null()` expression the
/// compiler was already folding at every call site.
#[inline]
fn can_call_unchecked(obj: &Global<JObject<'static>>) -> bool {
    !obj.as_ref().as_raw().is_null()
}

fn call_cached_method<'local>(
    env: &mut jni::Env<'local>,
    obj: &Global<JObject<'static>>,
    method: &CachedMethod,
    ret_ty: ReturnType,
    args: &[jvalue],
) -> jni::errors::Result<JValueOwned<'local>> {
    // SAFETY: every `CachedMethod` is resolved by the JVM from a
    // bootstrap `java.*` class using the exact name/signature strings
    // previously passed to `Env::call_method`, and its `Global<JClass>`
    // pins that class for the process lifetime.  Each caller builds raw
    // `jvalue` arguments from the same `JValue` list as the former
    // checked call and passes the matching `ReturnType`; null receivers
    // are routed to the checked fallback before reaching this helper.
    unsafe { env.call_method_unchecked(obj, method.method_id(), ret_ty, args) }
}

fn call_input_stream_read(
    env: &mut jni::Env<'_>,
    stream: &Global<JObject<'static>>,
    buf: &Global<jni::objects::JByteArray<'static>>,
) -> jni::errors::Result<jint> {
    if can_call_unchecked(stream)
        && let Some(cache) = method_cache(env)
    {
        let args: [jvalue; 1] = [JValue::Object(buf.as_ref()).as_jni()];
        return call_cached_method(
            env,
            stream,
            &cache.input_stream_read,
            ReturnType::Primitive(Primitive::Int),
            &args,
        )?
        .i();
    }

    env.call_method(
        stream,
        jni_str!("read"),
        jni_sig!("([B)I"),
        &[JValue::Object(buf.as_ref())],
    )?
    .i()
}

fn call_output_stream_write(
    env: &mut jni::Env<'_>,
    stream: &Global<JObject<'static>>,
    buf: &Global<jni::objects::JByteArray<'static>>,
    len: jint,
) -> jni::errors::Result<()> {
    if can_call_unchecked(stream)
        && let Some(cache) = method_cache(env)
    {
        let args: [jvalue; 3] = [
            JValue::Object(buf.as_ref()).as_jni(),
            JValue::Int(0).as_jni(),
            JValue::Int(len).as_jni(),
        ];
        call_cached_method(
            env,
            stream,
            &cache.output_stream_write,
            ReturnType::Primitive(Primitive::Void),
            &args,
        )?;
        return Ok(());
    }

    env.call_method(
        stream,
        jni_str!("write"),
        jni_sig!("([BII)V"),
        &[
            JValue::Object(buf.as_ref()),
            JValue::Int(0),
            JValue::Int(len),
        ],
    )?;
    Ok(())
}

/// `OutputStream.flush()` — the response-streaming flush hint (an empty
/// chunk from the header-first dispatchers, fired before the body waits),
/// so a servlet container does not hold incremental output (SSE events, the
/// committed status line) in its buffer.
fn call_output_stream_flush(
    env: &mut jni::Env<'_>,
    stream: &Global<JObject<'static>>,
) -> jni::errors::Result<()> {
    if can_call_unchecked(stream)
        && let Some(cache) = method_cache(env)
    {
        call_cached_method(
            env,
            stream,
            &cache.output_stream_flush,
            ReturnType::Primitive(Primitive::Void),
            &[],
        )?;
        return Ok(());
    }

    env.call_method(stream, jni_str!("flush"), jni_sig!("()V"), &[])?;
    Ok(())
}

/// Shared body of the two single-`JObject`-argument callback helpers
/// ([`call_consumer_accept`] and [`call_future_complete`]).
///
/// Both had a byte-for-byte identical shape and differed only in the
/// `CachedMethod` they select, their [`ReturnType`], and the name /
/// signature literals their checked fallback passes — so the logic lives
/// here once and each wrapper supplies just those three things.
///
/// Path selection order is preserved exactly: the cached fast path is
/// taken only when the receiver is non-null (`can_call_unchecked`) **and**
/// [`method_cache`] resolved; anything else falls through to `fallback`.
///
/// **Pending-exception contract:** BOTH paths report a throw as
/// `Err(jni::errors::Error::JavaException)` and NEITHER clears it —
/// jni's `call_method_unchecked` post-checks the exception, so the `Err`
/// arrives only AFTER the Java method has already run. Callers must
/// therefore (a) scrub the still-pending exception before the thread
/// issues its next JNI call, via [`take_pending_exception`] (see
/// [`call_header_consumer`]) or `clear_pending_exception` (see
/// [`complete_future`]), and (b) never read an `Err` as "the Java method
/// was skipped".
///
/// The invoked method's return value is discarded on both paths — the
/// `void` of `Consumer.accept` and the `boolean` of
/// `CompletableFuture.complete` (whose "was already completed" answer no
/// caller inspects) alike.
fn call_object_arg_method<S, F>(
    env: &mut jni::Env<'_>,
    obj: &Global<JObject<'static>>,
    arg: &JObject<'_>,
    select: S,
    ret_ty: ReturnType,
    fallback: F,
) -> jni::errors::Result<()>
where
    S: FnOnce(&MethodCache) -> &CachedMethod,
    F: FnOnce(
        &mut jni::Env<'_>,
        &Global<JObject<'static>>,
        &JObject<'_>,
    ) -> jni::errors::Result<()>,
{
    if can_call_unchecked(obj)
        && let Some(cache) = method_cache(env)
    {
        let args: [jvalue; 1] = [JValue::Object(arg).as_jni()];
        call_cached_method(env, obj, select(cache), ret_ty, &args)?;
        return Ok(());
    }

    fallback(env, obj, arg)
}

fn call_consumer_accept(
    env: &mut jni::Env<'_>,
    consumer: &Global<JObject<'static>>,
    arg: &JObject<'_>,
) -> jni::errors::Result<()> {
    call_object_arg_method(
        env,
        consumer,
        arg,
        |cache| &cache.consumer_accept,
        ReturnType::Primitive(Primitive::Void),
        |env, consumer, arg| {
            env.call_method(
                consumer,
                jni_str!("accept"),
                jni_sig!("(Ljava/lang/Object;)V"),
                &[JValue::Object(arg)],
            )?;
            Ok(())
        },
    )
}

fn call_future_complete(
    env: &mut jni::Env<'_>,
    future: &Global<JObject<'static>>,
    arg: &JObject<'_>,
) -> jni::errors::Result<()> {
    call_object_arg_method(
        env,
        future,
        arg,
        |cache| &cache.future_complete,
        ReturnType::Primitive(Primitive::Boolean),
        |env, future, arg| {
            env.call_method(
                future,
                jni_str!("complete"),
                jni_sig!("(Ljava/lang/Object;)Z"),
                &[JValue::Object(arg)],
            )?;
            Ok(())
        },
    )
}

/// Build the request-body pull closure shared by the two
/// full-streaming JNI entry points.
///
/// The Java-side chunk buffer (`buf`) is allocated **once** by the
/// caller and promoted to a global ref — reused across every
/// chunk instead of `new_byte_array` per chunk; it holds
/// [`streaming_chunk_size`] bytes (256 KiB by default).  Bytes are
/// copied out via [`crate::jni_buf::read_byte_array_region`] straight
/// into a `Vec`'s uninitialised spare capacity (no zero fill), and
/// **only the `n` bytes actually read** are copied, never the whole
/// buffer.
pub fn make_pull_closure(
    jvm: jni::JavaVM,
    stream: Arc<Global<JObject<'static>>>,
    buf: Arc<Global<jni::objects::JByteArray<'static>>>,
) -> impl FnMut() -> vespera_inprocess::RequestChunk + Send + 'static {
    use vespera_inprocess::RequestChunk;
    let chunk_size = streaming_chunk_size();
    let mut consecutive_empty_reads = 0_u32;
    // When the current run of empty reads began (`None` = no run).
    let mut empty_run_started: Option<std::time::Instant> = None;
    move || -> RequestChunk {
        // Daemon-attach this (Tokio `spawn_blocking`) thread once,
        // cached in TLS, instead of attach+detach per chunk.  No local
        // frame: the body below creates no JNI local refs (cached
        // unchecked `read` call + raw `get_region` into a Rust Vec), so
        // the per-chunk frame would be pure overhead.
        let result: jni::errors::Result<RequestChunk> =
            with_cached_daemon_env_no_frame(&jvm, |env| {
                // The Java `read()` threw: clear it and abort the request body.
                // No `ExceptionDescribe`: a client-aborted upload is routine, and
                // a raw stack trace on stderr bypasses the host's logging; the
                // Java side (`GatedRequestInputStream`) logs the failure at DEBUG.
                let Ok(n) = call_input_stream_read(env, &stream, &buf) else {
                    clear_pending_exception(env);
                    return Ok(RequestChunk::Error);
                };
                // A thrown `read()` must ABORT the request body so a truncated
                // upload is rejected, and must never be misread as EOF
                // (`n < 0`) or a chunk. Both paths of `call_input_stream_read`
                // already report it as `Err(JavaException)` — jni 0.22's
                // `call_method_unchecked` post-checks the exception like the
                // checked `call_method` (see `call_object_arg_method`) — so the
                // `Err` arm above aborts (`RequestChunk::Error`) after
                // clearing the exception. This
                // check is defence in depth: should an `Ok(n)` ever arrive
                // with an exception pending (a jni version whose unchecked
                // call stops post-checking), `n` is garbage and is not
                // interpreted.
                if take_pending_exception(env) {
                    return Ok(RequestChunk::Error);
                }
                // InputStream.read(byte[]) contract (mirrored in the
                // VesperaBridge javadoc): -1 = EOF, 0 = empty read that
                // MUST be retried.  The inprocess producer skips empty
                // chunks and keeps pulling, so report `0` as an empty
                // chunk rather than end-of-stream.  Only -1 is EOF: any other
                // negative value is a contract violation, and treating it as
                // EOF would accept a truncated upload as complete.
                if n == -1 {
                    consecutive_empty_reads = 0;
                    empty_run_started = None;
                    return Ok(RequestChunk::End);
                }
                if n < 0 {
                    return Ok(RequestChunk::Error);
                }
                if n == 0 {
                    consecutive_empty_reads = consecutive_empty_reads.saturating_add(1);
                    let now = std::time::Instant::now();
                    let started = *empty_run_started.get_or_insert(now);
                    // Only a long unbroken silence aborts; short runs back
                    // off (bounded) and keep the stream open.
                    if zero_read_silence_exhausted(started, now) {
                        return Ok(RequestChunk::Error);
                    }
                    if let Some(delay) = zero_read_backoff(consecutive_empty_reads) {
                        std::thread::sleep(delay);
                    }
                    return Ok(RequestChunk::Data(Vec::new()));
                }
                consecutive_empty_reads = 0;
                empty_run_started = None;
                // `n > 0` here (the `< 0` and `== 0` cases returned above), so a
                // positive `jint` always fits `usize`.  Avoid a panic site on
                // this FFI hot path: an impossible conversion failure aborts the
                // request body (`RequestChunk::Error`) instead of unwinding
                // across the JNI boundary.
                let Ok(n) = usize::try_from(n) else {
                    return Ok(RequestChunk::Error);
                };
                // `InputStream.read(byte[])` MUST return at most the buffer
                // length; a larger value is a contract violation (a buggy or
                // hostile stream).  Treat it as stream corruption and ABORT
                // the request body instead of silently clamping it to a
                // "valid" read — clamping would feed a truncated / mis-sized
                // chunk downstream and accept a corrupted upload as complete.
                if n > chunk_size {
                    return Ok(RequestChunk::Error);
                }
                // Copy the n bytes just read into the Java buffer straight into
                // uninitialised capacity — no zero-fill to immediately overwrite.
                let arr: &jni::objects::JByteArray<'_> = buf.as_ref().as_ref();
                let data = crate::jni_buf::read_byte_array_region(env, arr, n)?;
                Ok(RequestChunk::Data(data))
            });
        // A JNI failure here — most importantly a `InputStream.read`
        // that threw (jni-rs surfaces a pending Java exception as
        // `Err`) — aborts the request body via `RequestChunk::Error`
        // instead of being silently mistaken for a clean EOF, so a
        // truncated upload is rejected rather than accepted as complete.
        result.unwrap_or(RequestChunk::Error)
    }
}

/// Build the response-body push closure shared by every streaming JNI entry
/// point that writes a response body (`dispatchStreaming`,
/// `dispatchFullStreaming`, the two `*WithHeader` symbols and
/// `DirectStash.stream0`).
///
/// The Java-side buffer (`buf`, [`streaming_chunk_size`] bytes) is
/// allocated **once** by the caller and reused for every chunk via
/// `JByteArray::set_region` + `OutputStream.write(byte[], int, int)`
/// — the previous implementation allocated a fresh exact-size Java
/// array per chunk (`byte_array_from_slice`).  Axum body frames are
/// unbounded in size, so frames larger than the buffer are written
/// in buffer-sized segments.
///
/// An **empty** chunk is the dispatcher's flush hint (see
/// `vespera_inprocess::dispatch_streaming_with_header_async`): it calls
/// `OutputStream.flush()` instead of writing.
///
/// `reached` is set (Release) as soon as the sink accepts ANY segment of a
/// chunk, so a caller can tell "bytes reached Java" from the returned
/// `ControlFlow`: a chunk split into several segments can fail after its
/// first segment was already written.
///
/// NOTE: when request pull and response push run concurrently
/// (bidirectional streaming), each side MUST own a **separate**
/// buffer — they execute on different threads.
pub fn make_push_closure(
    jvm: jni::JavaVM,
    stream: Global<JObject<'static>>,
    buf: Arc<Global<jni::objects::JByteArray<'static>>>,
    reached: Arc<AtomicBool>,
) -> impl FnMut(&[u8]) -> ControlFlow<()> + Send + 'static {
    let chunk_size = streaming_chunk_size();
    // `chunk_size` is config-clamped to <= 8 MiB (see `MAX_STREAMING_CHUNK_BYTES` in
    // `vespera_inprocess`'s `config` module),
    // so every segment length (<= chunk_size) fits an `i32`.  Precompute the
    // saturating bound once so the per-segment length conversion below needs no
    // panic site. The `unwrap_or` fallback (`i32::MAX`) is unreachable under
    // the clamp. Were the clamp ever broken, the first bounds check hit is
    // `set_region` below, which rejects a segment longer than the Java buffer
    // before `write` runs; that error ends the stream as a write failure.
    let chunk_size_i32 = i32::try_from(chunk_size).unwrap_or(i32::MAX);
    // Latches once the Java OutputStream errors (e.g. the client
    // disconnected mid-download): subsequent frames become a cheap
    // no-op instead of repeatedly crossing JNI to write into a broken
    // sink and clearing the resulting exception every time.
    let mut failed = false;
    move |chunk: &[u8]| {
        if failed {
            return ControlFlow::Break(());
        }
        // Daemon-attach this thread once, cached in TLS, instead of
        // attach+detach per frame.  No local frame: the body below
        // creates no JNI local refs (cached unchecked `write` call +
        // `set_region`), so the per-chunk frame would be pure overhead.
        let outcome = with_cached_daemon_env_no_frame(&jvm, |env| -> jni::errors::Result<()> {
            if chunk.is_empty() {
                call_output_stream_flush(env, &stream)?;
                // Same pending-exception latch as `write()` below.
                if take_pending_exception(env) {
                    return Err(jni::errors::Error::JavaException);
                }
                return Ok(());
            }
            let arr: &jni::objects::JByteArray<'_> = buf.as_ref().as_ref();
            write_segments(chunk, chunk_size, &reached, |seg| {
                // `seg.len() <= chunk_size` (max 8 MiB) so it always fits
                // both the buffer and `i32`.
                arr.set_region(env, 0, crate::jni_buf::as_jbytes(seg))?;
                // seg.len() <= chunk_size <= 8 MiB always fits i32. If the clamp
                // invariant ever broke, `set_region` above already rejected an
                // over-long segment (a write failure ending the stream); the
                // `unwrap_or(chunk_size_i32)` fallback only keeps this FFI hot
                // path panic-free, it is not a bounds check of its own.
                let len = i32::try_from(seg.len()).unwrap_or(chunk_size_i32);
                call_output_stream_write(env, &stream, &buf, len)?;
                // A thrown `write()` (e.g. the client disconnected mid-download)
                // already latched through the `?` above, which leaves the
                // exception PENDING (see `call_object_arg_method`) for the
                // wrapper to scrub. This is the belt-and-braces guard for an
                // exception left pending WITHOUT an `Err`: it keeps the `failed`
                // latch authoritative — we STOP writing the remaining
                // segments/frames instead of futilely streaming the rest of the
                // body into a dead stream.
                if take_pending_exception(env) {
                    return Err(jni::errors::Error::JavaException);
                }
                Ok(())
            })
        });
        if outcome.is_err() {
            failed = true;
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// Writes `chunk` through `write_segment` in `chunk_size` pieces, latching
/// `reached` after each piece the sink accepted.  The first failing piece
/// stops the loop (the remaining segments are never attempted), and an
/// earlier accepted piece keeps `reached` set.
pub fn write_segments(
    chunk: &[u8],
    chunk_size: usize,
    reached: &AtomicBool,
    mut write_segment: impl FnMut(&[u8]) -> jni::errors::Result<()>,
) -> jni::errors::Result<()> {
    for seg in chunk.chunks(chunk_size) {
        write_segment(seg)?;
        reached.store(true, Ordering::Release);
    }
    Ok(())
}

pub fn call_header_consumer(
    env: &mut jni::Env<'_>,
    consumer: &Global<JObject<'static>>,
    header_bytes: &[u8],
) -> jni::errors::Result<()> {
    env.with_local_frame::<_, _, jni::errors::Error>(8, |env| {
        let arr = env.byte_array_from_slice(header_bytes)?;
        let arr_obj: JObject = arr.into();
        let result = call_consumer_accept(env, consumer, &arr_obj);
        // A throwing `Consumer.accept` surfaces as `Err` and leaves the
        // exception PENDING (see `call_object_arg_method`). Scrub it FIRST so
        // the thread is left clean on both paths, then fail: a throwing header
        // consumer is a FAILURE, and reporting `Ok` would record
        // `header_sent = true` for a header the Java side never accepted,
        // streaming the body over a failed header instead of aborting.
        if take_pending_exception(env) {
            return Err(jni::errors::Error::JavaException);
        }
        result?;
        Ok(())
    })
}

/// Run the cold-path scrub → `byte_array_from_slice` → `invoke` → scrub
/// recipe shared by [`call_header_consumer_local`] and [`complete_future_local`].
///
/// The five-step contract used by the cold setup-failure / fallback paths is:
/// 1. Scrub any pending exception from the failed JNI call that routed
///    us here — `byte_array_from_slice` must NOT be invoked with an
///    exception in flight.
/// 2. Allocate the Java `byte[]` for `bytes`.  If allocation ITSELF
///    leaves a pending exception (e.g. OOM), scrub it before surfacing
///    the error so it does not leak into the caller's next JNI call.
/// 3. Invoke `invoke(env, &arr_obj)` to deliver the array to its
///    Java-side consumer (`Consumer.accept` / `CompletableFuture.complete`
///    today; the FnOnce makes this open to future cold-path consumers
///    without re-duplicating the scrub framing).
/// 4. Scrub on BOTH success and failure so a throwing consumer cannot
///    poison the thread's next JNI call.
/// 5. Propagate `invoke`'s result verbatim.
///
/// Keeping the scrub contract in one place is the whole point — both
/// existing call sites previously inlined the recipe with comments
/// re-explaining the invariant per copy, exactly the shape that drifts
/// when someone updates only one site.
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
/// dispatchers that run on the JNI entry thread (where the original
/// `header_consumer` local ref is still valid).
///
/// Uses the checked `call_method` (no cached `JMethodID`) — these paths are
/// rare (oversized / failed ingress read, or a global-ref / VM-promotion /
/// buffer-checkout failure during setup). Crucially it does NOT promote the
/// consumer to a `Global` first, so it still delivers the mandatory single
/// header callback even when the very allocation that would promote it is what
/// failed — upholding the "header consumer invoked exactly once on every code
/// path" contract so the Java caller never hangs.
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
/// `notify_local_wire` in `jni_impl_streaming_header.rs`), which run on the
/// JNI entry thread where the original stream local ref is still valid.
/// Like [`call_header_consumer_local`] it uses the checked `call_method`
/// and clears any exception the write raised, so the caller decides what
/// to surface.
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
/// worker thread.  This lets `dispatchAsync` hold a **single** `Global`
/// ref (for the spawned task) instead of a second one kept solely for
/// these on-thread completions.
///
/// The outcome mirrors [`complete_future`]: `ArrayAllocFailed` means the
/// payload `byte[]` could not be allocated, so `complete()` never ran and the
/// caller may retry with a smaller payload; `Invoked` means `complete()` ran
/// (it resolved the future, found it resolved, or threw) and must not be
/// repeated. The original exception of a throwing `complete()` is discarded:
/// the caller converts a JNI failure into a best-effort completion.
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

/// Best-effort `InputStream.close()` — invoked after a bidirectional
/// dispatch finishes to unblock a request producer parked in a blocking
/// `read`, so the dispatch cannot hang on a stuck upload.  Any pending
/// exception (e.g. an `IOException` from closing an already-broken
/// stream) is cleared so the thread is left clean.
///
/// Runs once per bidirectional dispatch, so it takes the cached-`JMethodID`
/// path like the per-chunk callbacks (no by-name method lookup) and creates
/// no local reference there: callers run it under
/// [`with_cached_daemon_env_no_frame`].  The checked fallback (null
/// receiver / unresolvable cache) looks the method up by name, so it keeps
/// its own local frame.
pub fn close_input_stream(
    env: &mut jni::Env<'_>,
    stream: &Global<JObject<'static>>,
) -> jni::errors::Result<()> {
    let result = if can_call_unchecked(stream)
        && let Some(cache) = method_cache(env)
    {
        call_cached_method(
            env,
            stream,
            &cache.input_stream_close,
            ReturnType::Primitive(Primitive::Void),
            &[],
        )
        .map(|_| ())
    } else {
        env.with_local_frame::<_, _, jni::errors::Error>(4, |env| {
            env.call_method(stream, jni_str!("close"), jni_sig!("()V"), &[])
                .map(|_| ())
        })
    };
    // Scrub a pending exception (e.g. an `IOException` from closing an
    // already-broken stream) on BOTH success and failure — capturing the
    // result and clearing BEFORE `?` so a throwing `close()` still leaves the
    // thread clean, matching `complete_future{,_local}`'s self-contained
    // contract (the prior `?`-before-clear returned early on a throw).
    clear_pending_exception(env);
    result?;
    Ok(())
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

/// Call `CompletableFuture.complete(byte[])` and clear any pending
/// JNI exception so the worker thread is left clean for subsequent
/// dispatches.
///
/// A throwing `complete()` is reported as [`CompleteAttempt::Invoked`],
/// not as a failure: `call_method_unchecked` post-checks the pending
/// exception, so the throw surfaces only AFTER the Java method has run
/// (see [`call_object_arg_method`]). Treating it as a failure is what
/// made the caller complete the same future twice.
pub fn complete_future(
    env: &mut jni::Env<'_>,
    future: &Global<JObject<'static>>,
    bytes: &[u8],
) -> CompleteAttempt {
    // Capture the outcome instead of `?`-propagating so the exception clear
    // below runs on EVERY path. The prior early `?` on byte_array_from_slice
    // / complete() returned before the clear, leaking a pending exception
    // onto the (pooled, daemon-attached) worker thread for the next dispatch
    // — contradicting this function's own "left clean" contract.
    let attempt =
        env.byte_array_from_slice(bytes)
            .map_or(CompleteAttempt::ArrayAllocFailed, |arr| {
                let arr_obj: JObject = arr.into();
                // Both the cached and the checked path reach the Java method
                // before they can report a throw, so any error here means
                // `complete()` ran — discard it and report `Invoked`.
                let _ = call_future_complete(env, future, &arr_obj);
                CompleteAttempt::Invoked
            });
    // Always clear any leftover exception (e.g. if Java's complete() threw
    // via a buggy whenComplete handler): we MUST NOT leave the attached
    // thread in a faulted state because subsequent JNI calls will misbehave
    // silently.
    clear_pending_exception(env);
    attempt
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
