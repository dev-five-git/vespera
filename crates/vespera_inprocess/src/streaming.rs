//! Streaming dispatch variants: response streaming, header-callback
//! streaming, and bidirectional (request + response) streaming.

use std::ops::ControlFlow;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use axum::body::Body;
use http_body_util::BodyExt;

use crate::bounded::{Deadline, Prefetched422, prefetch_422_body, timeout_wire};
use crate::dispatch::{cap_and_split, parse_validate_resolve, path_bytes_for_owned};
use crate::internal::{BODY_STREAM_ERROR_MSG, dispatch_and_split};
use crate::wire::{
    WIRE_HEADER_RESERVE, build_wire_header_bytes, build_wire_header_bytes_hoisting, error_wire,
    split_wire_borrowed, split_wire_request,
};

mod frame_batch;
use frame_batch::{FrameBatch, poll_frame_now};
mod inline_pull;
use inline_pull::InlineState;
mod outcome;
pub use outcome::StreamOutcome;
mod empty_pull;
mod producer;
pub use producer::REQUEST_PRODUCER_JOIN_GRACE;
use producer::{ChannelBody, RequestProducerHandle, RequestSourceCloser, join_request_producer};

/// Outcome of one request-body pull on the bidirectional streaming
/// path (the `pull_chunk` callback).
///
/// `Data(empty)` means "nothing right now, keep the stream open" — it
/// is skipped, not treated as EOF.  While the source keeps answering
/// empty the producer backs off (a short spin, then sleeps that grow up
/// to 10 ms); the request body is aborted only after the source has been
/// silent for 10 s of that back-off (the clock starts after the spin phase).  [`RequestChunk::Error`] terminates
/// the request body with a [`StreamAbort`] so axum and the handler see
/// a failed body rather than a clean EOF — a truncated upload (e.g. the
/// source `InputStream` threw mid-stream) is never silently accepted as
/// complete.
pub enum RequestChunk {
    /// A request body chunk (an empty vec is a "keep open" signal, see above).
    Data(Vec<u8>),
    /// Clean end of the request body.
    End,
    /// The producer failed; the request body errors out instead of
    /// ending cleanly.  The handler sees a body error, not the host's
    /// exception: an axum body extractor (`Bytes`, `Json`, …) answers `400`
    /// for it like any unreadable body.  The status belongs to the extractor
    /// (axum's `FailedToBufferBody`), so a handler that wants another status
    /// must read the body itself.  Known limit, kept as is.
    Error,
}

/// Error yielded by the request body when the producer reports
/// [`RequestChunk::Error`].  Surfaced to axum so a truncated upload is
/// not mistaken for a complete one.
#[derive(Debug)]
pub struct StreamAbort;

impl std::fmt::Display for StreamAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request body stream aborted by producer")
    }
}

impl std::error::Error for StreamAbort {}

/// **Streaming** sibling of [`crate::dispatch_from_bytes_async`].
///
/// Drives the dispatch end-to-end like the non-streaming variant but
/// emits the response body **chunk-by-chunk via `on_chunk`** instead
/// of materialising it in a single `Vec<u8>`.  Returns the wire-format
/// header bytes only (`[u32 BE header_len | header JSON]`) — the body
/// is delivered through the callback while the dispatch is in flight,
/// so a 1 GiB response is never resident in memory.
///
/// # Header ordering (important)
///
/// The returned header bytes become available only **after** the body has
/// been fully drained through `on_chunk`: the status + headers are read off
/// the response after its body stream completes.  This variant therefore
/// suits sinks that buffer the body, or callers that can backfill the
/// status/headers afterwards (the JNI `dispatchStreaming` bridge returns the
/// header to Java only once the native call returns).  Callers that must
/// commit the response status/headers **before** the first body byte — e.g.
/// a Spring `HttpServletResponse` controller streaming straight to the
/// client — MUST instead use [`dispatch_streaming_with_header_async`], which
/// fires a dedicated header callback before any `on_chunk` invocation.
///
/// `on_chunk` is invoked one or more times in arrival order; the
/// borrowed slice is valid only for the duration of each call and the
/// callback should treat it as ephemeral (e.g. write it to an
/// `OutputStream`, accumulate it on disk, …).
///
/// Failure modes are identical to [`crate::dispatch_from_bytes_async`] —
/// returns a valid wire-format error response (header + body) when
/// the wire input is malformed, the version is wrong, no app is
/// registered, or the handler reports a pre-dispatch error.  In the
/// error path the body is included inside the returned bytes (not
/// streamed via `on_chunk`) because the error message is small.
///
/// `on_chunk` is NOT called if the response body is empty.
///
/// `422` responses hoist `validation_errors` into the returned header
/// exactly like the buffered path (a small 422 body is prefetched first;
/// an oversized one is streamed unhoisted).
///
/// A failure **after** body bytes were already delivered through
/// `on_chunk` (body error or sink stop) returns a complete `5xx` error
/// response (length-prefixed header, then a short plain-text body) — the
/// delivered body is truncated.  [`crate::dispatch_timeout`] bounds only the
/// time to the response header here (an expired deadline answers `504`
/// before any body byte); once the header is committed the body drains
/// without a total deadline.  Callers that must distinguish "clean error response"
/// from "truncated body" (e.g. to abort the transport) should use
/// [`dispatch_streaming_with_outcome_async`].
pub async fn dispatch_streaming_async<F>(input: Vec<u8>, on_chunk: F) -> Vec<u8>
where
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    dispatch_streaming_with_outcome_async(input, on_chunk)
        .await
        .0
}

