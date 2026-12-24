use std::convert::Infallible;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use bytes::Bytes;
use http_body::Frame;
use rstest::rstest;

use super::*;

fn frames(parts: &[&'static [u8]]) -> Body {
    let frames: Vec<Result<Bytes, Infallible>> =
        parts.iter().map(|p| Ok(Bytes::from_static(p))).collect();
    Body::from_stream(futures_util::stream::iter(frames))
}

/// One step of a [`Script`] body.
#[derive(Clone, Copy)]
enum S {
    Data(&'static [u8]),
    Trailers,
    Fail,
}

/// Unknown-length body replaying `steps`.
struct Script(Vec<S>);

impl HttpBody for Script {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        if self.0.is_empty() {
            return Poll::Ready(None);
        }
        Poll::Ready(Some(match self.0.remove(0) {
            S::Data(d) => Ok(Frame::data(Bytes::from_static(d))),
            S::Trailers => Ok(Frame::trailers(http::HeaderMap::new())),
            S::Fail => Err(std::io::Error::other("boom")),
        }))
    }
}

fn script(steps: &[S]) -> Body {
    Body::new(Script(steps.to_vec()))
}

fn header_len() -> usize {
    build_wire_header_bytes(200, &http::HeaderMap::new(), &ResponseMetadata::current()).len()
}

fn status(wire: &[u8]) -> u64 {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let json: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    json["status"].as_u64().unwrap()
}

/// The resumable direct write of a response with this status.
async fn finish_resumable(
    out: &mut [u8],
    status: u16,
    headers: http::HeaderMap,
    body: Body,
) -> ResumableDirectWrite {
    let metadata = ResponseMetadata::current();
    let written = write_response(&mut *out, status, headers, metadata, body, true).await;
    written.resumable(out)
}

/// The legacy one.
async fn finish_direct_write(
    out: &mut [u8],
    status: u16,
    headers: http::HeaderMap,
    body: Body,
) -> DirectWriteResult {
    let metadata = ResponseMetadata::current();
    let written = write_response(&mut *out, status, headers, metadata, body, false).await;
    written.direct(out).await
}

async fn resumable(out: &mut [u8], headers: http::HeaderMap, body: Body) -> ResumableDirectWrite {
    finish_resumable(out, 200, headers, body).await
}

async fn legacy(out: &mut [u8], body: Body) -> DirectWriteResult {
    finish_direct_write(out, 200, http::HeaderMap::new(), body).await
}

/// Reference bytes: the buffered wire for the same response.
fn expected_wire(body: &[u8]) -> Vec<u8> {
    to_wire_bytes((
        200,
        http::HeaderMap::new(),
        Bytes::copy_from_slice(body),
        ResponseMetadata::current(),
    ))
}

#[tokio::test]
async fn unknown_length_overflow_keeps_the_response_and_resumes() {
    let mut out = vec![0u8; header_len() + 3];
    let ResumableDirectWrite::Overflow(pending) = resumable(
        &mut out,
        http::HeaderMap::new(),
        frames(&[b"ab", b"cd", b"ef"]),
    )
    .await
    else {
        panic!("6 body bytes do not fit 3");
    };
    assert!(!pending.is_exact());
    assert!(!pending.prefers_streaming());
    assert_eq!(pending.required_bytes(), header_len() + 4 + 1);
    assert!(format!("{pending:?}").contains("PendingDirectResponse"));

    // Still too small: one more frame is read, nothing is lost.
    let mut small = vec![0u8; header_len() + 5];
    let ResumableDirectWrite::Overflow(pending) = pending.write_into(&mut small).await else {
        panic!("still too small");
    };
    assert_eq!(pending.required_bytes(), header_len() + 6 + 1);

    // Below even the known bytes: no progress, the response is kept.
    let mut tiny = vec![0u8; 4];
    let ResumableDirectWrite::Overflow(pending) = pending.write_into(&mut tiny).await else {
        panic!("tiny");
    };

    let mut big = vec![0u8; 4096];
    let ResumableDirectWrite::Complete(n) = pending.write_into(&mut big).await else {
        panic!("fits now");
    };
    assert_eq!(&big[..n], expected_wire(b"abcdef").as_slice());
}

#[tokio::test]
async fn exact_size_overflow_is_reported_before_draining() {
    let mut out = vec![0u8; header_len()];
    let ResumableDirectWrite::Overflow(pending) =
        resumable(&mut out, http::HeaderMap::new(), Body::from("payload")).await
    else {
        panic!("exact body does not fit");
    };
    assert!(pending.is_exact());
    assert_eq!(pending.required_bytes(), header_len() + 7);
    let mut exact = vec![0u8; pending.required_bytes()];
    let ResumableDirectWrite::Complete(n) = pending.write_into(&mut exact).await else {
        panic!("exact buffer fits");
    };
    assert_eq!(&exact[..n], expected_wire(b"payload").as_slice());

    assert_eq!(
        legacy(&mut out, Body::from("payload")).await,
        DirectWriteResult::Overflow(header_len() + 7)
    );
}

#[tokio::test]
async fn header_larger_than_out_is_pending() {
    let mut out = vec![0u8; 3];
    let ResumableDirectWrite::Overflow(pending) =
        resumable(&mut out, http::HeaderMap::new(), Body::empty()).await
    else {
        panic!("header does not fit");
    };
    assert_eq!(pending.required_bytes(), header_len());
}

#[rstest]
#[case::sse("text/event-stream; charset=utf-8", true)]
#[case::upper("Text/Event-Stream", true)]
#[case::json("application/json", false)]
#[case::short("text/plain", false)]
#[case::longer_media_type("text/event-streaming", false)]
#[case::suffix_glued("text/event-streamX; q=1", false)]
#[case::padded(" \ttext/event-stream \t", true)]
#[case::space_before_the_parameter("text/event-stream ;charset=utf-8", true)]
#[case::second_word("text/event-stream x; q=1", false)]
#[case::not_ascii_parameter("text/event-stream; title=\u{e9}", true)]
#[case::empty("", false)]
fn event_stream_detection(#[case] content_type: &str, #[case] expected: bool) {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_bytes(content_type.as_bytes()).unwrap(),
    );
    assert_eq!(is_event_stream(&headers), expected);
    assert!(!is_event_stream(&http::HeaderMap::new()));
}

