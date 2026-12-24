//! Direct-write tail shared by the `dispatch_into*` entry points: write the
//! wire response straight into a caller-owned buffer, and — on the
//! **resumable** path — hand an overflowing response back as a
//! [`PendingDirectResponse`] instead of discarding it.
//!
//! Split out of `dispatch.rs` to keep that file within the 1000-line cap.

use std::ops::ControlFlow;
use std::pin::pin;

use axum::body::Body;
use bytes::Bytes;
use http_body::Body as HttpBody;
use http_body_util::BodyExt;

use crate::bounded::{
    Deadline, Prefetched422, prefetch_422_body, response_alloc_failed_wire,
    response_too_large_wire, timeout_wire,
};
use crate::config::max_buffered_response_bytes;
use crate::envelope::ResponseMetadata;
use crate::internal::BODY_STREAM_ERROR_MSG;
use crate::streaming::{StreamOutcome, stream_body_tail};
use crate::wire::{
    build_wire_header_bytes, error_wire, to_wire_bytes, write_wire_header_into_slice,
};

/// Smallest direct `out` buffer that every wire response vespera
/// **synthesizes after the handler ran** is guaranteed to fit: the panic
/// `500` (`"panicked":"true"`), the `504` dispatch timeout, the body-stream /
/// header-size / buffered-size / allocation `500`s and the shut-down `503`
/// (locked by a unit test).
///
/// A direct transport that answers an undersized `out` with "overflow,
/// retry with `required` bytes" must not dispatch into a buffer smaller
/// than this: otherwise a handler that panics (or times out) yields a
/// synthesized error that overflows, and the caller's retry re-runs the
/// failing handler.  The JNI `dispatchDirect0` answers an `out` below this
/// size with `-(MIN_DIRECT_OUT_BYTES)` **without** dispatching.
pub const MIN_DIRECT_OUT_BYTES: usize = 1024;

/// Body of the `500` the legacy direct-write tail answers for a
/// `text/event-stream` response (see [`finish_direct_write`]).
pub const EVENT_STREAM_LEGACY_MSG: &str =
    "text/event-stream needs a streaming dispatch mode (the direct-write API cannot deliver it)";

/// Outcome of [`crate::dispatch_into_async`] / [`crate::dispatch_into`].
///
/// Carries the truncation/overflow discriminant the FFI bridge relies on
/// to decide whether `out[..n]` is a complete wire response or the
/// response needs a larger buffer.  Ignoring this value and reading
/// `out[..n]` anyway treats an `Overflow` as a complete response, so the
/// bytes read are the undefined prefix documented on
/// [`DirectWriteResult::Overflow`] — hence `#[must_use]`, which flags the
/// ignored result at compile time.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectWriteResult {
    /// A complete wire response occupies `out[0..n]`.
    Complete(usize),
    /// The response needs `required` bytes and `out` was too small.
    /// `out` contents are **undefined** (a prefix may have been
    /// written).  `required` is exact for *this* run only.  A retry
    /// **re-runs the handler**, so its response may differ in size: a
    /// retry with a buffer of at least `required` fits only if the
    /// re-run response is no larger, and may overflow again.  Use
    /// [`crate::dispatch_into_async_borrowed_resumable`] to keep the
    /// response instead.
    Overflow(usize),
}

/// Outcome of [`crate::dispatch_into_async_borrowed_resumable`] and
/// [`PendingDirectResponse::write_into`].
#[must_use]
#[derive(Debug)]
pub enum ResumableDirectWrite {
    /// A complete wire response occupies `out[0..n]`.
    Complete(usize),
    /// The response did not fit `out` (whose contents are undefined).  The
    /// response is **kept**: continue it with
    /// [`PendingDirectResponse::write_into`] (a larger buffer) or
    /// [`PendingDirectResponse::stream`] — the handler is never re-run.
    Overflow(PendingDirectResponse),
}