/// [`dispatch_streaming_async`] that also reports whether the delivered
/// body was truncated.
///
/// Returns `(header_bytes, outcome)`:
///
/// * [`StreamOutcome::Complete`] — `header_bytes` is authoritative: either
///   the success header (body fully delivered via `on_chunk`) or a complete
///   error response delivered **before** any `on_chunk` call (pre-dispatch
///   failure, `413`, `504` before the header, a body error before the
///   first chunk, …).
/// * [`StreamOutcome::BodyError`] / [`StreamOutcome::SinkStopped`] — the
///   failure happened AFTER at least one
///   `on_chunk` call: the delivered body is truncated and the host must
///   abort its transport.  `header_bytes` is then a complete `5xx` error
///   response (the wire header, then a short plain-text body); read the
///   header by its length prefix.
pub async fn dispatch_streaming_with_outcome_async<F>(
    input: Vec<u8>,
    on_chunk: F,
) -> (Vec<u8>, StreamOutcome)
where
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    // The bodies of the `traced!` entry points live in plain `async fn`s (not
    // inside the macro's tokens): code inside macro arguments loses its
    // match-arm line mapping under LLVM coverage.
    traced!("streaming", {
        streaming_with_outcome_body(input, on_chunk).await
    })
}

async fn streaming_with_outcome_body<F>(input: Vec<u8>, mut on_chunk: F) -> (Vec<u8>, StreamOutcome)
where
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    let mut deadline = Deadline::start();
    // Response streaming still buffers the full REQUEST in memory
    // (`input` is a complete `Vec`), so it gets the same ingress cap as
    // the buffered entry points.  Only *bidirectional* streaming, which
    // pulls the request body chunk-by-chunk, is exempt.
    let (header_bytes, body_bytes) = match cap_and_split(input) {
        Ok(parts) => parts,
        Err(wire) => return (wire, StreamOutcome::Complete),
    };
    let (header, router) = match parse_validate_resolve(&header_bytes) {
        Ok(parts) => parts,
        Err(wire) => return (wire, StreamOutcome::Complete),
    };
    let default_json_when_absent = !body_bytes.is_empty();
    let dispatched = deadline
        .run(pin!(dispatch_and_split(
            router,
            &header.method,
            &header.path,
            &header.query,
            // Owned wire path: the URI shares the path bytes of
            // `header_bytes` (no `Uri::try_from(&str)` copy), and plain-value
            // `HeaderValue`s are constructed zero-copy from them too.
            path_bytes_for_owned(&header_bytes, &header),
            header.iter_str_pairs(),
            Some(&header_bytes),
            Body::from(body_bytes),
            default_json_when_absent,
            header.connection_info(),
        )))
        .await;
    let (status, headers, metadata, body) = match dispatched {
        None => return (timeout_wire(), StreamOutcome::Complete),
        Some(Err((status, msg))) => return (error_wire(status, &msg), StreamOutcome::Complete),
        Some(Ok(parts)) => parts,
    };

    // Reuse the header-first tail with a capturing header sink: the header
    // (with 422 hoisting) is produced once, and a counting chunk sink tells
    // a pre-chunk failure (clean error response) from a truncation.
    let mut captured: Vec<u8> = Vec::new();
    let mut delivered = false;
    let outcome = reported(
        emit_header_then_stream_body(
            status,
            headers,
            metadata,
            body,
            &mut deadline,
            &mut |h: &[u8]| captured.extend_from_slice(h),
            &mut |chunk: &[u8]| {
                delivered = true;
                on_chunk(chunk)
            },
            Delivery::Captured,
        )
        .await,
    );
    match outcome {
        StreamOutcome::Complete => (captured, StreamOutcome::Complete),
        failed => (
            failed.error_wire(),
            if delivered {
                failed
            } else {
                StreamOutcome::Complete
            },
        ),
    }
}

