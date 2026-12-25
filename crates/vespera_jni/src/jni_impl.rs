use std::cell::Cell;
use std::ptr;

use jni::EnvUnowned;
use jni::objects::{JByteArray, JClass, JObject};
use jni::sys::{jbyteArray, jint};
use vespera_inprocess::__WireResponse as WireResponse;

use crate::raw_jni::{self, LocalEnv};
use crate::streaming_closures::{
    DynChunk, DynHeader, LocalPush, close_on_finish, local_byte_array, make_pull_closure,
};

// Per-thread reusable Java chunk buffers for the streaming paths live in
// a sidecar module to keep this file within the 1000-line source cap.
#[path = "jni_impl_streaming_buffer.rs"]
pub mod streaming_buffer;
use streaming_buffer::{PullPushBuffers, pull_buffer_len, release_pull_lease, release_push_lease};

// Runtime / streaming configuration JNI hooks (seeded from
// `VesperaBridge.init()` before the first dispatch) live in a sidecar
// module so this file stays focused on the per-request dispatch symbols.
#[path = "jni_impl_config.rs"]
mod config;
pub use config::{
    DEFAULT_ASYNC_MAX_IN_FLIGHT, async_in_flight, async_max_in_flight, set_async_max_in_flight,
    streaming_chunk_size,
};
use config::{async_overloaded_wire, try_acquire_async_permit};

// Shared runtime lifecycle (lazy build, in-flight leases, deferred hooks,
// graceful shutdown) and its worker / blocking-pool knobs live in
// `vespera_inprocess::runtime`, shared with the C ABI (`vespera_inprocess::ffi`)
// so a cdylib exporting both serves JVM and C hosts from ONE runtime.
pub use vespera_inprocess::runtime::{
    DEFAULT_RUNTIME_MAX_BLOCKING_THREADS, RUNTIME_SHUT_DOWN_MSG, RuntimeHook,
    block_on_shared_runtime, discard_panic_payload, on_shared_runtime, runtime,
    runtime_max_blocking_threads, runtime_unavailable_wire, runtime_worker_threads,
    set_runtime_max_blocking_threads, set_runtime_worker_threads, start_runtime_for_hooks,
};

/// Set by [`mark_jni_loaded`]: a JVM (not a C host) loaded this library.
static JNI_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The `JavaVM` argument of the generated `JNI_OnLoad`.  Only the JVM makes
/// one, so the pointer is its own.
#[doc(hidden)]
#[repr(transparent)]
pub struct LoadingVm(*mut jni::sys::JavaVM);

/// Mark that the library was loaded by `vm`; also marks the host as loaded for
/// `vespera::cron` ([`vespera_inprocess::runtime::mark_host_loaded`]), and
/// hands the VM to the `jni` crate: `vespera::jni::JavaVM::singleton()` is what
/// a handler that calls back into Java has.
fn mark_jni_loaded(LoadingVm(vm): LoadingVm) {
    if !vm.is_null() {
        // SAFETY: the process's `JavaVM`, as the JVM passed it.
        let _ = unsafe { jni::JavaVM::from_raw(vm) };
    }
    JNI_LOADED.store(true, std::sync::atomic::Ordering::SeqCst);
    vespera_inprocess::runtime::mark_host_loaded();
}

/// Body of the `JNI_OnLoad` that `jni_app!` / `jni_apps!` generate:
/// `register` runs the user's factories, and the load fails with `JNI_ERR`
/// when it returns `false` or panics.
#[doc(hidden)]
pub fn on_load(vm: LoadingVm, register: impl FnOnce() -> bool) -> jint {
    mark_jni_loaded(vm);
    let mut registered = false;
    guard_void_symbol(|| registered = register());
    if registered {
        jni::sys::JNI_VERSION_1_8
    } else {
        jni::sys::JNI_ERR
    }
}

