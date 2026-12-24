//! [`EofGuard`]: a request body as multer 3.1 has to see it. It never reports
//! its end in the same breath as its last data once multer had to wait for it,
//! and it never offers more than [`READ_AHEAD`] at a time.
//!
//! # The end
//!
//! multer 3.1 has a race at the very start of a body.  While it looks for the
//! first boundary it polls the stream, and when the boundary is not buffered
//! yet it polls the stream AGAIN in the same call and treats an end of stream
//! seen by that second poll as "incomplete multipart stream" — without
//! looking at the data the same poll just delivered (`poll_next_field`,
//! stage `FindingFirstBoundary`).  So a body whose first poll is pending and
//! whose data and end both become ready before the second one (nanoseconds
//! later: a frame and the end handed over by another thread, or any stream
//! that answers `Pending` once and then everything) is rejected with a `400`
//! although it is complete.
//!
//! The guard removes the trigger: once a poll was answered `Pending`, an end
//! of stream that directly follows a data frame (no `Pending` between them) is
//! withheld for one poll — the guard answers `Pending`, having woken the
//! task, and reports the end on the next poll.  multer then parses what it
//! holds before it learns that the stream ended, which is the order every
//! other stage already assumes.  A stream that ends without having just
//! delivered data ends at once, so a truly incomplete body is still reported
//! as such.
//!
//! Before the first `Pending` nothing is withheld: multer reads the stream
//! until `Pending` or its end, so its FIRST read then took the data and the
//! end together, and it parses what it holds before a second poll could see
//! an end.  That is every body that is there whole when the handler starts (an
//! in-process dispatch, a small form in the first read of a socket): it costs
//! no wake-up.
//!
//! # Large frames
//!
//! multer copies every frame that is ready into its parse buffer before it
//! parses any of them.  A large body handed over as one frame (a whole-body
//! in-process, C ABI or JVM dispatch) was thus in memory twice.  The guard
//! hands such a frame out in slices of [`READ_AHEAD`] and answers `Pending`
//! (having woken the task) after that much, so multer parses, and a file part
//! is written out, before the next slice is copied.
//!
//! What the guard costs is the allocation of the body wrapper: axum's
//! extractor takes an `axum::body::Body`, which boxes whatever it wraps.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use http_body::{Frame, SizeHint};

use super::aggregate::collecting;

/// Bytes multer is offered before it has to parse what it holds: more than any
/// frame of a socket, and what an unannotated `String` field may hold.
pub(super) const READ_AHEAD: usize = 1024 * 1024;

/// Where the guard is between two polls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// No poll was answered `Pending` yet.
    FirstRead,
    /// The last poll answered `Pending`.
    Waiting,
    /// The last poll answered a frame, and an earlier one `Pending`.
    Delivered,
    /// The body ended right after a frame; the end is reported next.
    EndWithheld,
    /// The end was reported.
    Ended,
}

/// See the module docs.
pub(super) struct EofGuard {
    inner: Body,
    state: State,
    /// What is left of a frame larger than [`READ_AHEAD`].
    rest: Bytes,
    /// Bytes offered since the last `Pending`.
    offered: usize,
}

impl EofGuard {
    pub(super) const fn new(inner: Body) -> Self {
        Self {
            inner,
            state: State::FirstRead,
            rest: Bytes::new(),
            offered: 0,
        }
    }

    /// Answer `Pending` for a body that is not waiting for anything: the
    /// wake-up brings the task back when multer has nothing left to parse.
    fn pause<T>(&mut self, cx: &Context<'_>, state: State) -> Poll<T> {
        self.state = state;
        self.offered = 0;
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// `data` cut to [`READ_AHEAD`]; the rest follows in later polls. A field
    /// that is collected in memory anyway takes everything at once: it needs
    /// all of it, and the sooner the frame is copied the sooner it is freed.
    fn offer(&mut self, mut data: Bytes) -> Bytes {
        if data.len() > READ_AHEAD && !collecting() {
            self.rest = data.split_off(READ_AHEAD);
        }
        self.offered += data.len();
        data
    }
}

impl HttpBody for EofGuard {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if matches!(self.state, State::EndWithheld | State::Ended) {
            self.state = State::Ended;
            return Poll::Ready(None);
        }
        if self.offered >= READ_AHEAD && !collecting() {
            return self.pause(cx, State::Waiting);
        }
        let polled = if self.rest.is_empty() {
            Pin::new(&mut self.inner).poll_frame(cx)
        } else {
            Poll::Ready(Some(Ok(Frame::data(std::mem::take(&mut self.rest)))))
        };
        match polled {
            Poll::Ready(Some(frame)) => {
                if self.state == State::Waiting {
                    self.state = State::Delivered;
                }
                Poll::Ready(Some(
                    frame.map(|frame| frame.map_data(|data| self.offer(data))),
                ))
            }
            Poll::Ready(None) if self.state == State::Delivered => {
                self.pause(cx, State::EndWithheld)
            }
            Poll::Ready(None) => {
                self.state = State::Ended;
                Poll::Ready(None)
            }
            Poll::Pending => {
                self.state = State::Waiting;
                self.offered = 0;
                Poll::Pending
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        let inner = self.inner.size_hint();
        let rest = self.rest.len() as u64;
        let mut hint = SizeHint::new();
        hint.set_lower(inner.lower() + rest);
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper + rest);
        }
        hint
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    use axum::http::HeaderMap;

