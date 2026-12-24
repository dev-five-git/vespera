//! Model test of the streaming dispatches: generated request sources, handlers,
//! response bodies, sinks, drivers and cancellations, each run checked against
//! what a few lines of model say must come out — which bytes, in which order,
//! which callback how often, and that nothing is read or kept afterwards.
//!
//! The suite runs a fixed slice of the cases.  `VESPERA_MODEL_CASES=<n>` runs
//! `n` of them (use a release build for hundreds of thousands).

use std::collections::HashMap;
use std::future::Future;
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use bytes::Bytes;
use http_body::Frame;
use http_body_util::BodyExt;
use tokio::runtime::{Builder, Runtime};
use vespera_inprocess::{RequestChunk, StreamOutcome};

/// The smallest streaming chunk size there is: frames are split and batches
/// filled up all the time.
const CHUNK: usize = 4 * 1024;
const REQUEST_CAP: usize = 48 * 1024;
const HOIST_CAP: usize = 64 * 1024;
const APP: &str = "streaming-model";

/// Deterministic pseudo-random numbers (splitmix64).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % n as u64).expect("below n")
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn size(&mut self) -> usize {
        match self.below(6) {
            0 => 1,
            1 => CHUNK,
            2 => CHUNK + 1 + self.below(2 * CHUNK),
            _ => 1 + self.below(CHUNK),
        }
    }
}

/// One answer of the request source.
#[derive(Clone, Copy, Debug)]
enum Pull {
    Data(usize),
    Empty,
    End,
    Error,
    Panic,
}

/// What the handler does with the request body before it answers.
#[derive(Clone, Copy, Debug)]
enum Handler {
    /// Read at most this many frames.
    Read(usize),
    /// Read as many, then leave the rest to a detached task.
    Detach(usize),
    /// Read as many, then panic.
    Panic(usize),
    /// Answer with the request body itself.
    Echo,
}

/// One step of the response body.
#[derive(Clone, Copy, Debug)]
enum Step {
    Data(usize),
    Empty,
    Trailers,
    Wait,
    Fail,
}

/// How the chunk sink behaves on its n-th call (counted from 1).
#[derive(Clone, Copy, Debug)]
enum Sink {
    Takes,
    Breaks(usize),
    Panics(usize),
}

/// Who polls the dispatch.
#[derive(Clone, Copy, Debug)]
enum Driver {
    /// A thread outside the multi-thread runtime (inline pulls).
    BlockOn,
    /// A task of that runtime.
    Task,
    /// The only thread of a current-thread runtime.
    CurrentThread,
    /// The shared host runtime's own driver.
    #[cfg(feature = "runtime")]
    Host,
}

#[derive(Debug)]
struct Case {
    /// `None`: a response-streaming dispatch.
    pulls: Option<Vec<Pull>>,
    declared_len: Option<usize>,
    handler: Handler,
    status: u16,
    content_type: Option<&'static str>,
    response: Vec<Step>,
    header_first: bool,
    header_panics: bool,
    sink: Sink,
    driver: Driver,
    /// Drop the dispatch future after this many polls.
    cancel_after: Option<usize>,
}