/// A direct-write response that overflowed the caller's buffer, kept so it
/// can be delivered without re-running the handler.
///
/// Holds the serialized wire header, the body bytes already produced, and
/// the **unread** remainder of the response body.  At most the one body
/// frame that does not fit is read and kept (bounded by
/// `max_buffered_response_bytes`) — as the body produced it, without a copy;
/// nothing after it is drained, so an unbounded body (a long download, an
/// event stream) can be handed to a streaming sink instead.  Dropping it
/// drops the response.
pub struct PendingDirectResponse {
    /// The wire header (`..header_len`), then the body bytes produced before
    /// the frame that did not fit: one allocation, sized exactly.
    head: Vec<u8>,
    header_len: usize,
    /// The body frame that did not fit, kept zero-copy (empty when none).
    tail: Bytes,
    body: Option<Body>,
    exact_remaining: Option<u64>,
    prefers_streaming: bool,
    /// The dispatch span of the overflowing call: [`Self::stream`] runs the
    /// body tail inside it, possibly long after that span closed.
    #[cfg(feature = "tracing")]
    span: tracing::Span,
}

impl std::fmt::Debug for PendingDirectResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDirectResponse")
            .field("required_bytes", &self.required_bytes())
            .field("is_exact", &self.is_exact())
            .field("prefers_streaming", &self.prefers_streaming)
            .finish_non_exhaustive()
    }
}

impl PendingDirectResponse {
    /// An already fully materialised wire response (no body left to read).
    ///
    /// The wire is kept whole; its header boundary (`4 + u32 BE len`) splits
    /// what [`Self::stream`] hands `on_header` from the body it hands
    /// `on_chunk` (writes copy the wire as is).
    fn materialized(wire: Vec<u8>) -> Self {
        let header_len = wire
            .first_chunk::<4>()
            .map_or(0, |len| {
                4usize
                    .saturating_add(usize::try_from(u32::from_be_bytes(*len)).unwrap_or(usize::MAX))
            })
            .min(wire.len());
        Self {
            head: wire,
            header_len,
            tail: Bytes::new(),
            body: None,
            exact_remaining: Some(0),
            prefers_streaming: false,
            #[cfg(feature = "tracing")]
            span: tracing::Span::none(),
        }
    }

    /// `head` = header (`..header_len`) + body bytes produced so far, `tail`
    /// the frame that did not fit, `body` the unread rest.
    fn with_body(
        head: Vec<u8>,
        header_len: usize,
        tail: Bytes,
        body: Body,
        prefers_streaming: bool,
    ) -> Self {
        let exact_remaining = body.size_hint().exact();
        Self {
            head,
            header_len,
            tail,
            body: Some(body),
            exact_remaining,
            prefers_streaming,
            #[cfg(feature = "tracing")]
            span: tracing::Span::current(),
        }
    }

    /// Stop a write whose next frame `tail` does not fit: keep what `out`
    /// holds (`..written`, header and body so far, in ONE exact-size copy),
    /// `tail` as is and the unread rest of the body.
    ///
    /// The copy is up to `out` large, so it is fallible: no memory for it is
    /// the buffered path's `500`, not an abort of the host process.
    fn keep(
        out: &mut [u8],
        written: usize,
        header_len: usize,
        tail: Bytes,
        body: Body,
        prefers_streaming: bool,
    ) -> ResumableDirectWrite {
        let mut head = Vec::new();
        if head.try_reserve_exact(written).is_err() {
            return Self::materialized(response_alloc_failed_wire(written)).copy_into(out);
        }
        head.extend_from_slice(&out[..written]);
        ResumableDirectWrite::Overflow(Self::with_body(
            head,
            header_len,
            tail,
            body,
            prefers_streaming,
        ))
    }

    /// Body bytes already read (after the header).
    fn prefix_len(&self) -> usize {
        (self.head.len() - self.header_len).saturating_add(self.tail.len())
    }

    /// Size of the complete wire response in bytes: exact when
    /// [`Self::is_exact`].  Otherwise the bytes known so far plus one: a size
    /// to retry with, not a bound, since the body may end right after the
    /// last frame read, so the final response can be one byte shorter.
    /// Saturates at `usize::MAX`.
    #[must_use]
    pub fn required_bytes(&self) -> usize {
        let rest = match (&self.body, self.exact_remaining) {
            (None, _) => 0,
            (Some(_), Some(exact)) => usize::try_from(exact).unwrap_or(usize::MAX),
            (Some(_), None) => 1,
        };
        self.held_bytes().saturating_add(rest)
    }