/// Whether a JVM loaded this library.
pub fn jni_loaded() -> bool {
    JNI_LOADED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Shut the shared runtime down
/// ([`vespera_inprocess::runtime::shutdown_runtime`]), then drop the stashed
/// DIRECT overflows, which can no longer be redeemed.
pub fn shutdown_runtime(timeout: std::time::Duration) -> bool {
    vespera_inprocess::runtime::shutdown_runtime_then(timeout, direct_stash::clear_stash)
}

/// Canonical `400` wire response for an invalid JNI input byte array.
/// `detail` is rendered in the parenthesised tail (`null`,
/// `length query failed`, `JNI conversion failed`) so the prefix
/// `"invalid input byte array ("` stays in one place across the three
/// ingress failure modes [`read_request_byte_array`] produces.
///
/// Same drift-prevention pattern as `vespera_inprocess`'s
/// `BODY_STREAM_ERROR_MSG` / `HEADER_TOO_LARGE_MSG` / `invalid_request_err`
/// — a future wording change (e.g. "invalid JNI input byte array") that
/// touched only one of the three call sites would silently desync the
/// wire `400` body for one of the failure modes; centralising the prefix
/// makes that impossible.
///
/// The format string is byte-identical to the prior inlined literals,
/// so wire `400` bodies for the three failure modes are unchanged.
fn invalid_input_array_err(detail: &str) -> Vec<u8> {
    vespera_inprocess::error_wire(400, &format!("invalid input byte array ({detail})"))
}

/// Hand a wire-format response back to Java as a `byte[]`; `null` with the
/// `OutOfMemoryError` pending when it cannot be allocated, which is what Java
/// then sees.
///
/// Deliberately NOT merged with [`byte_array_or_empty`]: that helper carries
/// an extra OOM-of-OOM fallback (scrub the pending exception, hand back an
/// empty `byte[]`) which only the outer panic landing pads want.
///
/// Two raw JNI calls (`NewByteArray` + `SetByteArrayRegion`, see
/// [`raw_jni::byte_array_from_pieces`]).
fn wire_byte_array(env: LocalEnv<'_>, bytes: &[u8]) -> jbyteArray {
    pieces_byte_array(env, [bytes, &[]])
}

/// From this size on, a response body that is one frame goes into the Java
/// `byte[]` straight from where the handler left it, behind the wire header by a
/// `SetByteArrayRegion` of its own.  A smaller one is copied behind the header
/// in Rust first, so that one call moves both: up to 2 KiB that copy is cheaper
/// than the call, at this size it costs several times as much.
const APART_FROM: usize = 8 * 1024;

/// The buffered dispatch of every mode that answers with a Java `byte[]`.
fn dispatch_for_array(input: Vec<u8>) -> impl Future<Output = WireResponse> {
    vespera_inprocess::__dispatch_apart(input, APART_FROM)
}

/// [`wire_byte_array`] of a response that may be in two pieces.
///
/// A wire longer than a Java array can be (`> i32::MAX` bytes: a buffered
/// response under a `maxBufferedResponseBytes` raised past 2 GiB) is answered
/// with [`oversized_response_wire`] instead.
fn pieces_byte_array(env: LocalEnv<'_>, pieces: [&[u8]; 2]) -> jbyteArray {
    let oversized = oversized_response_wire(pieces[0].len() + pieces[1].len());
    let pieces = oversized.as_deref().map_or(pieces, |wire| [wire, &[]]);
    // SAFETY: `env` is the running native method's.  `CLEAN`: every caller
    // reaches this with no pending exception — the native method was entered
    // clean, and each JNI interaction before it (the ingress read, the stream
    // setup, the streaming callbacks, the scrub on the setup-failure paths)
    // leaves the thread clean.
    unsafe { raw_jni::byte_array_from_pieces(env.raw(), pieces) }.unwrap_or(ptr::null_mut())
}

/// The `500` wire answering a response of `len` bytes that cannot be handed
/// to Java as one `byte[]` (`len > i32::MAX`), `None` when it fits.
///
/// Only a handler's own response can be that large (every synthesized wire is
/// a few hundred bytes), so the handler ran: the wire carries
/// `"handler_ran":"true"` ([`vespera_inprocess::handler_ran_error_wire`]) and
/// the request must not be retried blindly.  Such a response belongs on a
/// streaming dispatch mode.
pub fn oversized_response_wire(len: usize) -> Option<Vec<u8>> {
    jni::sys::jsize::try_from(len).is_err().then(|| {
        vespera_inprocess::handler_ran_error_wire(
            500,
            &format!(
                "the request was executed but its {len}-byte response exceeds the largest \
                 Java byte[] (2 GiB); use a streaming dispatch mode and do not retry it blindly"
            ),
        )
    })
}

/// The final header `byte[]` of a streaming symbol whose response bytes may
/// already be in the Java `OutputStream`.  When `delivered` is set, a failed
/// allocation (typically OOM) cannot become a clean `500` any more, so it is
/// the documented mid-body abort (`VesperaStreamAbortedException`, an
/// `IOException`) with the response truncated; the pending allocation error
/// is cleared first.  Before any byte was delivered that error stays pending.
fn tail_wire_array(env: LocalEnv<'_>, bytes: &[u8], delivered: bool) -> jbyteArray {
    let array = wire_byte_array(env, bytes);
    if array.is_null() && delivered {
        env.clear_exception();
        throw_streaming_abort(env, AbortReason::BodyAborted);
    }
    array
}

/// Canonical `500` wire response for a failed streaming setup, ready to
/// return from a streaming symbol's `let ... else` arm.
///
/// `dispatchStreaming` / `dispatchFullStreaming` share the identical
/// recovery shape (scrub the pending exception, hand back a `500` wire
/// response so the Java decoder is never given `null`) INCLUDING the
/// message literal — exactly the literal-drift hazard this file already
/// engineered away for the ingress `400` via [`invalid_input_array_err`].
/// Centralising it here makes a one-sided wording change impossible.
///
/// The message is byte-identical to the prior inlined literals, so the
/// wire `500` body of both streaming symbols is unchanged.
fn streaming_setup_failed_array(env: LocalEnv<'_>) -> jbyteArray {
    env.clear_exception();
    wire_byte_array(env, &streaming_setup_failed_wire())
}

/// The `500` wire every streaming symbol answers when its JNI setup (global
/// refs, the chunk `byte[]`) fails before the dispatch starts — typically
/// heap pressure, never a Rust panic, so it carries no `panicked` flag.
pub fn streaming_setup_failed_wire() -> Vec<u8> {
    vespera_inprocess::error_wire(500, "JNI streaming setup failed")
}

/// Read a request `byte[]` into an owned buffer, centralizing the
/// ingress contract for every buffered JNI dispatch symbol:
///
/// * `Ok(bytes)` — request body read successfully.
/// * `Err(wire)` — a ready-to-deliver wire response the caller forwards
///   to Java:
///   - `400` when the array is `null`, when the JNI length query fails, or
///     when the region read fails for a reason other than memory;
///   - `413` when the length exceeds the configured cap, or when the body
///     cannot be allocated on the Rust side (the fallible reservation fails:
///     memory pressure, not a configuration limit).
///
/// No JNI failure leaves an exception pending, so
/// the caller can safely make further JNI calls to deliver `Err`.
pub fn read_request_byte_array(
    env: LocalEnv<'_>,
    request_bytes: &JByteArray<'_>,
) -> Result<Vec<u8>, Vec<u8>> {
    if request_bytes.is_null() {
        return Err(invalid_input_array_err("null"));
    }
    // One raw `GetArrayLength` (the `jni` wrapper adds a pending-exception
    // pre-check).  SAFETY: the current thread's env; `CLEAN`:
    // every caller runs this before any other JNI call of its native method
    // (or after ones that left the thread clean); the array is the non-null
    // `byte[]` local ref the JVM passed in, and `GetArrayLength` cannot throw
    // for a non-null array.
    let raw_len = unsafe { raw_jni::array_length(env.raw(), request_bytes.as_raw()) };
    // SAFETY: `raw_len` is the array's own length.
    unsafe { read_request_byte_array_sized(env, request_bytes, raw_len) }
}

/// [`read_request_byte_array`] with the array length supplied by the caller
/// (the private `VesperaBridge.dispatchBytes0` passes `wireRequest.length`,
/// saving the `GetArrayLength` call).
///
/// # Safety
///
/// When `request_bytes` is non-null, `raw_len` is exactly its length: the
/// region read is unchecked (a longer `raw_len` would leave bytes
/// uninitialised behind a thrown `ArrayIndexOutOfBoundsException`).  Same
/// `CLEAN` precondition as [`read_request_byte_array`].
pub unsafe fn read_request_byte_array_sized(
    env: LocalEnv<'_>,
    request_bytes: &JByteArray<'_>,
    raw_len: jint,
) -> Result<Vec<u8>, Vec<u8>> {
    if request_bytes.is_null() {
        return Err(invalid_input_array_err("null"));
    }
    let env_ptr = env.raw();
    let array = request_bytes.as_raw();
    // The length is trusted (see `# Safety`): a release build never asks the
    // JVM for it.  A debug build of the cdylib checks it against the array
    // itself, so a Java caller passing anything but `array.length` is caught
    // by any test run against such a build.
    // SAFETY: `env_ptr` is the current thread's env, clean by the caller's
    // contract; `array` is the non-null `byte[]` the JVM passed in.
    debug_assert_eq!(
        raw_len,
        unsafe { raw_jni::array_length(env_ptr, array) },
        "the Java caller must pass the request array's own length"
    );
    let Ok(len) = usize::try_from(raw_len) else {
        return Err(invalid_input_array_err("length query failed"));
    };
    // Ingress cap: reject an oversized request with 413 BEFORE allocating
    // the Rust-side body copy (the amplification the Java `byte[]` would
    // otherwise double).
    if let Some(err) = vespera_inprocess::check_ingress_cap(len) {
        return Err(err);
    }
    // Read straight into uninitialised capacity — no zero-fill that
    // `get_region` would immediately overwrite.  The reservation inside
    // `read_byte_array_in_bounds` is fallible, so an oversized request that
    // slipped past a loose / unlimited ingress cap reports `NoMemory` and
    // degrades to a wire `413` instead of aborting the host JVM.
    // SAFETY: as above; `len` is the array's own (immutable) length, so the
    // region `[0, len)` is in bounds and the read cannot throw.
    match unsafe { crate::jni_buf::read_byte_array_in_bounds(env_ptr, array, len) } {
        Ok(buf) => Ok(buf),
        Err(jni::errors::Error::JniCall(jni::errors::JniError::NoMemory)) => {
            // try_reserve failed before any JNI call, so there is no pending
            // exception to scrub here.
            Err(vespera_inprocess::error_wire(
                413,
                &vespera_inprocess::__request_alloc_failed_msg(len),
            ))
        }
        // Unreachable (`len` came from a `jsize`), and no JNI call was made.
        Err(_) => Err(invalid_input_array_err("JNI conversion failed")),
    }
}

/// Run a **void** JNI symbol's body under `catch_unwind` so a panic
/// anywhere in it — including the setup that runs *before* the inner
/// dispatch `catch_unwind` (byte-array ingress, global-ref promotion,
/// VM promotion, streaming-buffer checkout, future/header setup) —
/// can never unwind across the `extern "system"` boundary into the JVM.
///
/// Returns whether `body` panicked, so the caller's panic fallback (complete
/// the `CompletableFuture`, call the header consumer) runs.
pub fn guard_void_symbol(body: impl FnOnce()) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(()) => false,
        Err(payload) => {
            discard_panic_payload(payload);
            true
        }
    }
}