impl Case {
    fn generate(rng: &mut Rng) -> Self {
        let pulls = (!rng.one_in(4)).then(|| {
            (0..rng.below(10))
                .map(|_| match rng.below(30) {
                    0 => Pull::End,
                    1 => Pull::Error,
                    2 => Pull::Panic,
                    3..6 => Pull::Empty,
                    _ => Pull::Data(rng.size()),
                })
                .collect::<Vec<_>>()
        });
        let frames = [0, 1, 2, 3, usize::MAX, usize::MAX][rng.below(6)];
        let total = pulls.as_deref().map_or(0, |pulls| Upload::of(pulls).len);
        Self {
            declared_len: match rng.below(4) {
                0 => Some(total),
                1 => Some(rng.below(3 * CHUNK)),
                _ => None,
            },
            handler: match rng.below(10) {
                _ if pulls.is_none() => Handler::Read(frames),
                0 => Handler::Panic(frames),
                1 | 2 => Handler::Detach(frames),
                3..6 => Handler::Echo,
                _ => Handler::Read(frames),
            },
            pulls,
            status: [200, 200, 204, 500, 422, 422][rng.below(6)],
            content_type: [
                None,
                Some("application/json"),
                Some("text/event-stream"),
                Some("text/plain"),
            ][rng.below(4)],
            response: (0..rng.below(8))
                .map(|_| match rng.below(24) {
                    0 => Step::Fail,
                    1 => Step::Empty,
                    2 => Step::Trailers,
                    3..9 => Step::Wait,
                    9 => Step::Data(20 * 1024 + rng.below(30 * 1024)),
                    _ => Step::Data(rng.size()),
                })
                .collect(),
            header_first: rng.one_in(2),
            header_panics: rng.one_in(40),
            sink: match rng.below(10) {
                0 | 1 => Sink::Breaks(1 + rng.below(5)),
                2 => Sink::Panics(1 + rng.below(5)),
                _ => Sink::Takes,
            },
            driver: match rng.below(8) {
                0 => Driver::Task,
                1 => Driver::CurrentThread,
                #[cfg(feature = "runtime")]
                2 | 3 => Driver::Host,
                _ => Driver::BlockOn,
            },
            cancel_after: rng.one_in(6).then(|| rng.below(6)),
        }
    }

    /// Whether a `422` body is read before the header leaves.
    fn prefetched(&self) -> bool {
        self.status == 422 && self.content_type != Some("text/event-stream")
    }
}

/// What a request source has to say.
#[derive(Clone, Copy, Debug)]
struct Upload {
    /// Bytes up to its end.
    len: usize,
    /// Bytes of the leading pulls that fit under the request cap whole.
    fits: usize,
    clean: bool,
}

impl Upload {
    fn of(pulls: &[Pull]) -> Self {
        let (mut len, mut fits, mut clean) = (0, 0, true);
        for pull in pulls {
            match pull {
                Pull::Data(n) => {
                    len += n;
                    if len <= REQUEST_CAP {
                        fits = len;
                    }
                }
                Pull::Empty => {}
                Pull::End => break,
                Pull::Error | Pull::Panic => {
                    clean = false;
                    break;
                }
            }
        }
        Self { len, fits, clean }
    }

    /// Whether a body that is read to its end trips the request cap first.
    const fn over_the_cap(self) -> bool {
        self.len > REQUEST_CAP
    }
}

/// The bytes `at..at + len` of the test content (longer than any body here).
fn content(at: usize, len: usize) -> &'static [u8] {
    static CONTENT: LazyLock<Vec<u8>> = LazyLock::new(|| {
        (0..512 * 1024)
            .map(|i| u8::try_from(i * 31 % 251).expect("a byte"))
            .collect()
    });
    &CONTENT[at..at + len]
}

/// How a reader of the request body left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    /// Not at its end (yet).
    Open,
    Clean,
    Failed,
}

/// One run: the case and everything that was observed.
struct Run {
    id: u64,
    case: Case,
    headers: Mutex<Vec<Vec<u8>>>,
    /// Every sink call, and how many headers had been delivered by then.
    chunks: Mutex<Vec<(usize, Vec<u8>)>>,
    pulls: AtomicUsize,
    source_dropped: AtomicBool,
    closes: AtomicUsize,
    /// The dispatch returned (its producer joined).
    returned: AtomicBool,
    pulled_after_return: AtomicBool,
    read: Mutex<(Vec<u8>, Left)>,
    detached: AtomicBool,
    reader_done: AtomicBool,
}

/// What a dispatch returns: the wire of the variants that return the header, the
/// outcome of those that report one.
type Returned = (Option<Vec<u8>>, Option<StreamOutcome>);

/// How a dispatch ended: what it returned (`None` when it was dropped), or its
/// panic.
type Ended = std::thread::Result<Option<Returned>>;

static RUNS: LazyLock<Mutex<HashMap<u64, Arc<Run>>>> = LazyLock::new(Mutex::default);

/// The payload of every panic the cases ask for (the hook keeps quiet on it).
struct Asked;