    use super::*;

    /// Counts the wake-ups it receives.
    #[derive(Default)]
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// One scripted poll of the inner body.
    #[derive(Clone, Copy)]
    enum Step {
        Data(&'static str),
        Pending,
    }

    /// A body that follows `steps`, then ends.
    fn scripted(steps: &'static [Step]) -> Body {
        let mut steps = steps.iter();
        Body::from_stream(futures_util::stream::poll_fn(move |_| match steps.next() {
            Some(Step::Data(data)) => Poll::Ready(Some(Ok::<_, Infallible>(*data))),
            Some(Step::Pending) => Poll::Pending,
            None => Poll::Ready(None),
        }))
    }

    /// What one poll of the guard answered.
    #[derive(PartialEq, Eq, Debug)]
    enum Seen {
        Data(String),
        Pending,
        End,
    }

    fn poll(guard: &mut EofGuard, cx: &mut Context<'_>) -> Seen {
        match Pin::new(guard).poll_frame(cx) {
            Poll::Ready(Some(frame)) => {
                let data = frame.expect("no error").into_data().expect("data");
                Seen::Data(String::from_utf8(data.to_vec()).expect("utf-8"))
            }
            Poll::Ready(None) => Seen::End,
            Poll::Pending => Seen::Pending,
        }
    }