/// Report a streaming outcome inside the current dispatch span (feature
/// `tracing`; see `obs::stream_outcome`) and hand it back.
fn reported(outcome: StreamOutcome) -> StreamOutcome {
    #[cfg(feature = "tracing")]
    crate::obs::stream_outcome(outcome);
    outcome
}

/// Shared tail of every streaming variant ([`dispatch_streaming_with_header_async`],
/// [`dispatch_streaming_with_outcome_async`] and `bidirectional_streaming_inner`):
/// emit the wire-format response header via `on_header`, then deliver the
/// response body via `on_chunk`.
///
/// On the **422 path** the (small, framework-generated) validation body is
/// prefetched up front — whole frames until the running total exceeds
/// `MAX_HOIST_BODY_BYTES` (overshooting by at most one frame) — so its
/// errors are hoisted into the wire header, the same contract the buffered
/// [`crate::wire::to_wire_bytes`] path upholds, so a Java/FFI decoder reads
/// validation failures from the header in EVERY dispatch mode.  The body is
/// still delivered verbatim via `on_chunk`.  Because the prefetch runs
/// *before* the header is committed, a body error (or an expired deadline)
/// there cleanly becomes a `500` (`504`) error response with nothing
/// truncated (delivered as [`Delivery`] selects).  An oversized 422 skips the
/// hoist and streams like any other status (the already-read prefix first).
///
/// Every other status: a hoist-free header followed by frame-by-frame body
/// streaming (so a 1 GiB response is never resident), with a post-commit
/// body error / sink stop surfaced via the returned [`StreamOutcome`].
///
/// `deadline` bounds only the time to the header (the 422 prefetch above);
/// once the header is committed the body drains without a total deadline.
///
/// Frames that are already available are coalesced (up to the streaming
/// chunk size) into one `on_chunk` call; the batch is delivered as soon as
/// the body would wait.  With `flush_hints` (the header-first variants,
/// whose host has already committed the status) an **empty** `on_chunk`
/// call follows whenever the body is about to wait and something was
/// delivered since the last hint: the host should flush its output buffer
/// then, so incremental responses (SSE) are not held back.
#[expect(
    clippy::too_many_arguments,
    reason = "shared tail of four public streaming entry points; each argument is a distinct \
              per-dispatch input"
)]
async fn emit_header_then_stream_body<H, F>(
    status: u16,
    headers: http::HeaderMap,
    metadata: crate::envelope::ResponseMetadata,
    mut body: Body,
    deadline: &mut Deadline,
    on_header: &mut H,
    on_chunk: &mut F,
    delivery: Delivery,
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    if status == 422 {
        let prefetched = deadline.run(pin!(prefetch_422_body(body))).await;
        match finish_prefetched_422(
            prefetched, &headers, &metadata, delivery, on_header, on_chunk,
        ) {
            Ok(rest) => body = rest,
            Err(outcome) => return outcome,
        }
    }

    on_header(&build_wire_header_bytes(status, &headers, &metadata));
    // The header is committed: the dispatch deadline bounds only the time to
    // the first header, never the body (a long download that is still making
    // progress must not be cut off mid-stream).
    stream_body_tail(body, on_chunk, delivery == Delivery::HeaderFirst).await
}

/// Settle a prefetched `422` body: `Err(outcome)` when the response was
/// delivered here (hoisting header + body, or a 504/500 error response),
/// `Ok(body)` when it was too large to hoist and streams normally.
fn finish_prefetched_422<H, F>(
    prefetched: Option<Prefetched422>,
    headers: &http::HeaderMap,
    metadata: &crate::envelope::ResponseMetadata,
    delivery: Delivery,
    on_header: &mut H,
    on_chunk: &mut F,
) -> Result<Body, StreamOutcome>
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    let collected = match prefetched {
        None => {
            return Err(deliver_pre_header_error(
                delivery,
                on_header,
                on_chunk,
                &timeout_wire(),
            ));
        }
        Some(Prefetched422::Failed) => {
            return Err(deliver_pre_header_error(
                delivery,
                on_header,
                on_chunk,
                &error_wire(500, BODY_STREAM_ERROR_MSG),
            ));
        }
        Some(Prefetched422::Small(collected)) => collected,
        Some(Prefetched422::Large(rest)) => return Ok(rest),
    };
    on_header(&build_wire_header_bytes_hoisting(
        422, headers, metadata, &collected,
    ));
    if !collected.is_empty() && on_chunk(&collected).is_break() {
        return Err(StreamOutcome::SinkStopped);
    }
    Err(StreamOutcome::Complete)
}