impl Run {
    fn lookup(request: &Request) -> Arc<Self> {
        let id = request.headers()["x-case"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        Arc::clone(&RUNS.lock().unwrap()[&id])
    }

    /// Read up to `frames` frames of the request body.
    async fn read(&self, body: &mut Body, frames: usize) {
        for _ in 0..frames {
            let frame = body.frame().await;
            let ended = !matches!(frame, Some(Ok(_)));
            {
                let mut read = self.read.lock().unwrap();
                match frame {
                    Some(Ok(frame)) => {
                        let data = frame.into_data().expect("no trailers");
                        assert!((1..=CHUNK).contains(&data.len()), "{} bytes", data.len());
                        read.0.extend_from_slice(&data);
                    }
                    Some(Err(_)) => read.1 = Left::Failed,
                    None => read.1 = Left::Clean,
                }
            }
            if ended {
                // It stays at that end, whoever asks again.
                let again = body.frame().await;
                let left = self.read.lock().unwrap().1;
                assert_eq!(matches!(again, Some(Err(_))), left == Left::Failed);
                assert_eq!(again.is_none(), left == Left::Clean);
                return;
            }
        }
    }

    fn sink(self: &Arc<Self>) -> impl FnMut(&[u8]) -> ControlFlow<()> + Send + 'static {
        let run = Arc::clone(self);
        move |chunk: &[u8]| {
            let headers = run.headers.lock().unwrap().len();
            let call = {
                let mut chunks = run.chunks.lock().unwrap();
                chunks.push((headers, chunk.to_vec()));
                chunks.len()
            };
            match run.case.sink {
                Sink::Breaks(at) if at == call => ControlFlow::Break(()),
                Sink::Panics(at) if at == call => panic_any(Asked),
                _ => ControlFlow::Continue(()),
            }
        }
    }

    fn header(self: &Arc<Self>) -> impl FnMut(&[u8]) + Send + 'static {
        let run = Arc::clone(self);
        move |header: &[u8]| {
            run.headers.lock().unwrap().push(header.to_vec());
            if run.case.header_panics {
                panic_any(Asked);
            }
        }
    }

    fn close(self: &Arc<Self>) -> impl FnOnce() + Send + 'static {
        let run = Arc::clone(self);
        move || {
            run.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn source(self: &Arc<Self>) -> impl FnMut() -> RequestChunk + Send + 'static {
        /// Tells the run that the host closure is gone.
        struct Source(Arc<Run>);
        impl Drop for Source {
            fn drop(&mut self) {
                self.0.source_dropped.store(true, Ordering::SeqCst);
            }
        }
        let source = Source(Arc::clone(self));
        let (mut next, mut at) = (0, 0);
        move || {
            let run = &source.0;
            run.pulls.fetch_add(1, Ordering::SeqCst);
            if run.returned.load(Ordering::SeqCst) {
                run.pulled_after_return.store(true, Ordering::SeqCst);
            }
            let pull = run.case.pulls.as_ref().unwrap().get(next).copied();
            next += 1;
            match pull.unwrap_or(Pull::End) {
                Pull::Data(len) => {
                    at += len;
                    RequestChunk::Data(content(at - len, len).to_vec())
                }
                Pull::Empty => RequestChunk::Data(Vec::new()),
                Pull::End => RequestChunk::End,
                Pull::Error => RequestChunk::Error,
                Pull::Panic => panic_any(Asked),
            }
        }
    }

    fn request(&self) -> Vec<u8> {
        let length = self
            .case
            .declared_len
            .map(|len| format!(r#","content-length":"{len}""#))
            .unwrap_or_default();
        let header = format!(
            r#"{{"v":1,"method":"POST","path":"/","app":"{APP}","headers":{{"x-case":"{}"{length}}}}}"#,
            self.id
        );
        let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        wire.extend_from_slice(header.as_bytes());
        if self.case.pulls.is_none() {
            wire.extend_from_slice(b"a buffered request body");
        }
        wire
    }

    /// The dispatch itself.
    async fn dispatch(self: Arc<Self>) -> Returned {
        let input = self.request();
        match (self.case.pulls.is_some(), self.case.header_first) {
            (false, false) => {
                let sink = self.sink();
                let (wire, outcome) =
                    vespera_inprocess::dispatch_streaming_with_outcome_async(input, sink).await;
                (Some(wire), Some(outcome))
            }
            (false, true) => {
                let (header, sink) = (self.header(), self.sink());
                let outcome =
                    vespera_inprocess::dispatch_streaming_with_header_async(input, header, sink)
                        .await;
                (None, Some(outcome))
            }
            (true, false) => {
                let wire = vespera_inprocess::dispatch_bidirectional_streaming_closing(
                    input,
                    self.source(),
                    self.sink(),
                    self.close(),
                );
                (Some(wire.await), None)
            }
            (true, true) => {
                let outcome =
                    vespera_inprocess::dispatch_bidirectional_streaming_with_header_closing(
                        input,
                        self.source(),
                        self.sink(),
                        self.header(),
                        self.close(),
                    );
                (None, Some(outcome.await))
            }
        }
    }
}

/// Polls `future` at most `polls` times: `None` when it was dropped unfinished.
async fn cancelled_after<F: Future>(future: F, polls: Option<usize>) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut left = polls.unwrap_or(usize::MAX);
    std::future::poll_fn(move |cx| {
        if left == 0 {
            return Poll::Ready(None);
        }
        left -= 1;
        future.as_mut().poll(cx).map(Some)
    })
    .await
}

