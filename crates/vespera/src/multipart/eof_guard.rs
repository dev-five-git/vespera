//! [`EofGuard`]: a request body that never reports its end in the same breath
//! as its last data.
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
//! The guard removes the trigger: an end of stream that directly follows a
//! data frame (no `Pending` between them) is withheld for one poll — the
//! guard answers `Pending`, having woken the task, and reports the end on
//! the next poll.  multer then parses what it holds before it learns that
//! the stream ended, which is the order every other stage already assumes.
//! A stream that ends without having just delivered data ends at once, so a
//! truly incomplete body is still reported as such.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use http_body::{Frame, SizeHint};

/// Where the guard is between two polls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// The last poll answered `Pending` (or there was none).
    Waiting,
    /// The last poll answered a frame.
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
}

impl EofGuard {
    pub(super) const fn new(inner: Body) -> Self {
        Self {
            inner,
            state: State::Waiting,
        }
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
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(frame)) => {
                self.state = State::Delivered;
                Poll::Ready(Some(frame))
            }
            Poll::Ready(None) if self.state == State::Delivered => {
                self.state = State::EndWithheld;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            Poll::Ready(None) => {
                self.state = State::Ended;
                Poll::Ready(None)
            }
            Poll::Pending => {
                self.state = State::Waiting;
                Poll::Pending
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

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

    /// An end right after data is withheld for one poll (with a wake-up, so
    /// the task comes back for it); an end after a `Pending`, or of an empty
    /// body, is reported at once; the end is reported again when asked again.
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

        let mut guard = EofGuard::new(Body::empty());
        assert_eq!(guard.size_hint().exact(), Some(0));
        assert_eq!(poll(&mut guard, &mut cx), Seen::End, "an empty body");
        assert_eq!(counter.0.load(Ordering::SeqCst), 1, "no further wake-up");
    }
}