    /// Bytes this response holds in memory now: the serialized header plus
    /// the body bytes already read.  The unread rest of the body is not
    /// counted (it stays with the response's body stream).
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.head.len().saturating_add(self.tail.len())
    }

    /// Whether [`Self::required_bytes`] is the exact final size.
    #[must_use]
    pub const fn is_exact(&self) -> bool {
        self.body.is_none() || self.exact_remaining.is_some()
    }

    /// Whether the response is an incremental stream (`text/event-stream`)
    /// that should be delivered through [`Self::stream`] rather than
    /// buffered — it may never end.
    #[must_use]
    pub const fn prefers_streaming(&self) -> bool {
        self.prefers_streaming
    }

    /// Continue writing the complete wire response into `out`.
    ///
    /// Returns [`ResumableDirectWrite::Complete`] once the whole response
    /// fits, or [`ResumableDirectWrite::Overflow`] with the (further read)
    /// response when `out` is still too small.  At most one body frame
    /// beyond `out` is read per call.  A configured
    /// [`crate::dispatch_timeout`] bounds the call (expiry → `504` wire), a
    /// body error or no memory for what is to be kept yields a `500` wire
    /// response.
    pub async fn write_into(self, out: &mut [u8]) -> ResumableDirectWrite {
        let done = Deadline::start()
            .run(pin!(self.write_into_inner(&mut *out)))
            .await;
        done.unwrap_or_else(|| Self::materialized(timeout_wire()).copy_into(out))
    }

    /// Copy the known bytes (header + body read so far) into `out`, or
    /// report overflow.
    fn copy_known(&self, out: &mut [u8]) -> Option<usize> {
        let head_len = self.head.len();
        let known = head_len.checked_add(self.tail.len())?;
        let dst = out.get_mut(..known)?;
        dst[..head_len].copy_from_slice(&self.head);
        dst[head_len..].copy_from_slice(&self.tail);
        Some(known)
    }

    /// Write a body-less (materialised) response.
    fn copy_into(self, out: &mut [u8]) -> ResumableDirectWrite {
        self.copy_known(out).map_or_else(
            || ResumableDirectWrite::Overflow(self),
            ResumableDirectWrite::Complete,
        )
    }

    async fn write_into_inner(mut self, out: &mut [u8]) -> ResumableDirectWrite {
        // `required_bytes` is at least the known bytes, so a fitting
        // requirement always copies.
        let copied = (self.required_bytes() <= out.len())
            .then(|| self.copy_known(out))
            .flatten();
        let Some(mut written) = copied else {
            return ResumableDirectWrite::Overflow(self);
        };
        let Some(mut body) = self.body.take() else {
            return ResumableDirectWrite::Complete(written);
        };
        let max = max_buffered_response_bytes();
        let header_len = self.header_len;
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    if exceeds_cap(max, written - header_len, data.len()) {
                        return Self::materialized(response_too_large_wire(max)).copy_into(out);
                    }
                    if let Some(dst) = written
                        .checked_add(data.len())
                        .and_then(|end| out.get_mut(written..end))
                    {
                        dst.copy_from_slice(&data);
                        written += data.len();
                    } else {
                        return Self::keep(
                            out,
                            written,
                            header_len,
                            data,
                            body,
                            self.prefers_streaming,
                        );
                    }
                }
                Some(Err(_)) => {
                    return Self::materialized(error_wire(500, BODY_STREAM_ERROR_MSG))
                        .copy_into(out);
                }
                None => return ResumableDirectWrite::Complete(written),
            }
        }
    }

    /// Deliver the response through header-first streaming callbacks — the
    /// same contract as [`crate::dispatch_streaming_with_header_async`]:
    /// `on_header` receives the wire header (`[u32 BE len | JSON]`) exactly
    /// once, then `on_chunk` the body (ready frames coalesced, an empty slice
    /// being a flush hint).  No total deadline applies once the header is
    /// delivered.
    pub async fn stream<H, F>(self, mut on_header: H, mut on_chunk: F) -> StreamOutcome
    where
        H: FnMut(&[u8]),
        F: FnMut(&[u8]) -> ControlFlow<()>,
    {
        on_header(&self.head[..self.header_len]);
        #[cfg(feature = "tracing")]
        let span = self.span.clone();
        let tail = self.stream_tail(&mut on_chunk);
        // The outcome is reported inside the overflowing dispatch's span,
        // as for every streaming mode (`obs::in_span`).
        #[cfg(feature = "tracing")]
        let tail = crate::obs::in_span(span, tail);
        tail.await
    }

    async fn stream_tail<F>(self, on_chunk: &mut F) -> StreamOutcome
    where
        F: FnMut(&[u8]) -> ControlFlow<()>,
    {
        // The body read so far: the bytes after the header, then the kept
        // frame (two sink calls at most, each without a copy).
        for read in [&self.head[self.header_len..], &self.tail[..]] {
            if !read.is_empty() && on_chunk(read).is_break() {
                return StreamOutcome::SinkStopped;
            }
        }
        match self.body {
            Some(body) => stream_body_tail(body, on_chunk, true).await,
            None => StreamOutcome::Complete,
        }
    }

    /// Legacy (non-resumable) overflow: report the exact required size,
    /// draining the unread remainder only to count it.  The size a caller is
    /// asked to allocate (and re-run the handler for) is bounded by
    /// [`max_buffered_response_bytes`] like the buffered path: a body past it
    /// answers the `500` naming the limit instead — whether its length is
    /// known up front from an exact size hint or counted by draining (so an
    /// unbounded body can no longer be drained forever either).
    fn into_exact_overflow(self, out: &mut [u8]) -> impl Future<Output = DirectWriteResult> {
        let known = self.held_bytes();
        let prefix_len = self.prefix_len();
        let header_len = self.header_len;
        let exact_remaining = self.exact_remaining;
        // The bytes held so far are only counted: they are freed here.
        let body = self.body;
        async move {
            let Some(mut body) = body else {
                return DirectWriteResult::Overflow(known);
            };
            let max = max_buffered_response_bytes();
            if let Some(exact) = exact_remaining {
                let exact = usize::try_from(exact).unwrap_or(usize::MAX);
                if exceeds_cap(max, prefix_len, exact) {
                    return write_wire_into(out, &response_too_large_wire(max));
                }
                return DirectWriteResult::Overflow(known.saturating_add(exact));
            }
            let mut body_len = prefix_len;
            loop {
                match body.frame().await {
                    Some(Ok(frame)) => {
                        let len = frame.data_ref().map_or(0, Bytes::len);
                        if exceeds_cap(max, body_len, len) {
                            return write_wire_into(out, &response_too_large_wire(max));
                        }
                        body_len = body_len.saturating_add(len);
                    }
                    Some(Err(_)) => {
                        return write_wire_into(out, &error_wire(500, BODY_STREAM_ERROR_MSG));
                    }
                    None => {
                        return DirectWriteResult::Overflow(header_len.saturating_add(body_len));
                    }
                }
            }
        }
    }
}