/// The response body of the scripted handlers.
struct Scripted {
    run: Arc<Run>,
    next: usize,
    at: usize,
}

impl http_body::Body for Scripted {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let step = self.run.case.response.get(self.next).copied();
        self.next += 1;
        let frame = match step {
            None => return Poll::Ready(None),
            Some(Step::Wait) => {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Some(Step::Fail) => return Poll::Ready(Some(Err(std::io::Error::other("asked for")))),
            Some(Step::Data(len)) => {
                self.at += len;
                Frame::data(Bytes::from_static(content(self.at - len, len)))
            }
            Some(Step::Empty) => Frame::data(Bytes::new()),
            Some(Step::Trailers) => Frame::trailers(http::HeaderMap::new()),
        };
        Poll::Ready(Some(Ok(frame)))
    }
}

async fn handle(request: Request) -> Response {
    let run = Run::lookup(&request);
    let mut body = request.into_body();
    let mut echo = None;
    match run.case.handler {
        // The buffered request body of a response-streaming dispatch.
        _ if run.case.pulls.is_none() => {
            let body = body.collect().await.expect("a buffered body").to_bytes();
            assert_eq!(body, "a buffered request body");
        }
        Handler::Read(frames) => run.read(&mut body, frames).await,
        Handler::Panic(frames) => {
            run.read(&mut body, frames).await;
            panic_any(Asked);
        }
        Handler::Detach(frames) => {
            run.read(&mut body, frames).await;
            if run.read.lock().unwrap().1 == Left::Open {
                run.detached.store(true, Ordering::SeqCst);
                let run = Arc::clone(&run);
                tokio::spawn(async move {
                    run.read(&mut body, usize::MAX).await;
                    drop(body);
                    run.reader_done.store(true, Ordering::SeqCst);
                });
            }
        }
        Handler::Echo => echo = Some(body),
    }
    let mut response = Response::builder().status(run.case.status);
    if let Some(content_type) = run.case.content_type {
        response = response.header("content-type", content_type);
    }
    let body = echo.unwrap_or_else(|| {
        Body::new(Scripted {
            run: Arc::clone(&run),
            next: 0,
            at: 0,
        })
    });
    response.body(body).expect("a response")
}

/// One response the model allows.
#[derive(Debug)]
struct Expected {
    status: u16,
    body: Vec<u8>,
    /// Body bytes that come out for certain unless the sink stops.
    least: usize,
    end: StreamOutcome,
    /// A response made up by the engine before any header left.
    synthesized: bool,
}

impl Expected {
    fn error(status: u16, message: &str) -> Self {
        Self {
            status,
            body: message.as_bytes().to_vec(),
            least: message.len(),
            end: StreamOutcome::Complete,
            synthesized: true,
        }
    }
}