/// Where a pre-header failure's response goes (see [`pre_header_error`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Captured-header variants (`dispatch_streaming_async`,
    /// `dispatch_bidirectional_streaming`): the complete `error_wire` is
    /// handed over inside the captured header bytes, body included, and
    /// `on_chunk` is never called.
    Captured,
    /// Header-callback variants: `on_header` gets the header of the
    /// `error_wire` only, and its body follows through `on_chunk`, the same
    /// framing as a success response (the header-callback consumers decode
    /// the header and stream the body).  Also turns on the flush hints.
    HeaderFirst,
}

/// A pre-header failure: the response is delivered whole (nothing is
/// truncated) in the form [`Delivery`] selects.  `wire` is always an
/// `error_wire(...)` (length-prefixed header, then body).  The outcome is
/// reported inside the dispatch span, so a sink that stops during the body
/// records `499` like every other streamed response.
fn pre_header_error<H, F>(
    delivery: Delivery,
    on_header: &mut H,
    on_chunk: &mut F,
    wire: &[u8],
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    reported(deliver_pre_header_error(
        delivery, on_header, on_chunk, wire,
    ))
}

/// [`pre_header_error`] without the span report, for
/// [`finish_prefetched_422`]: its `Err` outcome is returned through
/// [`emit_header_then_stream_body`], whose caller reports it.
fn deliver_pre_header_error<H, F>(
    delivery: Delivery,
    on_header: &mut H,
    on_chunk: &mut F,
    wire: &[u8],
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    if delivery == Delivery::Captured {
        on_header(wire);
        return StreamOutcome::Complete;
    }
    let (_, body) = split_wire_borrowed(wire).unwrap_or((&[], &[]));
    on_header(&wire[..wire.len() - body.len()]);
    if !body.is_empty() && on_chunk(body).is_break() {
        return StreamOutcome::SinkStopped;
    }
    StreamOutcome::Complete
}

/// [`pre_header_error`] for a failure given as a status and message.
fn reject<H, F>(
    delivery: Delivery,
    on_header: &mut H,
    on_chunk: &mut F,
    status: u16,
    msg: &str,
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    pre_header_error(delivery, on_header, on_chunk, &error_wire(status, msg))
}

/// Post-header body tail shared by every header-first streaming path and
/// [`crate::PendingDirectResponse::stream`]: frame-by-frame delivery with
/// ready-frame coalescing and (with `flush_hints`) an empty-chunk flush hint
/// before the body waits.  The header was just delivered, so it starts
/// "unflushed".
pub async fn stream_body_tail<F>(
    mut body: Body,
    on_chunk: &mut F,
    flush_hints: bool,
) -> StreamOutcome
where
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    let mut batch = FrameBatch::new(crate::config::streaming_chunk_bytes());
    // Something (the header, then body bytes) reached the sink since the
    // last flush hint.
    let mut unflushed = flush_hints;
    loop {
        // Poll the body ONCE without waiting: frames that are already
        // available are coalesced into one sink call (fewer FFI crossings for
        // bodies made of many small frames), and only when the body would
        // actually wait is the batch delivered — followed by a flush hint on
        // the header-first paths, so a latency-sensitive stream (SSE, chunked
        // progress) reaches the client now instead of sitting in the host's
        // output buffer.  A body that never waits (an in-memory payload) is
        // never flushed early, so bulk throughput is unchanged.
        let next = match poll_frame_now(&mut body).await {
            Poll::Ready(next) => next,
            Poll::Pending => {
                if batch.deliver(on_chunk).is_break() {
                    return StreamOutcome::SinkStopped;
                }
                if unflushed {
                    unflushed = false;
                    if on_chunk(&[]).is_break() {
                        return StreamOutcome::SinkStopped;
                    }
                }
                body.frame().await
            }
        };
        let data = match next {
            None => {
                return if batch.deliver(on_chunk).is_break() {
                    StreamOutcome::SinkStopped
                } else {
                    StreamOutcome::Complete
                };
            }
            // A non-data frame (trailers) maps to an empty chunk: skipped.
            Some(Ok(frame)) => frame.into_data().unwrap_or_default(),
            // The response body aborted mid-stream after the header was
            // committed: status/headers can no longer change, so deliver what
            // was already produced and surface the truncation so the host can
            // abort the transport instead of sending a clean terminator over a
            // short body.
            Some(Err(_)) => {
                return if batch.deliver(on_chunk).is_break() {
                    StreamOutcome::SinkStopped
                } else {
                    StreamOutcome::BodyError
                };
            }
        };
        if !data.is_empty() {
            unflushed = flush_hints;
            // The chunk sink asked to stop (e.g. the host's output sink
            // failed). The header is already committed, so report the
            // truncation to the caller.
            if batch.push(data, on_chunk).is_break() {
                return StreamOutcome::SinkStopped;
            }
        }
    }
}