/// `500` wire response for a caught panic; its metadata carries
/// `"panicked":"true"` so the host can tell it from a handler `500`.
pub fn panic_wire() -> Vec<u8> {
    vespera_inprocess::panic_error_wire("panic in Rust engine")
}

/// [`panic_wire`] for a panic whose `payload` a handler chose
/// ([`discard_panic_payload`]).
pub fn caught_panic_wire(payload: Box<dyn std::any::Any + Send>) -> Vec<u8> {
    discard_panic_payload(payload);
    panic_wire()
}

/// `bytes` as a `byte[]` for a landing pad, whatever exception is pending
/// (it is cleared).  Last-resort OOM-of-OOM fallback: an empty `byte[]` signals
/// that wire framing itself was unavailable; when not even that can be
/// allocated, `null` with the `OutOfMemoryError` pending.
pub fn byte_array_or_empty(env: LocalEnv<'_>, bytes: &[u8]) -> jbyteArray {
    env.clear_exception();
    local_byte_array(env, bytes)
        // SAFETY: the current thread's env, clean (scrubbed above, and by the
        // failed allocation).
        .or_else(|| unsafe { raw_jni::new_byte_array(env.raw(), 0) })
        .unwrap_or(ptr::null_mut())
}

/// Common panic guard of every JNI symbol that returns `jbyteArray`.
///
/// `body` returns the array to hand back, or `null` with an exception pending
/// for Java to see.  A panic in it degrades to the standard
/// `byte_array_or_empty(env, &panic_wire())` answer, itself guarded, so
/// nothing ever unwinds across the `extern "system"` boundary into the JVM.
///
/// The two **non-header** streaming symbols (`dispatchStreaming`,
/// `dispatchFullStreaming`) return the response header only after the body went
/// to the Java `OutputStream`: they pass the `delivered` flag to the
/// [`LocalPush`] sink, which sets it as soon as the Java stream accepts any
/// segment of a response body chunk.  A panic before that is a clean `500`
/// panic wire (nothing was written); a panic after it would put a `500`
/// header behind a partially written body, so it throws the documented
/// [`VesperaStreamAbortedException`](support::AbortReason::Panicked)
/// (`IOException`, `panicked()`) instead — the same "mid-body failure →
/// `IOException`" contract as a body error or a failed write.  A plain
/// `Cell`: the sink runs on this thread only.  Every other symbol leaves it
/// alone.
fn guard_byte_array_symbol<'local>(
    unowned_env: &EnvUnowned<'local>,
    body: impl FnOnce(LocalEnv<'local>, &Cell<bool>) -> jbyteArray,
) -> jbyteArray {
    let env = LocalEnv::of(unowned_env);
    let delivered = Cell::new(false);
    let mut array = ptr::null_mut();
    if guard_void_symbol(|| array = body(env, &delivered)) {
        guard_void_symbol(|| {
            if delivered.get() {
                env.clear_exception();
                throw_streaming_abort(env, AbortReason::Panicked);
            } else {
                array = byte_array_or_empty(env, &panic_wire());
            }
        });
    }
    array
}

