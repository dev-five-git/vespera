//! Helper functions + setup routines extracted from jni_impl.rs to keep that
//! file within the project's 1000-line source cap.  Pure code move — no logic
//! change.  Items are `pub` only so the Java_... symbols in [crate::jni_impl]
//! can use them: the module is mounted as `pub mod support` inside the
//! crate-private `jni_impl`, so nothing outside the crate can name them.

use std::cell::Cell;
use std::sync::{
    Arc,
    atomic::{Ordering, fence},
};

use jni::objects::{Global, JObject};
use jni::strings::JNIStr;

use super::streaming_buffer::{
    CheckedOutBuffer, MIN_STREAMING_BUFFER_BYTES, PullPushBuffers, StreamingBufferRole,
    checkout_pull_push_buffers, checkout_streaming_chunk_buffer,
};
use crate::streaming_closures::{MethodCache, method_cache};

/// Exception class thrown when a streaming dispatch aborts the Java
/// transport: `com.devfive.vespera.bridge.VesperaStreamAbortedException`
/// (an `IOException`), whose `panicked()` tells a Rust panic apart from a
/// body error / sink stop, so the proxy can answer a still-uncommitted
/// response with its own `500` (flagged panicked) instead of leaving the
/// status to the servlet container's error page.
pub const STREAM_ABORTED_CLASS: &JNIStr =
    jni::jni_str!("com/devfive/vespera/bridge/VesperaStreamAbortedException");

/// Why a streaming dispatch aborts the Java transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    /// The header consumer threw: the header was not (fully) applied.
    HeaderCallbackFailed,
    /// The header consumer threw AND a Rust panic then unwound out of the
    /// dispatch: the header-failed message, with the panic bit carried to Java.
    HeaderCallbackFailedAndPanicked,
    /// The response body errored or the chunk sink stopped after the header.
    BodyAborted,
    /// A Rust panic unwound out of the dispatch after the header was delivered.
    Panicked,
}

impl AbortReason {
    /// The reason for a dispatch whose header consumer threw (`header_failed`)
    /// and / or that panicked after the header was delivered (`panicked`).  A
    /// failed header callback keeps its message, but a panic on the same
    /// dispatch is still reported (Java's `panicked()` must not be lost).
    #[must_use]
    pub const fn from_flags(header_failed: bool, panicked: bool) -> Self {
        match (header_failed, panicked) {
            (true, true) => Self::HeaderCallbackFailedAndPanicked,
            (true, false) => Self::HeaderCallbackFailed,
            (false, true) => Self::Panicked,
            (false, false) => Self::BodyAborted,
        }
    }

    /// The exception message.  The [`Self::Panicked`] text and the
    /// [`Self::HeaderCallbackFailedAndPanicked`] text are matched verbatim by
    /// `VesperaStreamAbortedException` on the Java side (`PANIC_MESSAGE`,
    /// `HEADER_CALLBACK_PANIC_MESSAGE`) — keep them in sync.
    #[must_use]
    pub fn message(self) -> &'static JNIStr {
        match self {
            Self::HeaderCallbackFailed => {
                jni::jni_str!("vespera: response header callback failed before body streaming")
            }
            Self::HeaderCallbackFailedAndPanicked => {
                jni::jni_str!(
                    "vespera: response header callback failed before body streaming, and the Rust engine panicked"
                )
            }
            Self::BodyAborted => {
                jni::jni_str!(
                    "vespera: response body stream aborted after the header was committed"
                )
            }
            Self::Panicked => {
                jni::jni_str!(
                    "vespera: panic in Rust engine after the response header was produced"
                )
            }
        }
    }
}

/// Throw the abort exception for `reason`.  Falls back to a plain
/// `java.io.IOException` (same message) when the typed class cannot be
/// resolved — a bridge JAR older than this cdylib, or a native image whose
/// JNI metadata does not register it — so the abort is never lost.
pub fn throw_streaming_abort(env: &mut jni::Env<'_>, reason: AbortReason) {
    let result = env.throw_new(STREAM_ABORTED_CLASS, reason.message());
    if !typed_throw_succeeded(&result, env.exception_check()) {
        env.exception_clear();
        let _ = env.throw_new(jni::jni_str!("java/io/IOException"), reason.message());
    }
}

/// Whether `Env::throw_new` left the requested exception pending.
///
/// jni 0.22 reports a SUCCESSFUL `ThrowNew` as `Err(Error::JavaException)`
/// (the "an exception is now pending" signal meant for `?` propagation) —
/// never `Ok`.  Treating any `Err` as a failure cleared the freshly thrown
/// typed exception and replaced it with the plain `IOException` fallback on
/// every call.  A lookup / constructor failure surfaces as another error
/// variant (or leaves nothing pending).
#[must_use]
pub const fn typed_throw_succeeded(result: &jni::errors::Result<()>, pending: bool) -> bool {
    pending && matches!(result, Err(jni::errors::Error::JavaException))
}

/// Liveness token for a request-pull closure handed to the bidirectional
/// dispatch.  The dispatch may DETACH a producer still parked in
/// `InputStream.read` (bounded join), so after it returns the caller asks
/// [`PullToken::producer_dropped`] before reusing the pooled pull array.
pub struct PullToken(Arc<()>);