/// **Streaming dispatch with explicit header callback** — emits the
/// wire-format response header via `on_header` **before** any body
/// chunk is delivered to `on_chunk`.
///
/// This is the variant Spring `HttpServletResponse`-based controllers
/// want: `on_header` fires while the response is still uncommitted,
/// so the controller can call `resp.setStatus(...)` /
/// `resp.setHeader(...)` from the callback. Then `on_chunk` streams
/// the body bytes one frame at a time.
///
/// `on_header` is called **exactly once** in every code path —
/// success or error — except when the handler panics: the panic unwinds
/// out of this future before any header is produced (no `catch_unwind`
/// here; the JNI wrapper delivers its own fallback header, direct Rust
/// callers must catch the unwind themselves). On error (malformed wire,
/// no app, invalid method, …) the bytes passed to `on_header` are the
/// header of a normal `error_wire(...)` response and its body follows
/// through `on_chunk` (one call, never empty), so the error reads exactly
/// like a success response.
///
/// Body frames that are ready back-to-back are coalesced (up to
/// [`crate::streaming_chunk_bytes`]) into one `on_chunk` call.  `on_chunk`
/// may also be called with an **empty slice**: a *flush hint* fired when the
/// body is about to wait after something (the header or body bytes) was
/// delivered — a buffering sink (e.g. a servlet `OutputStream`) should flush
/// so incremental responses such as `text/event-stream` reach the client
/// immediately.  Sinks that do not buffer can ignore it.
pub async fn dispatch_streaming_with_header_async<H, F>(
    input: Vec<u8>,
    on_header: H,
    on_chunk: F,
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    traced!("streaming", {
        streaming_with_header_body(input, on_header, on_chunk).await
    })
}

async fn streaming_with_header_body<H, F>(
    input: Vec<u8>,
    mut on_header: H,
    mut on_chunk: F,
) -> StreamOutcome
where
    H: FnMut(&[u8]),
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    let mut deadline = Deadline::start();
    // Response streaming buffers the full request (see
    // `dispatch_streaming_async`): apply the ingress cap, delivering the
    // 413 through the header callback so the contract (header fires
    // exactly once) holds.  Pre-header error paths return the outcome of
    // `pre_header_error`: `Complete` when the (error) response was delivered
    // whole, `SinkStopped` when the header-first sink refused its body.
    let hf = Delivery::HeaderFirst;
    let (header_bytes, body_bytes) = match cap_and_split(input) {
        Ok(parts) => parts,
        Err(wire) => return pre_header_error(hf, &mut on_header, &mut on_chunk, &wire),
    };
    let (header, router) = match parse_validate_resolve(&header_bytes) {
        Ok(parts) => parts,
        Err(wire) => return pre_header_error(hf, &mut on_header, &mut on_chunk, &wire),
    };

    // Content-Type defaulting (INP-03): a non-empty body with no explicit
    // `Content-Type` defaults to `application/json`.  dispatch_and_split
    // detects the header during its build pass, so this variant stays
    // identical to its siblings while skipping the separate pre-scan; we
    // signal only that a non-empty body should default.  Computed before
    // `body_bytes` is moved.
    let default_json_when_absent = !body_bytes.is_empty();
    // Owned wire path: the URI shares the path bytes of `header_bytes` (the
    // buffered paths' zero-copy URI), and each plain header value is
    // constructed zero-copy via `HeaderValue::from_maybe_shared`.
    let (status, headers, metadata, body) = match deadline
        .run(pin!(dispatch_and_split(
            router,
            &header.method,
            &header.path,
            &header.query,
            path_bytes_for_owned(&header_bytes, &header),
            header.iter_str_pairs(),
            Some(&header_bytes),
            Body::from(body_bytes),
            default_json_when_absent,
            header.connection_info(),
        )))
        .await
    {
        Some(Ok(parts)) => parts,
        Some(Err((status, msg))) => return reject(hf, &mut on_header, &mut on_chunk, status, &msg),
        // Deadline expired before the header was committed: a clean 504.
        None => {
            return pre_header_error(
                Delivery::HeaderFirst,
                &mut on_header,
                &mut on_chunk,
                &timeout_wire(),
            );
        }
    };

    reported(
        emit_header_then_stream_body(
            status,
            headers,
            metadata,
            body,
            &mut deadline,
            &mut on_header,
            &mut on_chunk,
            Delivery::HeaderFirst,
        )
        .await,
    )
}