/// Whether a dispatch that ended `outcome` must throw
/// `VesperaStreamAbortedException`: only a truncation after at least one
/// byte reached Java (`delivered`).  Otherwise the header (an error wire
/// when truncated) is returned.
fn stream_aborts(outcome: vespera_inprocess::StreamOutcome, delivered: bool) -> bool {
    outcome.is_truncated() && delivered
}

#[path = "jni_impl_support.rs"]
pub mod support;
use support::{
    AbortReason, FullStreamSetup, PullToken, StreamSetup, setup_full_stream, setup_stream,
    throw_streaming_abort,
};

/// `com.devfive.vespera.bridge.VesperaBridge.dispatchBytes0(byte[], int) -> byte[]`
/// (private native behind the public Java `dispatchBytes(byte[])`, which
/// passes `wireRequest.length`: no `GetArrayLength` call here)
///
/// **Synchronous** binary wire-format JNI entry point.  Blocks the
/// calling thread until the Rust dispatch completes.  The request-array
/// read, the dispatch and the final byte-array conversion
/// (`pieces_byte_array`) all run inside `guard_byte_array_symbol`, so a panic
/// anywhere in that work degrades to a valid wire-format `500` response rather
/// than surfacing as a thrown Java exception or unwinding into the JVM.
///
/// The response body is buffered whole, so an endless `text/event-stream`
/// is never finished by this call: it is bounded only by the buffered
/// response cap (`500` once over it) and the dispatch timeout (off by
/// default). Event streams belong on `dispatchStreaming` /
/// `dispatchStreamingWithHeader`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_VesperaBridge_dispatchBytes0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    request_bytes: JByteArray<'local>,
    request_len: jint,
) -> jbyteArray {
    guard_byte_array_symbol(&unowned_env, |env, _| {
        // A thread that never streams again still releases what exited
        // streaming threads left behind (one relaxed load when empty).
        streaming_buffer::drain_graveyard();
        // SAFETY: the private Java caller passes the array's own
        // length (`wireRequest.length`).
        let input = unsafe { read_request_byte_array_sized(env, &request_bytes, request_len) };
        let response = match input {
            Ok(input) => block_on_shared_runtime(dispatch_for_array(input))
                .unwrap_or_else(|| runtime_unavailable_wire().into()),
            Err(err_wire) => err_wire.into(),
        };
        pieces_byte_array(env, response.pieces())
    })
}