#[tokio::test]
async fn event_stream_is_pending_immediately_and_streams() {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let mut out = vec![0u8; 4096];
    let ResumableDirectWrite::Overflow(pending) =
        resumable(&mut out, headers, frames(&[b"data: 1\n\n"])).await
    else {
        panic!("event streams are never buffered");
    };
    assert!(pending.prefers_streaming());
    let mut header = Vec::new();
    let mut body = Vec::new();
    let outcome = pending
        .stream(
            |h: &[u8]| header.extend_from_slice(h),
            |c: &[u8]| {
                body.extend_from_slice(c);
                ControlFlow::Continue(())
            },
        )
        .await;
    assert_eq!(outcome, StreamOutcome::Complete);
    assert_eq!(status(&header), 200);
    assert_eq!(body, b"data: 1\n\n");
}

/// A continued write that still does not fit keeps what the response is: an
/// event stream stays one, the error that replaces a broken one is none.
#[rstest]
#[case::still_open(&[S::Data(b"data: 1"), S::Data(b"data: 2")], true)]
#[case::broken(&[S::Fail], false)]
#[tokio::test]
async fn a_continued_event_stream_is_one_until_it_fails(
    #[case] steps: &[S],
    #[case] still_a_stream: bool,
) {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let ResumableDirectWrite::Overflow(pending) = resumable(&mut [], headers, script(steps)).await
    else {
        panic!("event streams are never buffered");
    };
    let mut out = vec![0u8; pending.required_bytes()];
    let ResumableDirectWrite::Overflow(pending) = pending.write_into(&mut out).await else {
        panic!("one byte behind the header is too little for either");
    };
    assert_eq!(pending.prefers_streaming(), still_a_stream);
}