/// **Bidirectional streaming dispatch** — both request and response
/// bodies are streamed chunk-by-chunk; neither side materialises the
/// full payload in memory.
///
/// - `input_header` is a wire-format request **without a body**
///   (just `[u32 BE header_len | JSON header]`).  Send the body
///   chunks via `pull_chunk`, not embedded in this buffer.
/// - `pull_chunk` is called repeatedly to obtain request body
///   chunks.  Return [`RequestChunk::Data`] for each chunk and
///   [`RequestChunk::End`] to signal clean EOF.  An empty
///   `Data(Vec::new())` is treated as "no more data right now, but
///   keep the stream open" — rarely useful; most callers should just
///   return `End`.  Repeated empty pulls back off (no busy-spin); the
///   body aborts only after 10 s of back-off sleeps with nothing but
///   empty pulls (the clock starts after the initial spin phase).  Return
///   [`RequestChunk::Error`] to abort the request body (e.g. the source
///   stream threw) so the truncated upload is rejected rather than seen as
///   complete.
/// - `on_chunk` receives response body chunks in arrival order, same
///   contract as [`dispatch_streaming_async`].
///
/// Returns the wire-format **header only** (`[u32 BE header_len |
/// header JSON]`) — the response body was delivered via `on_chunk`.
///
/// Pulls run on a Tokio blocking thread (`spawn_blocking`) because the
/// JNI implementation reads from a Java `InputStream`, which is inherently
/// blocking.  The exception is the first two pulls made before the handler
/// returns, which may run inline on the thread driving `block_on` (see the
/// **Small-body fast path** paragraph below).  That blocking producer is
/// started lazily on the first request-body poll, so handlers that never read
/// the body never touch the `InputStream`. Backpressure is enforced by
/// a bounded mpsc channel ([`crate::effective_streaming_channel_capacity`] slots,
/// default 16): if axum reads slowly, the `pull_chunk` call blocks
/// naturally.
///
/// **Small-body fast path:** when this future is driven directly by a
/// **multi-thread** runtime's `block_on` (not inside a spawned task, not on
/// a current-thread runtime) and no [`crate::dispatch_timeout`] is
/// configured, the first two pulls made **before the handler returns its
/// response** run inline on the calling thread instead — a body that ends
/// within them (one chunk + `End`) never starts the blocking producer,
/// channel or producer slot.  `pull_chunk` must therefore be callable from
/// the thread that drives `block_on` (the JNI caller thread is attached to
/// the JVM); it runs there under `tokio::task::block_in_place`, which exits
/// the runtime's entered state (so Tokio's blocking APIs such as
/// `blocking_recv` and `Handle::block_on` work as on the producer thread)
/// but keeps the handle, so `Handle::current()` still works.  Pulls made while
/// the response streams always go through the producer.
///
/// Failure modes match [`dispatch_streaming_async`]: malformed
/// header / unknown version / no app / handler error → normal
/// `error_wire(...)` response (with the message inside the returned
/// bytes); neither callback is invoked in those paths.
///
/// This is the ergonomic form with **no request-source close hook** —
/// the request producer is awaited (for at most
/// [`REQUEST_PRODUCER_JOIN_GRACE`], then detached).  Callers
/// with a blocking request source that can park forever (e.g. a Java
/// `InputStream` that never reaches EOF) should use
/// [`dispatch_bidirectional_streaming_closing`] to supply a close hook.
pub async fn dispatch_bidirectional_streaming<P, F>(
    input_header: Vec<u8>,
    pull_chunk: P,
    on_chunk: F,
) -> Vec<u8>
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
{
    dispatch_bidirectional_streaming_closing(input_header, pull_chunk, on_chunk, || {}).await
}

/// **Bidirectional streaming with a request-source close hook** — the
/// [`dispatch_bidirectional_streaming`] variant that takes a
/// `request_close` callback.
///
/// `request_close` is invoked once, **only if** the request source was pulled
/// at least once (a chunk, the end of the body, or an error — through the
/// producer or the inline small-body fast path).  It runs when the dispatch
/// finishes: after
/// the response body is fully drained, right before a pre-header error (a
/// `504` deadline, a `413` for an over-cap request body, a dispatch error) is
/// delivered, or when the dispatch future is dropped mid-response.  The
/// pre-header close is deliberate: it unblocks the producer so the join that
/// follows cannot hang.  It must close/abort the request body
/// source (e.g. the Java `InputStream`) so a producer parked in a
/// blocking read is unblocked and this call cannot hang on a stuck upload
/// that never reaches EOF.  It is a no-op for full reads (already at EOF)
/// and is never called when the handler ignored the body.
pub async fn dispatch_bidirectional_streaming_closing<P, F, C>(
    input_header: Vec<u8>,
    pull_chunk: P,
    on_chunk: F,
    request_close: C,
) -> Vec<u8>
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
    C: FnOnce(),
{
    let mut header_bytes: Vec<u8> = Vec::with_capacity(4 + WIRE_HEADER_RESERVE);
    let outcome = bidirectional_streaming_inner(
        input_header,
        pull_chunk,
        on_chunk,
        |h: &[u8]| header_bytes.extend_from_slice(h),
        request_close,
        Delivery::Captured,
    )
    .await;
    match outcome {
        // `Complete` covers a clean drain AND the pre-dispatch error paths
        // (which deliver a full `error_wire(...)` via `on_header`), so the
        // captured bytes are authoritative.
        StreamOutcome::Complete => header_bytes,
        // The response body errored or the chunk sink stopped AFTER the
        // success header was captured into `header_bytes` —
        // the delivered body is truncated.  Replace the captured success
        // header with a complete 5xx error response (header + plain-text
        // body) so a truncated bidirectional response is never returned as
        // a clean success (mirrors `dispatch_streaming_async`).
        failed => failed.error_wire(),
    }
}