    /// Once a poll was `Pending`, an end right after data is withheld for one
    /// poll (with a wake-up, so the task comes back for it); an end after a
    /// `Pending`, of a body that never was, or of an empty body, is reported
    /// at once; the end is reported again when asked again.
    #[test]
    fn an_end_right_after_data_is_reported_one_poll_later() {
        let counter = Arc::new(Wakes::default());
        let waker = Arc::clone(&counter).into();
        let mut cx = Context::from_waker(&waker);

        let mut guard = EofGuard::new(scripted(&[Step::Pending, Step::Data("a"), Step::Data("b")]));
        assert_eq!(guard.size_hint().exact(), None);
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending);
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("a".to_owned()));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("b".to_owned()));
        assert_eq!(counter.0.load(Ordering::SeqCst), 0);
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending, "end withheld");
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "and the task woken");
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);
        assert_eq!(poll(&mut guard, &mut cx), Seen::End, "stays ended");

        let mut guard = EofGuard::new(scripted(&[Step::Data("a"), Step::Pending]));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("a".to_owned()));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending);
        assert_eq!(poll(&mut guard, &mut cx), Seen::End, "nothing to withhold");
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);

        let mut guard = EofGuard::new(scripted(&[Step::Data("a"), Step::Data("b")]));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("a".to_owned()));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("b".to_owned()));
        assert_eq!(poll(&mut guard, &mut cx), Seen::End, "never pending");
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);

        let mut guard = EofGuard::new(Body::empty());
        assert_eq!(guard.size_hint().exact(), Some(0));
        assert_eq!(poll(&mut guard, &mut cx), Seen::End, "an empty body");
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "no further wake-up");
    }

    /// A frame larger than [`READ_AHEAD`] is offered in slices, with a `Pending`
    /// (and a wake-up) after each, and byte-exact; so are smaller frames once
    /// they add up to as much. The size hint counts what is still held back.
    #[test]
    fn large_frames_are_offered_a_slice_at_a_time() {
        let counter = Arc::new(Wakes::default());
        let waker = Arc::clone(&counter).into();
        let mut cx = Context::from_waker(&waker);
        let read_all = |guard: &mut EofGuard, cx: &mut Context<'_>| {
            let (mut seen, mut data) = (Vec::new(), Vec::new());
            loop {
                match Pin::new(&mut *guard).poll_frame(cx) {
                    Poll::Ready(Some(frame)) => {
                        let frame = frame.expect("no error").into_data().expect("data");
                        seen.push(frame.len());
                        data.extend_from_slice(&frame);
                    }
                    Poll::Pending => seen.push(0),
                    Poll::Ready(None) => return (seen, data),
                }
            }
        };

        let whole: Vec<u8> = (0..=255u8).cycle().take(2 * READ_AHEAD + 5).collect();
        let mut guard = EofGuard::new(Body::from(whole.clone()));
        assert_eq!(guard.size_hint().exact(), Some(whole.len() as u64));
        assert!(matches!(
            Pin::new(&mut guard).poll_frame(&mut cx),
            Poll::Ready(Some(Ok(frame))) if frame.data_ref().is_some_and(|data| data[..] == whole[..READ_AHEAD])
        ));
        assert_eq!(guard.size_hint().exact(), Some(READ_AHEAD as u64 + 5));
        let (seen, data) = read_all(&mut guard, &mut cx);
        assert_eq!(seen, [0, READ_AHEAD, 0, 5, 0], "0 is a `Pending`");
        assert_eq!(data, whole[READ_AHEAD..]);
        assert_eq!(
            counter.0.load(Ordering::SeqCst),
            3,
            "every one of them wakes"
        );

        let half = Bytes::from(vec![7; READ_AHEAD / 2]);
        let halves = futures_util::stream::iter(vec![Ok::<_, Infallible>(half.clone()); 3]);
        let mut guard = EofGuard::new(Body::from_stream(halves));
        let (seen, _) = read_all(&mut guard, &mut cx);
        assert_eq!(seen, [half.len(), half.len(), 0, half.len(), 0]);
    }

    /// `Pending`, a data frame, a trailers frame, the end; counts its polls.
    struct WithTrailers(Arc<AtomicUsize>);
    impl HttpBody for WithTrailers {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            let mut trailers = HeaderMap::new();
            trailers.insert("x-checksum", "1".parse().unwrap());
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Poll::Pending,
                1 => Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"data"))))),
                2 => Poll::Ready(Some(Ok(Frame::trailers(trailers)))),
                _ => Poll::Ready(None),
            }
        }
    }

    /// Errors and trailers are frames like any other: passed on unchanged,
    /// a withheld end follows them too, and a body that reported its end is
    /// never polled again.
    #[test]
    fn errors_and_trailers_pass_through() {
        let counter = Arc::new(Wakes::default());
        let waker = Arc::clone(&counter).into();
        let mut cx = Context::from_waker(&waker);

        let mut polls = 0;
        let failing = Body::from_stream(futures_util::stream::poll_fn(move |_| {
            polls += 1;
            match polls {
                1 => Poll::Pending,
                2 => Poll::Ready(Some(Err::<Bytes, _>(std::io::Error::other("cut off")))),
                _ => Poll::Ready(None),
            }
        }));
        let mut guard = EofGuard::new(failing);
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending);
        assert!(matches!(
            Pin::new(&mut guard).poll_frame(&mut cx),
            Poll::Ready(Some(Err(error))) if format!("{error:?}").contains("cut off")
        ));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending, "end withheld");
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);

        let polls = Arc::new(AtomicUsize::new(0));
        let mut guard = EofGuard::new(Body::new(WithTrailers(Arc::clone(&polls))));
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending);
        assert_eq!(poll(&mut guard, &mut cx), Seen::Data("data".to_owned()));
        assert!(matches!(
            Pin::new(&mut guard).poll_frame(&mut cx),
            Poll::Ready(Some(Ok(frame))) if frame.trailers_ref().is_some_and(|sent| sent["x-checksum"] == "1")
        ));
        assert_eq!(
            counter.0.load(Ordering::SeqCst),
            1,
            "only the error's end so far"
        );
        assert_eq!(poll(&mut guard, &mut cx), Seen::Pending, "end withheld");
        assert_eq!(counter.0.load(Ordering::SeqCst), 2);
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);
        assert_eq!(poll(&mut guard, &mut cx), Seen::End);
        assert_eq!(
            polls.load(Ordering::SeqCst),
            4,
            "the finished body is not polled again"
        );
    }
}