/// Whether `body_len` body bytes already produced plus a `frame_len` frame
/// pass the [`max_buffered_response_bytes`] cap `max` (`0` = unlimited).
const fn exceeds_cap(max: usize, body_len: usize, frame_len: usize) -> bool {
    max != 0 && body_len.saturating_add(frame_len) > max
}

/// Whether the response is an incremental `text/event-stream`: the media type
/// (before any `;` parameters) is exactly that, so `text/event-streaming`
/// is not SSE.
fn is_event_stream(headers: &http::HeaderMap) -> bool {
    const MEDIA_TYPE: &[u8] = b"text/event-stream";
    // Every direct write asks, so only the bytes that decide are read.
    let is_media_type = |(media, rest): (&[u8], &[u8])| {
        media.eq_ignore_ascii_case(MEDIA_TYPE)
            && matches!(rest.trim_ascii_start().first(), None | Some(b';'))
    };
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| {
            let value = value.as_bytes().trim_ascii_start();
            value.split_at_checked(MEDIA_TYPE.len())
        })
        .is_some_and(is_media_type)
}

/// Whether the response is an event stream with events still to come.  One
/// whose body has already ended (axum's answer to a `HEAD`) is complete: there
/// is nothing to wait for, so it is delivered like any other response.
fn is_open_event_stream(headers: &http::HeaderMap, body: &Body) -> bool {
    is_event_stream(headers) && !body.is_end_stream()
}