#[path = "jni_impl_direct.rs"]
mod direct;

// Poll-first dispatch behind the bridge's virtual-thread `ParkingDispatch`.
#[path = "jni_impl_park.rs"]
mod park;
pub use direct::stash as direct_stash;

// `AsyncDispatch.{dispatch0,cancel0}` (behind `VesperaBridge.dispatchAsync`)
// and the exactly-once `AsyncCompletion` the poll-first path reuses.
#[path = "jni_impl_async.rs"]
mod async_dispatch;

// WebSockets: the natives of `WebSocketTunnel`.
#[cfg(feature = "ws")]
#[path = "jni_impl_ws.rs"]
mod ws;
pub use async_dispatch::ASYNC_CANCELLED_MSG;
use async_dispatch::AsyncCompletion;

/// `com.devfive.vespera.bridge.VesperaBridge.dispatchStreaming(byte[], OutputStream) -> byte[]`
///
/// **Streaming** JNI entry point.  Drives the dispatch
/// synchronously like [`Java_...dispatchBytes`], but emits the
/// response body chunk-by-chunk by calling `outputStream.write(byte[])`
/// for each chunk axum produces — no full-body materialisation on
/// either the Rust or JVM side.
///
/// Returns the wire-format **header only** (`[u32 BE header_len |
/// header JSON]`) — the body is delivered through the
/// `OutputStream` argument while the dispatch is in flight. The header is
/// returned only when the call returns, i.e. **after** the whole body has been
/// written, so it cannot commit the HTTP status or response headers before the
/// first body byte. To commit status and headers first, use
/// `dispatchStreamingWithHeader` (its header callback fires before the first
/// body chunk).
///
/// Failure modes: a **pre-streaming** failure (malformed wire, version
/// mismatch, no app registered, a `504` deadline before the header, or a
/// body error before the first chunk) produces a regular `error_wire(...)`
/// header return and the `OutputStream` is **not** written to.  `422`
/// validation errors are hoisted into the returned header like every other
/// mode.  A failure **after** at least one chunk was written (body-stream
/// error, the `OutputStream` throwing, or a Rust panic — then
/// `panicked()`) throws `VesperaStreamAbortedException` (an
/// `IOException`) instead of returning a header: the bytes
/// already written are truncated and the caller must abort its transport.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_VesperaBridge_dispatchStreaming<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    request_bytes: JByteArray<'local>,
    output_stream: JObject<'local>,
) -> jbyteArray {
    guard_byte_array_symbol(&unowned_env, |env, delivered| {
        if output_stream.is_null() {
            return wire_byte_array(
                env,
                &vespera_inprocess::error_wire(400, "outputStream must not be null"),
            );
        }
        let input = match read_request_byte_array(env, &request_bytes) {
            Ok(buf) => buf,
            Err(err) => return wire_byte_array(env, &err),
        };

        // Check out the per-thread push chunk buffer (no global ref:
        // the sink runs on this thread with the local `output_stream`
        // ref, see `LocalPush`).  On ANY setup failure (rare,
        // OOM-driven) return a `500` wire response so the Java decoder
        // is never handed `null` ("every failure is a valid wire
        // response").
        let Ok(StreamSetup { push, methods }) = setup_stream(env, &output_stream) else {
            return streaming_setup_failed_array(env);
        };

        let mut sink = LocalPush::new(
            env,
            &output_stream,
            push.array,
            push.len,
            methods,
            Some(delivered),
        );
        // This variant emits no flush hints: every call carries body
        // bytes.
        let mut on_chunk = |chunk: &[u8]| sink.push(chunk);
        let dispatched =
            block_on_shared_runtime(vespera_inprocess::dispatch_streaming_with_outcome_async(
                input,
                &mut on_chunk as DynChunk<'_>,
            ));
        release_push_lease(push.lease, sink.finish());
        match dispatched {
            None => wire_byte_array(env, &runtime_unavailable_wire()),
            // The header is the `5xx` error wire when the stream was
            // truncated, so a truncation before any byte reached Java
            // returns it like every other pre-stream failure.
            Some((_, outcome)) if stream_aborts(outcome, delivered.get()) => {
                throw_streaming_abort(env, AbortReason::BodyAborted);
                ptr::null_mut()
            }
            Some((header_bytes, _)) => tail_wire_array(env, &header_bytes, delivered.get()),
        }
    })
}