/// What may come out of `run`, given how its handler left the request body.
fn expected(run: &Run) -> Vec<Expected> {
    let case = &run.case;
    let too_large = || {
        Expected::error(
            413,
            &format!(
                "streaming request body exceeds configured maximum of {REQUEST_CAP} bytes \
                 (VESPERA_MAX_STREAMING_REQUEST_BYTES)"
            ),
        )
    };
    let upload = case.pulls.as_deref().map(Upload::of);
    let mut out = Vec::new();
    if upload.is_some_and(Upload::over_the_cap) {
        let tripped = run.read.lock().unwrap().1 == Left::Failed;
        if tripped && !matches!(case.handler, Handler::Echo) {
            out.push(too_large());
            if !run.detached.load(Ordering::SeqCst) {
                return out;
            }
        }
    }

    // The response body: how much there is of it, and whether it ends cleanly.
    let (mut least, mut len) = (0, 0);
    let mut end = StreamOutcome::Complete;
    if let (Handler::Echo, Some(upload)) = (case.handler, upload) {
        len = upload.len.min(REQUEST_CAP);
        // A pull that trips the cap is refused whole or from the piece on that
        // does: which one depends on the path it took.
        least = if upload.over_the_cap() {
            upload.fits
        } else {
            len
        };
        if !upload.clean || upload.over_the_cap() {
            end = StreamOutcome::BodyError;
        }
    } else {
        for step in &case.response {
            match step {
                Step::Data(n) => len += n,
                Step::Fail => {
                    end = StreamOutcome::BodyError;
                    break;
                }
                Step::Empty | Step::Trailers | Step::Wait => {}
            }
            least = len;
        }
    }
    if case.prefetched() && end == StreamOutcome::BodyError && len <= HOIST_CAP {
        // The failure is found before the header left.
        out.push(Expected::error(500, "response body stream error"));
        return out;
    }
    out.push(Expected {
        status: case.status,
        body: content(0, len).to_vec(),
        least,
        end,
        synthesized: false,
    });
    out
}

/// The status and the body of a wire response.
fn decode(wire: &[u8]) -> (u16, &[u8]) {
    let (len, rest) = wire.split_first_chunk::<4>().expect("a length prefix");
    let (header, body) = rest.split_at(u32::from_be_bytes(*len) as usize);
    let header: serde_json::Value = serde_json::from_slice(header).expect("a JSON header");
    let status = header["status"].as_u64().expect("a status");
    (u16::try_from(status).unwrap(), body)
}

/// Whether what the run delivered is `expected`.
fn delivered(run: &Run, expected: &Expected, returned: &Returned) -> Result<(), String> {
    let case = &run.case;
    let chunks = run.chunks.lock().unwrap();
    let body: Vec<u8> = chunks.iter().flat_map(|(_, chunk)| chunk.clone()).collect();
    let stopped = matches!(case.sink, Sink::Breaks(at) if at == chunks.len());
    let outcome = if stopped {
        StreamOutcome::SinkStopped
    } else {
        expected.end
    };
    let ensure = |ok: bool, what: &str| ok.then_some(()).ok_or_else(|| what.to_owned());

    if case.header_first {
        ensure(returned.1 == Some(outcome), "the outcome")?;
        let headers = run.headers.lock().unwrap();
        ensure(headers.len() == 1, "one header")?;
        let (status, tail) = decode(&headers[0]);
        ensure(status == expected.status && tail.is_empty(), "the header")?;
        ensure(
            chunks.iter().all(|(headers, _)| *headers == 1),
            "header first",
        )?;
        let twice = chunks
            .windows(2)
            .any(|two| two[0].1.is_empty() && two[1].1.is_empty());
        ensure(!twice, "a hint follows something to flush")?;
        ensure(expected.body.starts_with(&body), "a prefix of the body")?;
        return ensure(stopped || body.len() >= expected.least, "the whole body");
    }

    ensure(
        chunks.iter().all(|(_, chunk)| !chunk.is_empty()),
        "no hints",
    )?;
    let (status, tail) = decode(returned.0.as_deref().expect("the wire is returned"));
    if expected.synthesized {
        ensure(
            chunks.is_empty() && !stopped,
            "no chunk of an error response",
        )?;
        ensure(
            status == expected.status && tail == expected.body,
            "the error response",
        )?;
        return ensure(
            returned.1.is_none_or(|got| got == StreamOutcome::Complete),
            "whole",
        );
    }
    ensure(expected.body.starts_with(&body), "a prefix of the body")?;
    ensure(stopped || body.len() >= expected.least, "the whole body")?;
    let truncated: Option<&[u8]> = match outcome {
        StreamOutcome::Complete => None,
        StreamOutcome::BodyError => Some(b"response body stream error"),
        StreamOutcome::SinkStopped => Some(b"response body sink stopped before completion"),
    };
    ensure(
        (status, tail) == truncated.map_or((expected.status, &[][..]), |message| (500, message)),
        "the returned wire",
    )?;
    // A failure before the first chunk truncated nothing.
    let outcome = if chunks.is_empty() {
        StreamOutcome::Complete
    } else {
        outcome
    };
    ensure(returned.1.is_none_or(|got| got == outcome), "the outcome")
}