impl PullToken {
    /// `true` once the wrapped pull closure has been dropped — the producer
    /// finished (or never started) and no Java array is in flight.
    #[must_use]
    pub fn producer_dropped(&self) -> bool {
        // `Arc::strong_count` loads with `Relaxed`, so reading `1` does not by
        // itself order the producer's last writes into the pooled array (done
        // before its closure dropped with a `Release` decrement) before the
        // caller's reuse. The `Acquire` fence pairs with that decrement.
        let dropped = Arc::strong_count(&self.0) == 1;
        if dropped {
            fence(Ordering::Acquire);
        }
        dropped
    }
}

/// A pull closure bundled with its liveness token.  Called through a
/// `&mut self` method so the wrapping closure captures the WHOLE struct
/// (edition-2021 disjoint capture would otherwise capture only `pull` and
/// drop the token early).
struct TrackedPull<P> {
    pull: P,
    _token: Arc<()>,
}

impl<P: FnMut() -> T, T> TrackedPull<P> {
    fn next(&mut self) -> T {
        (self.pull)()
    }
}

/// Wrap `pull` so it carries a [`PullToken`] reference for its lifetime.
pub fn track_pull<P, T>(pull: P) -> (impl FnMut() -> T + Send + 'static, PullToken)
where
    P: FnMut() -> T + Send + 'static,
{
    let token = Arc::new(());
    let mut tracked = TrackedPull {
        pull,
        _token: Arc::clone(&token),
    };
    (move || tracked.next(), PullToken(token))
}

/// Gate of the header-first push sinks: once the header callback failed, no
/// body chunk is written.  `header_failed` is a caller-thread `Cell` (see
/// `StreamingFlags`): the header callback that sets it and the sink that
/// reads it both run on the Java caller thread.
pub fn push_unless_header_failed(
    header_failed: &Cell<bool>,
    push: &mut impl FnMut(&[u8]) -> std::ops::ControlFlow<()>,
    chunk: &[u8],
) -> std::ops::ControlFlow<()> {
    if header_failed.get() {
        std::ops::ControlFlow::Break(())
    } else {
        push(chunk)
    }
}

/// The abort reason for a header callback that threw while `wire` was being
/// delivered.  Delivering the panic wire (the fallback of a panicked dispatch)
/// keeps the panic bit, so Java's `panicked()` is not lost behind the plain
/// header-failure message.
pub fn header_failure_reason(wire: &[u8]) -> AbortReason {
    AbortReason::from_flags(true, wire == crate::jni_impl::panic_wire().as_slice())
}

/// Whether the panic-path fallback header (a one-shot `500`) should be delivered
/// after a Rust panic unwound out of a streaming-with-header dispatch.
///
/// It fires ONLY when the header consumer was never invoked: `header_sent`
/// records a SUCCESSFUL invocation and `header_failed` records one that THREW —
/// either flag means "already invoked once", so a later panic must NOT re-enter
/// the consumer.  Re-entry would break the documented "header consumer invoked
/// exactly once on every code path" contract and re-deliver to a consumer that
/// may already be in a failed / partially-committed state.  Only a panic that
/// unwound BEFORE the callback was ever reached (both flags false) earns the
/// fallback, so the Java caller is never left without a header.
///
/// (The prior inline guard tested `!header_sent` alone, which double-invoked the
/// consumer in the rare "callback threw, then the dispatch future panicked"
/// edge; this predicate closes that gap and is unit-tested in
/// `jni_impl_streaming_abort_tests.rs`.)
pub fn should_fire_fallback_header(header_sent: bool, header_failed: bool) -> bool {
    !header_sent && !header_failed
}

/// What the panic landing-pad of a streaming-with-header dispatch must do after
/// a Rust panic unwound out of the dispatch future, given whether the response
/// header was already delivered.
///
/// Mirror image of the SUCCESS branch's truncation handling: that branch throws
/// [`throw_streaming_abort`] when the body errors or the sink stops *after* the
/// header was committed (`failed_header || BodyError | SinkStopped`).  A panic
/// after a committed header is the SAME failure shape — the body is truncated
/// past a header the host already wrote — so it must abort the transport too,
/// not return cleanly over a short body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicHeaderAction {
    /// The header consumer was never invoked (`!header_sent && !header_failed`):
    /// deliver the one-shot `500` fallback header so the Java caller is never
    /// left without a header.
    FireFallbackHeader,
    /// The header was already committed (or its delivery threw): a panic now
    /// truncates the body past a committed header, so throw `IOException` to
    /// abort the response — symmetric with the body-error / sink-stop abort on
    /// the success branch.
    ThrowAbort,
}

/// Decide the panic-branch action from the two header flags.  Splitting it out
/// (like [`should_fire_fallback_header`], which it reuses) keeps the decision
/// unit-testable without a live JVM — see `jni_impl_streaming_abort_tests.rs`.
pub fn panic_post_header_action(header_sent: bool, header_failed: bool) -> PanicHeaderAction {
    if should_fire_fallback_header(header_sent, header_failed) {
        PanicHeaderAction::FireFallbackHeader
    } else {
        PanicHeaderAction::ThrowAbort
    }
}