/// `com.devfive.vespera.bridge.VesperaBridge.dispatchFullStreaming(byte[], InputStream, OutputStream) -> byte[]`
///
/// **Bidirectional streaming** JNI entry point.  Reads the request
/// body chunk-by-chunk from `inputStream.read(byte[])` and emits
/// response body chunks via `outputStream.write(byte[])` — neither
/// side ever materialises the full body in memory, so 1 GiB
/// uploads with 1 GiB downloads run in O(chunk_size) RAM.
///
/// Returns the wire-format **header only** (`[u32 BE header_len |
/// header JSON]`); the response body was delivered through
/// `outputStream`.
///
/// Wire envelope contract:
/// - `headerBytes` is a wire-format request **without a body**
///   (just the 4-byte length prefix + JSON header).  Send the
///   request body via `inputStream`, not embedded in this buffer.
/// - `inputStream.read(byte[])` semantics: returns `-1` on EOF,
///   `0` for an empty read (retried), or `>0` for the
///   number of bytes read into the supplied buffer.  An unbroken run of
///   `0` results lasting 10 s ends the request body as a failed upload
///   (the stalled-stream abort, surfacing as the failure described below);
///   a read that is still blocked, or that keeps returning data, is never
///   timed out.
///
/// Failure modes mirror [`Java_...dispatchStreaming`]: malformed
/// wire / unknown version / no app / Rust panic / a failure before the first
/// response chunk produce a normal `error_wire(...)` response in the returned
/// bytes; a failure (incl. a panic) after response bytes were written to
/// `outputStream` throws `VesperaStreamAbortedException` (`IOException`,
/// truncated response).  `outputStream` is only written to, never flushed
/// mid-response (the header comes back only when this call returns).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_VesperaBridge_dispatchFullStreaming<
    'local,