/// **Bidirectional streaming with explicit header callback** — the
/// `with_header` counterpart of [`dispatch_bidirectional_streaming`].
/// Emits the wire-format response header via `on_header` **before**
/// any response body byte reaches `on_chunk`, so Spring-style
/// `HttpServletResponse` controllers can commit status / headers
/// from the callback while the response is still uncommitted.
///
/// `on_header` is called exactly once on every code path (success or
/// error), except when the handler panics: the unwind leaves this future
/// before any header is produced (see [`dispatch_streaming_with_header_async`]).
/// On any pre-dispatch / wire error the bytes passed to
/// `on_header` are the header of a normal `error_wire(...)` response and
/// its body follows through `on_chunk`; `pull_chunk` is not invoked beyond
/// that point.
///
/// Like [`dispatch_streaming_with_header_async`], ready frames are
/// coalesced and `on_chunk(&[])` is a flush hint fired before the body
/// waits.
///
/// Ergonomic form with no request-source close hook; see
/// [`dispatch_bidirectional_streaming_with_header_closing`] for the
/// variant that supplies one.
pub async fn dispatch_bidirectional_streaming_with_header<P, F, H>(
    input_header: Vec<u8>,
    pull_chunk: P,
    on_chunk: F,
    on_header: H,
) -> StreamOutcome
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
    H: FnMut(&[u8]),
{
    dispatch_bidirectional_streaming_with_header_closing(
        input_header,
        pull_chunk,
        on_chunk,
        on_header,
        || {},
    )
    .await
}

/// **Bidirectional streaming with header callback and request-source
/// close hook** — the [`dispatch_bidirectional_streaming_with_header`]
/// variant that takes a `request_close` callback (see
/// [`dispatch_bidirectional_streaming_closing`] for its contract).
pub async fn dispatch_bidirectional_streaming_with_header_closing<P, F, H, C>(
    input_header: Vec<u8>,
    pull_chunk: P,
    on_chunk: F,
    on_header: H,
    request_close: C,
) -> StreamOutcome
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
    H: FnMut(&[u8]),
    C: FnOnce(),
{
    bidirectional_streaming_inner(
        input_header,
        pull_chunk,
        on_chunk,
        on_header,
        request_close,
        Delivery::HeaderFirst,
    )
    .await
}

async fn bidirectional_streaming_inner<P, F, H, C>(
    input_header: Vec<u8>,
    pull_chunk: P,
    on_chunk: F,
    on_header: H,
    request_close: C,
    delivery: Delivery,
) -> StreamOutcome
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
    H: FnMut(&[u8]),
    C: FnOnce(),
{
    traced!("bidirectional", {
        bidirectional_streaming_body(
            input_header,
            pull_chunk,
            on_chunk,
            on_header,
            request_close,
            delivery,
        )
        .await
    })
}