/// A `422` that is an event stream never ends, so it must return pending like
/// any other event stream: the hoist prefetch (which reads until the body ends
/// or the 64 KiB bound) would wait on it forever.
#[tokio::test]
async fn an_event_stream_422_skips_the_hoist_prefetch() {
    use futures_util::StreamExt as _;

    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let never_ending = Body::from_stream(
        futures_util::stream::iter(vec![Ok::<_, Infallible>(Bytes::from_static(
            b"data: bad\n\n",
        ))])
        .chain(futures_util::stream::pending::<Result<Bytes, Infallible>>()),
    );
    let mut out = vec![0u8; 4096];
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        finish_resumable(&mut out, 422, headers, never_ending),
    )
    .await;
    let Ok(ResumableDirectWrite::Overflow(pending)) = result else {
        panic!("an event-stream 422 must return pending, not wait for its body");
    };
    assert!(pending.prefers_streaming());
}

#[rstest]
#[case::delivers_prefix_and_rest(false, StreamOutcome::Complete, b"abcdef".as_slice())]
// The read prefix arrives as the bytes written before the frame that did
// not fit (`ab`), then that frame as is (`cd`): a stop on the first stops.
#[case::stop_on_prefix(true, StreamOutcome::SinkStopped, b"ab".as_slice())]
#[tokio::test]
async fn pending_streams_prefix_then_rest(
    #[case] stop: bool,
    #[case] expected: StreamOutcome,
    #[case] expected_body: &[u8],
) {
    let mut out = vec![0u8; header_len() + 3];
    let ResumableDirectWrite::Overflow(pending) = resumable(
        &mut out,
        http::HeaderMap::new(),
        frames(&[b"ab", b"cd", b"ef"]),
    )
    .await
    else {
        panic!("overflow");
    };
    let mut body = Vec::new();
    let outcome = pending
        .stream(
            |_h: &[u8]| {},
            |c: &[u8]| {
                body.extend_from_slice(c);
                if stop {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
        .await;
    assert_eq!(outcome, expected);
    assert_eq!(body, expected_body);
}

#[tokio::test]
async fn materialized_pending_streams_and_writes_without_a_body() {
    // A small 422 that does not fit is kept materialised.
    let mut tiny = vec![0u8; 4];
    let ResumableDirectWrite::Overflow(pending) = finish_resumable(
        &mut tiny,
        422,
        http::HeaderMap::new(),
        Body::from(r#"{"errors":[]}"#),
    )
    .await
    else {
        panic!("does not fit");
    };
    assert!(pending.is_exact());
    let required = pending.required_bytes();
    let mut header = Vec::new();
    let mut chunks = Vec::new();
    let outcome = pending
        .stream(
            |h: &[u8]| header.extend_from_slice(h),
            |c: &[u8]| {
                chunks.extend_from_slice(c);
                ControlFlow::Continue(())
            },
        )
        .await;
    assert_eq!(outcome, StreamOutcome::Complete);
    assert_eq!(status(&header), 422);
    // `on_header` gets exactly `[u32 len | JSON]`, `on_chunk` the body.
    let json_len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    assert_eq!(header.len(), 4 + json_len);
    assert_eq!(chunks, br#"{"errors":[]}"#);
    assert_eq!(header.len() + chunks.len(), required);

    let ResumableDirectWrite::Overflow(pending) =
        resumable_from_wire(&mut tiny, error_wire(500, "x"))
    else {
        panic!("does not fit");
    };
    let mut big = vec![0u8; 512];
    let ResumableDirectWrite::Complete(n) = pending.write_into(&mut big).await else {
        panic!("fits");
    };
    assert_eq!(status(&big[..n]), 500);
}

#[rstest]
#[case::ok(false, 200)]
#[case::body_error(true, 500)]
#[tokio::test]
async fn trailers_are_skipped_and_body_errors_become_500(
    #[case] fail: bool,
    #[case] expected: u64,
) {
    let steps: Vec<S> = if fail {
        vec![S::Trailers, S::Data(b"0123456789"), S::Trailers, S::Fail]
    } else {
        vec![S::Trailers, S::Data(b"0123456789"), S::Trailers]
    };
    // Direct path (fits).
    let mut out = vec![0u8; 4096];
    let ResumableDirectWrite::Complete(n) =
        resumable(&mut out, http::HeaderMap::new(), script(&steps)).await
    else {
        panic!("fits");
    };
    assert_eq!(status(&out[..n]), expected);

    // Resume path: the header fits, the data frame does not.
    let mut small = vec![0u8; header_len() + 1];
    let ResumableDirectWrite::Overflow(pending) =
        resumable(&mut small, http::HeaderMap::new(), script(&steps)).await
    else {
        panic!("overflow");
    };
    let ResumableDirectWrite::Complete(n) = pending.write_into(&mut out).await else {
        panic!("fits");
    };
    assert_eq!(status(&out[..n]), expected);

    // Legacy path: overflow, then the counting drain sees the rest.
    let result = legacy(&mut small, script(&steps)).await;
    if fail {
        let DirectWriteResult::Overflow(needed) = result else {
            panic!("the 500 does not fit a header+1 buffer either");
        };
        assert_eq!(
            needed,
            error_wire(500, BODY_STREAM_ERROR_MSG).len(),
            "the overflow reports the size of the 500 that replaces the body"
        );
        let DirectWriteResult::Complete(n) = legacy(
            &mut out[..600],
            script(&[S::Data(&[b'x'; 1024]), S::Trailers, S::Fail]),
        )
        .await
        else {
            panic!("the 500 fits");
        };
        assert_eq!(status(&out[..n]), 500);
    } else {
        assert_eq!(result, DirectWriteResult::Overflow(header_len() + 10));
    }
}

#[tokio::test]
async fn legacy_overflow_of_a_materialised_response_reports_its_size() {
    let mut tiny = vec![0u8; 4];
    let wire = to_wire_bytes((
        422,
        http::HeaderMap::new(),
        Bytes::from_static(br#"{"errors":[]}"#),
        ResponseMetadata::current(),
    ));
    let result = finish_direct_write(
        &mut tiny,
        422,
        http::HeaderMap::new(),
        Body::from(r#"{"errors":[]}"#),
    )
    .await;
    assert_eq!(result, DirectWriteResult::Overflow(wire.len()));
}

/// A never-ending event stream must not be drained by the legacy tail: its
/// body yields one frame and then never ends, so draining it would block the
/// call forever.  The legacy result refuses it up front with a bounded `500`.
#[rstest]
#[case::plain("text/event-stream")]
#[case::with_parameters("text/event-stream; charset=utf-8")]
#[tokio::test]
async fn legacy_event_stream_is_refused_without_draining(#[case] content_type: &'static str) {
    use futures_util::StreamExt as _;

    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    let never_ending = Body::from_stream(
        futures_util::stream::iter(vec![Ok::<_, Infallible>(Bytes::from_static(
            b"data: 1

",
        ))])
        .chain(futures_util::stream::pending::<Result<Bytes, Infallible>>()),
    );
    // A 1 KiB buffer, the smallest one a direct transport dispatches into.
    let mut out = vec![0u8; MIN_DIRECT_OUT_BYTES];
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        finish_direct_write(&mut out, 200, headers, never_ending),
    )
    .await;
    let Ok(DirectWriteResult::Complete(n)) = result else {
        panic!("a never-ending event stream must be refused, not drained");
    };
    assert_eq!(status(&out[..n]), 500);
    assert_eq!(
        &out[..n],
        &error_wire(500, EVENT_STREAM_LEGACY_MSG)[..],
        "the refusal is the bounded error wire"
    );
}

/// The legacy event-stream `422` takes the same up-front refusal (no hoist
/// prefetch that would wait on the body).
#[tokio::test]
async fn legacy_event_stream_422_is_refused_without_the_prefetch() {
    use futures_util::StreamExt as _;

    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let never_ending = Body::from_stream(
        futures_util::stream::iter(vec![Ok::<_, Infallible>(Bytes::from_static(
            b"data: bad

",
        ))])
        .chain(futures_util::stream::pending::<Result<Bytes, Infallible>>()),
    );
    let mut out = vec![0u8; MIN_DIRECT_OUT_BYTES];
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        finish_direct_write(&mut out, 422, headers, never_ending),
    )
    .await;
    let Ok(DirectWriteResult::Complete(n)) = result else {
        panic!("an event-stream 422 must not wait for its body");
    };
    assert_eq!(status(&out[..n]), 500);
}

/// axum answers a `HEAD` of an event stream with its headers and a body that
/// has already ended: a complete response, which both tails write into `out`.
#[tokio::test]
async fn an_event_stream_that_already_ended_is_written() {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    let metadata = ResponseMetadata::current();
    let expected = to_wire_bytes((200, headers.clone(), Bytes::new(), metadata));

    let mut out = vec![0u8; MIN_DIRECT_OUT_BYTES];
    let written = finish_direct_write(&mut out, 200, headers.clone(), Body::empty()).await;
    assert_eq!(written, DirectWriteResult::Complete(expected.len()));
    assert_eq!(&out[..expected.len()], &expected[..]);

    let mut out = vec![0u8; MIN_DIRECT_OUT_BYTES];
    let written = resumable(&mut out, headers, Body::empty()).await;
    assert!(matches!(written, ResumableDirectWrite::Complete(n) if n == expected.len()));
    assert_eq!(&out[..expected.len()], &expected[..]);
}

/// Every wire response synthesized after the handler ran fits
/// [`MIN_DIRECT_OUT_BYTES`], so a direct transport that refuses smaller
/// `out` buffers never makes a caller retry (re-run) a failing handler.
#[test]
fn synthesized_post_handler_wires_fit_the_minimum_direct_out() {
    // Without `runtime` nothing is pushed below.
    #[cfg_attr(not(feature = "runtime"), allow(unused_mut, clippy::useless_vec))]
    let mut wires = vec![
        crate::wire::panic_error_wire("panic in Rust engine"),
        timeout_wire(),
        error_wire(500, BODY_STREAM_ERROR_MSG),
        error_wire(500, crate::internal::HEADER_TOO_LARGE_MSG),
        response_too_large_wire(usize::MAX),
        error_wire(500, &crate::bounded::response_alloc_failed_msg(usize::MAX)),
        error_wire(500, EVENT_STREAM_LEGACY_MSG),
    ];
    #[cfg(feature = "runtime")]
    wires.push(error_wire(503, crate::runtime::RUNTIME_SHUT_DOWN_MSG));
    let longest = wires.iter().map(Vec::len).max().unwrap();
    assert!(
        longest <= MIN_DIRECT_OUT_BYTES,
        "a synthesized wire of {longest} bytes exceeds MIN_DIRECT_OUT_BYTES"
    );
}

/// Unknown length until its first frame is read, then an exact (huge) rest.
struct LateExact(bool);

impl HttpBody for LateExact {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0 = true;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&[b'x'; 64])))))
    }

    fn size_hint(&self) -> http_body::SizeHint {
        if self.0 {
            http_body::SizeHint::with_exact(u64::MAX / 2)
        } else {
            http_body::SizeHint::new()
        }
    }
}

/// A body whose exact length only shows after the first frame escapes the
/// up-front cap check, so the legacy overflow applies the cap itself.
#[tokio::test]
async fn legacy_overflow_caps_an_exact_rest_learned_mid_body() {
    let mut out = vec![0u8; 1024];
    let DirectWriteResult::Complete(n) = legacy(&mut out, Body::new(LateExact(false))).await else {
        panic!("the 500 fits");
    };
    assert_eq!(
        &out[..n],
        &response_too_large_wire(max_buffered_response_bytes())[..]
    );
}