/// Legacy direct-write tail ([`crate::dispatch_into_async`] and the borrowed
/// sibling): exact-size overflow reporting, the response is discarded.
///
/// An open `text/event-stream` response is refused up front with a `500` wire
/// response ([`EVENT_STREAM_LEGACY_MSG`]) and its body is never polled: the
/// legacy result cannot hand an incremental stream back, and draining a
/// stream that may never end would block the caller forever.  The
/// resumable tail ([`finish_resumable`] with `stream_event_streams`) is the
/// way to deliver one.
pub fn finish_direct_write(
    out: &mut [u8],
    status: u16,
    headers: http::HeaderMap,
    metadata: ResponseMetadata,
    body: Body,
) -> impl Future<Output = DirectWriteResult> {
    // Decided before the future exists: a borrowed argument is stored in it
    // twice (see `finish_resumable`).
    let refused = is_open_event_stream(&headers, &body);
    async move {
        if refused {
            return write_wire_into(out, &error_wire(500, EVENT_STREAM_LEGACY_MSG));
        }
        let pending =
            match finish_resumable(&mut *out, status, headers, metadata, body, false).await {
                ResumableDirectWrite::Complete(n) => return DirectWriteResult::Complete(n),
                ResumableDirectWrite::Overflow(pending) => pending,
            };
        pending.into_exact_overflow(out).await
    }
}