async fn bidirectional_streaming_body<P, F, H, C>(
    input_header: Vec<u8>,
    pull_chunk: P,
    mut on_chunk: F,
    mut on_header: H,
    request_close: C,
    delivery: Delivery,
) -> StreamOutcome
where
    P: FnMut() -> RequestChunk + Send + 'static,
    F: FnMut(&[u8]) -> ControlFlow<()>,
    H: FnMut(&[u8]),
    C: FnOnce(),
{
    let (header_bytes, body_tail) = match split_wire_request(input_header) {
        Ok(parts) => parts,
        Err(msg) => return reject(delivery, &mut on_header, &mut on_chunk, 400, &msg),
    };
    // `input_header` MUST be header-only on the bidirectional path — the
    // request body arrives via `pull_chunk`.  A non-empty tail means the
    // caller mis-built the frame; reject it (400) instead of silently
    // retaining (then discarding) a full body allocation, which would also
    // violate the advertised O(chunk) memory contract.
    if !body_tail.is_empty() {
        return pre_header_error(
            delivery,
            &mut on_header,
            &mut on_chunk,
            &error_wire(
                400,
                "bidirectional streaming input_header must be header-only \
                 (no trailing body bytes); send the request body via pull_chunk",
            ),
        );
    }
    let (header, router) = match parse_validate_resolve(&header_bytes) {
        Ok(parts) => parts,
        Err(wire) => return pre_header_error(delivery, &mut on_header, &mut on_chunk, &wire),
    };

    let mut deadline = Deadline::start();
    let max_request_body = crate::config::max_streaming_request_bytes();
    let limit_exceeded = Arc::new(AtomicBool::new(false));
    let producer_handle: RequestProducerHandle = Arc::new(Mutex::new(None));
    // Small-body fast path (`streaming/inline_pull.rs`): until the handler
    // returns, pulls may run on a `block_on` caller thread — never with a
    // deadline, which an inline blocking read could not honour.
    let inline = InlineState::new(!deadline.is_armed());
    let body = Body::new(ChannelBody::new(
        pull_chunk,
        Arc::clone(&producer_handle),
        max_request_body,
        Arc::clone(&limit_exceeded),
        Arc::clone(&inline),
    ));
    // RAII guard: closes the request source iff the producer was started, on
    // EVERY exit path — including a panic unwinding out of the handler or out
    // of the response-body poll below. Without it, a handler that read part of
    // the body (starting the producer) and then panicked would leave the
    // producer parked forever in a blocking source read: the JNI boundary's
    // `catch_unwind` turns the panic into a 500 but skips the explicit close,
    // so the parked producer never gets unblocked. This is the panic-path
    // sibling of the M3 hang.
    let mut closer = RequestSourceCloser::new(
        Arc::clone(&producer_handle),
        Arc::clone(&inline),
        request_close,
    );

    // Content-Type parity with the buffered / direct / response-streaming
    // paths: a request body with no explicit Content-Type defaults to
    // `application/json` (see `build_axum_request_inner` for the CSRF
    // implication).  The streamed body's emptiness is unknowable up front,
    // so default unless the headers declare it empty (`Content-Length: 0`),
    // like the buffered paths never default an empty body.
    let default_json_when_absent = !crate::internal::declares_empty_body(header.iter_str_pairs());
    // Owned wire path: zero-copy URI + header values, as in the
    // response-streaming sibling.
    let dispatched = deadline
        .run(pin!(dispatch_and_split(
            router,
            &header.method,
            &header.path,
            &header.query,
            path_bytes_for_owned(&header_bytes, &header),
            header.iter_str_pairs(),
            Some(&header_bytes),
            body,
            default_json_when_absent,
            header.connection_info(),
        )))
        .await;
    // The handler returned: any further body poll comes from the streaming
    // response, which must never block on an inline read.
    inline.close();
    // Pre-commit failures (bad method/path → 405/400, expired deadline →
    // 504, request body over `max_streaming_request_bytes` → 413): close the
    // request source (no-op if the producer never started), join the
    // producer (bounded), then deliver one complete error header.
    let (status, headers, metadata, response_body) = match dispatched {
        Some(Ok(parts)) if !limit_exceeded.load(Ordering::Acquire) => parts,
        // `_`, not a binding: a binding pattern on its own line gets no
        // coverage region on current rustc.
        _ => {
            let wire = match dispatched {
                None => timeout_wire(),
                Some(Err((status, msg))) => error_wire(status, &msg),
                Some(Ok(_)) => error_wire(
                    413,
                    &format!(
                        "streaming request body exceeds configured maximum of \
                         {max_request_body} bytes (VESPERA_MAX_STREAMING_REQUEST_BYTES)"
                    ),
                ),
            };
            closer.close_if_started();
            join_request_producer(&producer_handle).await;
            return pre_header_error(delivery, &mut on_header, &mut on_chunk, &wire);
        }
    };

    let outcome = reported(
        emit_header_then_stream_body(
            status,
            headers,
            metadata,
            response_body,
            &mut deadline,
            &mut on_header,
            &mut on_chunk,
            delivery,
        )
        .await,
    );

    // The response is fully drained, so the handler has finished and will
    // not read more of the request body. If the producer was started (the
    // handler read at least one chunk) it may be parked in a blocking source
    // read; close the request source to unblock it. The join below is
    // BOUNDED (`REQUEST_PRODUCER_JOIN_GRACE`): a host source whose close does
    // not interrupt a read parked on another thread can no longer hang the
    // completed response — the producer is detached instead.  A full read
    // already hit EOF (close is a no-op) and a producer that never started
    // leaves the source untouched. `close_if_started` is idempotent, so the
    // guard's Drop becomes a no-op on this happy path.
    closer.close_if_started();
    join_request_producer(&producer_handle).await;
    outcome
}

#[cfg(test)]
mod tests;