/// What a dispatch that was dropped or panicked delivered: at most one header,
/// before any chunk, then the beginning of a body it could have delivered.
fn cut_short(run: &Run) {
    let headers = run.headers.lock().unwrap().len();
    let chunks = run.chunks.lock().unwrap();
    assert!(headers <= 1);
    assert!(
        chunks
            .iter()
            .all(|(before, _)| *before == usize::from(run.case.header_first))
    );
    let body: Vec<u8> = chunks.iter().flat_map(|(_, chunk)| chunk.clone()).collect();
    assert!(
        expected(run)
            .iter()
            .any(|expected| expected.body.starts_with(&body)),
        "bytes of another body"
    );
}

/// The reader's side: a prefix of the upload, and a clean end only at the end
/// of a clean one.
fn check_reader(run: &Run) {
    let Some(upload) = run.case.pulls.as_deref().map(Upload::of) else {
        return;
    };
    let read = run.read.lock().unwrap();
    assert!(content(0, upload.len).starts_with(&read.0), "bytes read");
    assert!(read.0.len() <= REQUEST_CAP, "past the request cap");
    let clean = upload.clean && !upload.over_the_cap();
    match read.1 {
        Left::Clean => assert!(clean && read.0.len() == upload.len, "a clean end"),
        // A body that outlived its dispatch fails wherever it is.
        Left::Failed => assert!(!clean || run.detached.load(Ordering::SeqCst), "a failure"),
        Left::Open => {}
    }
}