>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    header_bytes: JByteArray<'local>,
    input_stream: JObject<'local>,
    output_stream: JObject<'local>,
) -> jbyteArray {
    guard_byte_array_symbol(&unowned_env, |env, delivered| {
        if input_stream.is_null() || output_stream.is_null() {
            return wire_byte_array(
                env,
                &vespera_inprocess::error_wire(
                    400,
                    "inputStream and outputStream must not be null",
                ),
            );
        }
        // Read the header byte[] through the shared ingress contract
        // (length cap honoured) rather than a raw `convert_byte_array`, so an
        // oversized header byte[] is rejected before a full Rust-side copy —
        // parity with the buffered dispatch symbols.
        let header_input = match read_request_byte_array(env, &header_bytes) {
            Ok(buf) => buf,
            Err(err) => return wire_byte_array(env, &err),
        };

        // Promote the input ref (the only one the off-thread pull
        // needs) and check out both per-thread chunk
        // buffers (the pull one sized from the request's
        // `Content-Length`).  On ANY setup failure (rare, OOM-driven)
        // return a `500` wire response so the decoder is never handed
        // `null`.  A half-acquired buffer pair cannot leak a lease (see
        // `setup_full_stream` / `checkout_pull_push_buffers`).
        let pull_wanted = pull_buffer_len(&header_input, streaming_chunk_size());
        let Ok(FullStreamSetup {
            input_global,
            buffers,
            methods,
        }) = setup_full_stream(env, &input_stream, &output_stream, pull_wanted)
        else {
            return streaming_setup_failed_array(env);
        };
        let PullPushBuffers {
            pull,
            pull_wanted,
            push,
        } = buffers;

        // Pull request body chunks from Java InputStream on a tokio
        // blocking thread.  The liveness token tells whether the
        // producer was DETACHED (bounded join) while still parked in
        // `InputStream.read`, in which case the pull array stays in
        // flight and its lease must not be reused.
        let pull_token = PullToken::new(&pull.array);
        let pull_fn = make_pull_closure(input_global, pull.array, pull.len, methods);
        let mut sink = LocalPush::new(
            env,
            &output_stream,
            push.array,
            push.len,
            methods,
            Some(delivered),
        );
        let input_stream_raw = input_stream.as_raw();
        // The `byte[]` to return, or the header it could not be
        // allocated for.
        let mut header = Err(Vec::new());
        // Push response body chunks to Java OutputStream on the thread
        // driving the dispatch.  The header-first dispatcher also
        // sends EMPTY flush hints; this variant returns its header
        // only afterwards, so a hint is dropped: flushing the caller's
        // stream (a servlet response) would commit it before the
        // status is applied, and a hint is no body byte — a failure
        // after it is still a clean error response.
        let mut on_chunk = |chunk: &[u8]| {
            if chunk.is_empty() {
                return std::ops::ControlFlow::Continue(());
            }
            sink.push(chunk)
        };
        let mut on_header = |h: &[u8]| {
            header = local_byte_array(env, h).ok_or_else(|| h.to_vec());
        };
        let outcome = block_on_shared_runtime(
            vespera_inprocess::dispatch_bidirectional_streaming_with_header_closing(
                header_input,
                pull_fn,
                &mut on_chunk as DynChunk<'_>,
                &mut on_header as DynHeader<'_>,
                // Close the InputStream once the response is fully
                // streamed, so a producer parked in a blocking read is
                // unblocked and the dispatch cannot hang on a stuck
                // upload that never reaches EOF.  A non-`Send`
                // `FnOnce` run by the root future on this thread: it
                // uses this native frame's local `input_stream` ref.
                close_on_finish(env, input_stream_raw, methods),
            ),
        );
        release_pull_lease(pull.lease, pull_wanted, pull_token.producer_dropped());
        release_push_lease(push.lease, sink.finish());
        match outcome {
            None => wire_byte_array(env, &runtime_unavailable_wire()),
            Some(vespera_inprocess::StreamOutcome::Complete) => {
                header.unwrap_or_else(|header| tail_wire_array(env, &header, delivered.get()))
            }
            // Failed before any response byte reached Java: a clean
            // error response is still possible.
            Some(failed) if !delivered.get() => wire_byte_array(env, &failed.error_wire()),
            Some(_) => {
                throw_streaming_abort(env, AbortReason::BodyAborted);
                ptr::null_mut()
            }
        }
    })
}

#[cfg(test)]
#[path = "jni_impl_runtime_config_tests.rs"]
mod runtime_config_tests;

#[cfg(test)]
#[path = "jni_impl_streaming_abort_tests.rs"]
mod streaming_abort_tests;

#[cfg(test)]
#[path = "jni_impl_shared_runtime_tests.rs"]
mod shared_runtime_tests;

#[cfg(test)]
#[path = "jni_impl_shutdown_tests.rs"]
mod shutdown_tests;

#[cfg(test)]
#[path = "jni_impl_protocol_tests.rs"]
mod protocol_tests;