/// What a response-streaming dispatch needs from its setup: the checked-out
/// push array and the method cache.  No global refs: the push sink runs on
/// the caller thread with the caller's local `OutputStream` ref (see
/// `crate::streaming_closures::LocalPush`).
pub struct StreamSetup {
    pub push: CheckedOutBuffer,
    pub methods: Option<&'static MethodCache>,
}

/// Check the header consumer and output stream and set up the push side for
/// [`Java_..._dispatchStreamingWithHeader`] / `DirectStash.stream0`.  Split
/// out so the dispatcher handles a (rare, OOM-driven) setup failure with a
/// `let ... else` that fires the header consumer exactly once, instead of a
/// silently-ignored `?` that would leave the Java caller hanging.
///
/// BOTH null checks stay here and in this order, so the
/// `NullPtr("header_consumer")` / `NullPtr("output_stream")` error identity
/// and precedence are unchanged.  The header consumer is NOT promoted to a
/// global ref any more: the header callback runs on the caller thread and
/// uses the caller's local ref.
pub fn setup_stream_with_header(
    env: &mut jni::Env<'_>,
    header_consumer: &JObject<'_>,
    output_stream: &JObject<'_>,
) -> jni::errors::Result<StreamSetup> {
    if header_consumer.is_null() {
        return Err(jni::errors::Error::NullPtr("header_consumer"));
    }
    setup_stream(env, output_stream)
}

/// What a bidirectional streaming dispatch needs from its setup.  Only the
/// request pull runs off the caller thread (`spawn_blocking`), so only the
/// `InputStream` is promoted to a global ref (plus the `JavaVM` for the
/// pull's `GetEnv`); the push sink, header callback and post-response close
/// use the caller's local refs.
pub struct FullStreamSetup {
    pub input_global: Global<JObject<'static>>,
    pub jvm: jni::JavaVM,
    pub buffers: PullPushBuffers,
    pub methods: Option<&'static MethodCache>,
}

/// [`setup_full_stream`] behind a header-consumer null check, for
/// [`Java_..._dispatchFullStreamingWithHeader`].  All three null checks stay
/// in this order, so the `NullPtr("header_consumer")` /
/// `NullPtr("input_stream")` / `NullPtr("output_stream")` error identity and
/// precedence are unchanged.
pub fn setup_full_stream_with_header(
    env: &mut jni::Env<'_>,
    header_consumer: &JObject<'_>,
    input_stream: &JObject<'_>,
    output_stream: &JObject<'_>,
    pull_wanted: usize,
) -> jni::errors::Result<FullStreamSetup> {
    if header_consumer.is_null() {
        return Err(jni::errors::Error::NullPtr("header_consumer"));
    }
    setup_full_stream(env, input_stream, output_stream, pull_wanted)
}

/// Check the output stream, resolve the method cache and check out the push
/// array for [`Java_..._dispatchStreaming`].  Split out so the dispatcher can
/// handle a (rare, OOM-driven) setup failure with a `let ... else` that
/// returns a `500` wire response, keeping the "every failure is a valid wire
/// response" contract.  The buffer checkout is the only fallible JNI step.
pub fn setup_stream(
    env: &mut jni::Env<'_>,
    output_stream: &JObject<'_>,
) -> jni::errors::Result<StreamSetup> {
    if output_stream.is_null() {
        return Err(jni::errors::Error::NullPtr("output_stream"));
    }
    let methods = method_cache(env);
    let push = checkout_streaming_chunk_buffer(
        env,
        StreamingBufferRole::Push,
        MIN_STREAMING_BUFFER_BYTES,
    )?;
    Ok(StreamSetup { push, methods })
}

/// Promote the input stream and check out both chunk buffers (the pull one
/// sized `pull_wanted`, see `streaming_buffer::pull_buffer_len`) for
/// [`Java_..._dispatchFullStreaming`].  Split out so a setup failure returns
/// a `500` wire response instead of a silently-ignored `?` (see
/// [`setup_stream`]).  `checkout_pull_push_buffers` releases the pull lease
/// for us if the push checkout fails, and no lease is held if an earlier
/// ref/VM promotion fails (the checkout is last).
pub fn setup_full_stream(
    env: &mut jni::Env<'_>,
    input_stream: &JObject<'_>,
    output_stream: &JObject<'_>,
    pull_wanted: usize,
) -> jni::errors::Result<FullStreamSetup> {
    if input_stream.is_null() {
        return Err(jni::errors::Error::NullPtr("input_stream"));
    }
    if output_stream.is_null() {
        return Err(jni::errors::Error::NullPtr("output_stream"));
    }
    let input_global: Global<JObject<'static>> = env.new_global_ref(input_stream)?;
    let jvm = env.get_java_vm()?;
    let methods = method_cache(env);
    let buffers = checkout_pull_push_buffers(env, pull_wanted)?;
    Ok(FullStreamSetup {
        input_global,
        jvm,
        buffers,
        methods,
    })
}