/// Waits for a flag another thread is about to set.
fn wait_for(flag: &AtomicBool, what: &str) {
    let start = Instant::now();
    while !flag.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// What came out is what the model allows for this way to end.
fn check_verdict(run: &Run, result: Ended) {
    let calls = run.chunks.lock().unwrap().len();
    let sink_panicked = matches!(run.case.sink, Sink::Panics(at) if at == calls);
    let headers = run.headers.lock().unwrap().len();
    let header_panicked = run.case.header_panics && headers == 1;
    match result {
        Ok(Some(returned)) => {
            assert!(
                !sink_panicked && !header_panicked,
                "a callback panic is lost"
            );
            let handler_panics = matches!(run.case.handler, Handler::Panic(_));
            assert!(
                !handler_panics || run.case.pulls.is_none(),
                "a handler panic is lost"
            );
            let expected = expected(run);
            let verdicts: Vec<_> = expected
                .iter()
                .map(|expected| delivered(run, expected, &returned))
                .collect();
            assert!(
                verdicts.iter().any(Result::is_ok),
                "{verdicts:?}\nreturned {:?} {:?}\nof {expected:?}\nread {:?}",
                returned.0.as_deref().map(String::from_utf8_lossy),
                returned.1,
                run.read.lock().unwrap().1
            );
        }
        Ok(None) => cut_short(run),
        Err(_) => {
            let handler_panicked = matches!(run.case.handler, Handler::Panic(_)) && headers == 0;
            assert!(
                sink_panicked || header_panicked || handler_panicked,
                "an unasked panic"
            );
            cut_short(run);
        }
    }
}

fn run_case(id: u64, shared: &Runtime, own: &Runtime) {
    let case = Case::generate(&mut Rng(id));
    let run = Arc::new(Run {
        id,
        case,
        headers: Mutex::default(),
        chunks: Mutex::default(),
        pulls: AtomicUsize::new(0),
        source_dropped: AtomicBool::new(false),
        closes: AtomicUsize::new(0),
        returned: AtomicBool::new(false),
        pulled_after_return: AtomicBool::new(false),
        read: Mutex::new((Vec::new(), Left::Open)),
        detached: AtomicBool::new(false),
        reader_done: AtomicBool::new(false),
    });
    RUNS.lock().unwrap().insert(id, Arc::clone(&run));

    let started = Instant::now();
    let dispatch = cancelled_after(Arc::clone(&run).dispatch(), run.case.cancel_after);
    let result = match run.case.driver {
        Driver::BlockOn => catch_unwind(AssertUnwindSafe(|| shared.block_on(dispatch))),
        Driver::Task => shared
            .block_on(shared.spawn(dispatch))
            .map_err(tokio::task::JoinError::into_panic),
        Driver::CurrentThread => catch_unwind(AssertUnwindSafe(|| own.block_on(dispatch))),
        #[cfg(feature = "runtime")]
        Driver::Host => catch_unwind(AssertUnwindSafe(|| {
            vespera_inprocess::runtime::block_on_shared_runtime(dispatch)
                .expect("the shared runtime")
        })),
    };
    // A producer the scheduler left out for the whole join grace is detached.
    let joined = started.elapsed() < vespera_inprocess::REQUEST_PRODUCER_JOIN_GRACE / 2;
    if joined && matches!(result, Ok(Some(_))) {
        run.returned.store(true, Ordering::SeqCst);
    }

    // A reader left behind comes to its end, and the host closure is let go.
    if run.detached.load(Ordering::SeqCst) {
        if matches!(run.case.driver, Driver::CurrentThread) {
            own.block_on(async {
                while !run.reader_done.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_micros(100)).await;
                }
            });
        }
        wait_for(&run.reader_done, "a detached reader never ends");
    }
    // (A dispatch that was never polled took no closure.)
    if run.case.pulls.is_some() && run.case.cancel_after != Some(0) {
        wait_for(&run.source_dropped, "the host closure is leaked");
    }

    check_reader(&run);
    let (pulls, closes) = (
        run.pulls.load(Ordering::SeqCst),
        run.closes.load(Ordering::SeqCst),
    );
    assert!(closes <= 1, "closed {closes} times");
    assert!(
        pulls == 0 || closes == 1,
        "pulled {pulls} times, never closed"
    );
    let untouched = matches!(run.case.handler, Handler::Read(0) | Handler::Panic(0));
    assert!(
        !untouched || pulls + closes == 0,
        "nobody asked for the body"
    );
    assert!(
        !run.pulled_after_return.load(Ordering::SeqCst),
        "pulled after the return"
    );

    check_verdict(&run, result);
    RUNS.lock().unwrap().remove(&id);
}

#[test]
fn streaming_dispatches_behave_like_the_model() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !info.payload().is::<Asked>() {
            default_hook(info);
        }
    }));
    assert!(vespera_inprocess::set_streaming_chunk_bytes(CHUNK));
    assert!(vespera_inprocess::set_streaming_channel_capacity(2));
    assert!(vespera_inprocess::set_streaming_inline_pulls(8));
    assert!(vespera_inprocess::set_max_streaming_request_bytes(
        REQUEST_CAP
    ));
    // Fewer slots than uploads at a time: some wait for one.
    assert!(vespera_inprocess::set_max_streaming_request_producers(2));
    vespera_inprocess::register_app_named(APP, || Router::new().fallback(handle));

    let cases = std::env::var("VESPERA_MODEL_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(3_000);
    let shared = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let next = std::sync::atomic::AtomicU64::new(0);
    let failure = Mutex::new(None);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let own = Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a runtime");
                loop {
                    let id = next.fetch_add(1, Ordering::Relaxed);
                    if id >= cases {
                        return;
                    }
                    let run = catch_unwind(AssertUnwindSafe(|| run_case(id, &shared, &own)));
                    if run.is_err() {
                        next.store(cases, Ordering::Relaxed);
                        let mut failure = failure.lock().unwrap_or_else(PoisonError::into_inner);
                        let first = failure.is_none_or(|failed| id < failed);
                        if first {
                            *failure = Some(id);
                        }
                    }
                }
            });
        }
    });
    let failure = failure.into_inner().unwrap_or_else(PoisonError::into_inner);
    if let Some(id) = failure {
        panic!("case {id}: {:#?}", Case::generate(&mut Rng(id)));
    }
}