/// Resumable direct-write tail.  A `422` (other than a `text/event-stream`
/// response, when `stream_event_streams` is set) first prefetches up to the
/// hoist bound (`MAX_HOIST_BODY_BYTES`, 64 KiB; the prefetch overshoots it by
/// at most one frame, see `bounded::prefetch_422_body`): a small one is
/// materialised so `validation_errors` hoisting is preserved byte-for-byte,
/// and a larger one is written directly, unhoisted.  The prefetch reads before
/// the `out` size is checked, so a `422` can read up to the hoist bound plus at
/// most one frame from its body before the call returns.  Every other response streams status + headers + body
/// frames straight into `out` and, the moment a frame does not fit (or up
/// front, when the body's exact size hint already exceeds `out`), stops and
/// returns the response as a [`PendingDirectResponse`] — at most the one frame
/// that does not fit is read beyond `out` (and kept).  With `stream_event_streams`, an open `text/event-stream` response
/// is returned as pending immediately (it may never end, so it must not be
/// buffered, and it skips the `422` prefetch too).
#[expect(
    clippy::manual_async_fn,
    reason = "an async fn stores an argument used after an await twice (rust-lang/rust#62958)"
)]
pub fn finish_resumable(
    out: &mut [u8],
    status: u16,
    headers: http::HeaderMap,
    metadata: ResponseMetadata,
    mut body: Body,
    stream_event_streams: bool,
) -> impl Future<Output = ResumableDirectWrite> {
    async move {
        let prefers_streaming = stream_event_streams && is_open_event_stream(&headers, &body);
        if status == 422 && !prefers_streaming {
            // Bounded prefetch: a small 422 is materialised to preserve the
            // `validation_errors` hoisting byte-for-byte; an oversized one falls
            // through to the ordinary direct write below, unhoisted.
            match prefetch_422_body(body).await {
                Prefetched422::Small(bytes) => {
                    // Same cap check as the buffered `finish_buffered_wire` 422
                    // branch (and the direct body loop below), so the two modes
                    // agree when the cap is below the hoist prefetch bound.
                    let max = max_buffered_response_bytes();
                    let wire = if max != 0 && bytes.len() > max {
                        response_too_large_wire(max)
                    } else {
                        to_wire_bytes((status, headers, bytes, metadata))
                    };
                    return PendingDirectResponse::materialized(wire).copy_into(out);
                }
                Prefetched422::Large(rest) => body = rest,
                Prefetched422::Failed => {
                    return PendingDirectResponse::materialized(error_wire(
                        500,
                        BODY_STREAM_ERROR_MSG,
                    ))
                    .copy_into(out);
                }
            }
        }

        let max = max_buffered_response_bytes();
        // An exact-length body past the cap is the buffered path's `500`: its
        // size is known before any frame is read, so it is refused here rather
        // than handed back as an `Overflow` whose size a caller would allocate.
        // An event stream is exempt (streamed, uncapped by design).
        if !prefers_streaming
            && body.size_hint().exact().is_some_and(|exact| {
                exceeds_cap(max, 0, usize::try_from(exact).unwrap_or(usize::MAX))
            })
        {
            return PendingDirectResponse::materialized(response_too_large_wire(max))
                .copy_into(out);
        }
        // Write the wire header straight into `out` — no intermediate Vec
        // and no second copy.  `header_total` is the exact header byte count
        // whether or not it fit.
        let header_total = write_wire_header_into_slice(out, status, &headers, &metadata);
        let overflow_now = header_total > out.len()
            || prefers_streaming
            || body.size_hint().exact().is_some_and(|exact| {
                // Fast overflow: an exact-length body (a `Full` body / explicit
                // `Content-Length`) that cannot fit is reported before a single
                // frame is drained.
                u64::try_from(header_total)
                    .unwrap_or(u64::MAX)
                    .saturating_add(exact)
                    > u64::try_from(out.len()).unwrap_or(u64::MAX)
            });
        if overflow_now {
            // The header already serialized into `out` when it fit (a body
            // overflow / event stream): copy those bytes instead of serializing
            // it a second time.
            let header = out.get(..header_total).map_or_else(
                || build_wire_header_bytes(status, &headers, &metadata),
                <[u8]>::to_vec,
            );
            let header_len = header.len();
            return ResumableDirectWrite::Overflow(PendingDirectResponse::with_body(
                header,
                header_len,
                Bytes::new(),
                body,
                prefers_streaming,
            ));
        }

        let mut written = header_total;
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    // The buffered path's response cap, so DIRECT and buffered
                    // answer the same `500` whatever the status and `out` size.
                    if exceeds_cap(max, written - header_total, data.len()) {
                        return PendingDirectResponse::materialized(response_too_large_wire(max))
                            .copy_into(out);
                    }
                    // `checked_add` guards the bounds test against a
                    // pathological frame length wrapping `usize`.
                    if let Some(dst) = written
                        .checked_add(data.len())
                        .and_then(|end| out.get_mut(written..end))
                    {
                        dst.copy_from_slice(&data);
                        written += data.len();
                    } else {
                        return PendingDirectResponse::keep(
                            out,
                            written,
                            header_total,
                            data,
                            body,
                            false,
                        );
                    }
                }
                // Response body aborted mid-stream. Nothing has been committed to
                // the caller yet (we write into `out` and only return at the end),
                // so discard the partial write and emit a 500 error wire instead
                // of reporting truncated bytes as a successful response.
                Some(Err(_)) => {
                    return PendingDirectResponse::materialized(error_wire(
                        500,
                        BODY_STREAM_ERROR_MSG,
                    ))
                    .copy_into(out);
                }
                None => return ResumableDirectWrite::Complete(written),
            }
        }
    }
}

/// [`ResumableDirectWrite`] for a fully-assembled wire response (an error
/// response, a timeout): copied into `out` when it fits, else kept pending.
///
/// Public so a host can keep a response it synthesised itself (the JNI
/// resumable DIRECT symbol's handler-panic wire) on the same overflow path
/// as a handler's own response.
pub fn resumable_from_wire(out: &mut [u8], wire: Vec<u8>) -> ResumableDirectWrite {
    PendingDirectResponse::materialized(wire).copy_into(out)
}

/// Copy a fully-assembled wire response into `out`, or report the
/// exact required size.
pub fn write_wire_into(out: &mut [u8], wire: &[u8]) -> DirectWriteResult {
    if wire.len() <= out.len() {
        out[..wire.len()].copy_from_slice(wire);
        DirectWriteResult::Complete(wire.len())
    } else {
        DirectWriteResult::Overflow(wire.len())
    }
}

#[cfg(test)]
#[path = "direct/tests.rs"]
mod tests;
