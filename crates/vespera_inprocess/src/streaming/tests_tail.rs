//! The response tail: when the header leaves, and how often a waiting body is
//! polled.

use std::borrow::Cow;
use std::future::Future;
use std::ops::ControlFlow;
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use axum::body::Body;
use bytes::Bytes;
use http_body::{Body as HttpBody, Frame};

use super::{Delivery, StreamOutcome, emit_header_then_stream_body, stream_body_tail};
use crate::bounded::Deadline;
use crate::envelope::ResponseMetadata;

/// Events with a wait before each one but the first.  `endless`: the body waits
/// for good after the last one instead of ending.
struct Events {
    left: usize,
    ready: bool,
    endless: bool,
    polls: usize,
}

impl Events {
    const EVENT: &'static [u8] = b"data: tick\n\n";

    const fn new(left: usize, endless: bool) -> Self {
        Self {
            left,
            ready: true,
            endless,
            polls: 0,
        }
    }
}

impl HttpBody for Events {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.polls += 1;
        if self.left == 0 {
            return if self.endless {
                Poll::Pending
            } else {
                Poll::Ready(None)
            };
        }
        self.ready = !self.ready;
        if self.ready {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.left -= 1;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(Self::EVENT)))))
    }
}

/// A body that is lent to the tail, to be looked at afterwards.
struct Lent(std::sync::Arc<std::sync::Mutex<Events>>);

impl HttpBody for Lent {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut *self.0.lock().unwrap()).poll_frame(cx)
    }
}

/// An event stream reaches the client event by event, each with its flush hint,
/// for two polls of the body per event: the one that yields it and the one that
/// finds nothing more.
#[tokio::test]
async fn a_waiting_body_is_polled_once_per_wake_up() {
    let events = std::sync::Arc::new(std::sync::Mutex::new(Events::new(5, false)));
    let mut calls = Vec::new();
    let outcome = stream_body_tail(
        Body::new(Lent(std::sync::Arc::clone(&events))),
        &mut |chunk: &[u8]| {
            calls.push(chunk.len());
            ControlFlow::Continue(())
        },
        true,
    )
    .await;
    assert_eq!(outcome, StreamOutcome::Complete);
    let event = Events::EVENT.len();
    assert_eq!(calls, [event, 0, event, 0, event, 0, event, 0, event]);
    // Five events, four waits between them, the end.
    assert_eq!(events.lock().unwrap().polls, 5 + 4 + 1);
}

/// A `422` event stream is no validation envelope and may never end: its header
/// and its first event leave at once instead of being held back until 64 KiB
/// of events have piled up.
#[rstest::rstest]
#[case::event_stream("text/event-stream", true)]
#[case::parameters("Text/Event-Stream; charset=utf-8", true)]
#[case::json("application/json", false)]
fn a_422_event_stream_is_not_held_back(#[case] content_type: &'static str, #[case] at_once: bool) {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    let seen = std::cell::RefCell::new((0, Vec::new()));
    let mut deadline = Deadline::disabled();
    let mut on_header = |header: Cow<'_, [u8]>| {
        assert!(header.len() > 4);
        seen.borrow_mut().0 += 1;
    };
    let mut on_chunk = |chunk: &[u8]| {
        seen.borrow_mut().1.extend_from_slice(chunk);
        ControlFlow::Continue(())
    };
    let mut tail = pin!(emit_header_then_stream_body(
        422,
        headers,
        ResponseMetadata::current(),
        Body::new(Events::new(1, true)),
        &mut deadline,
        &mut on_header,
        &mut on_chunk,
        Delivery::HeaderFirst,
    ));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(tail.as_mut().poll(&mut cx).is_pending());
    let expected = if at_once {
        (1, Events::EVENT.to_vec())
    } else {
        (0, Vec::new())
    };
    assert_eq!(*seen.borrow(), expected);
}
