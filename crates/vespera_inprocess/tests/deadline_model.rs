//! Model check of the dispatch deadline (`set_dispatch_timeout`) on a paused
//! clock. A generated response pauses before its head, before each body frame
//! and before its end. Every delivery is compared with the script, in what it
//! answers and in the (virtual) time it takes:
//!
//! - the buffered dispatch and the direct write: the answer, or a `504` at the
//!   deadline;
//! - a resumed direct write: a deadline of its own, from its call;
//! - the header-first stream, and a kept answer that is streamed: a deadline up
//!   to the header (which a `422` body precedes), none after it;
//! - the text envelope: no deadline;
//! - all of them: the handler and its body are gone once the answer is given.
//!
//! One test in this binary: the deadline is process-wide.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use http_body::{Frame, SizeHint};
use tokio::time::{Instant, Sleep, sleep};
use vespera_inprocess::{
    DirectWriteResult, PendingDirectResponse, RequestEnvelope, ResumableDirectWrite, StreamOutcome,
    dispatch_from_bytes_async, dispatch_into_async, dispatch_into_async_borrowed_resumable,
    dispatch_streaming_with_header_async, dispatch_typed, register_app, set_dispatch_timeout,
};

const WIRE: &[u8] = b"\0\0\0\x21{\"v\":1,\"method\":\"GET\",\"path\":\"/\"}";

/// The deadline in milliseconds, like every time below.
const DEADLINE: u64 = 1000;

/// The pauses of a script. No sum of up to nine of them is `DEADLINE`, so no
/// answer is a tie.
const PAUSES: [u64; 6] = [0, 30, 330, 700, 990, 1010];

/// One read of a body: the pause before it, then a frame of this length, or
/// (`None`) the end.
type Read = (u64, Option<usize>);

#[derive(Clone, Debug)]
struct Script {
    status: u16,
    /// The pause before the response head.
    head: u64,
    reads: Vec<Read>,
    /// Whether the body announces its length.
    exact: bool,
}

impl Script {
    fn body_len(&self) -> usize {
        self.reads.iter().filter_map(|read| read.1).sum()
    }

    /// The time the reads from `next` on take.
    fn rest(&self, next: usize) -> u64 {
        self.reads[next..].iter().map(|read| read.0).sum()
    }

    /// The same response without a pause.
    fn hurried(&self) -> Self {
        Self {
            head: 0,
            reads: self.reads.iter().map(|&(_, read)| (0, read)).collect(),
            ..self.clone()
        }
    }
}

/// Counts what a request keeps alive.
struct Live;

static LIVE: AtomicUsize = AtomicUsize::new(0);

impl Live {
    fn new() -> Self {
        LIVE.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Paced {
    reads: VecDeque<Read>,
    exact: bool,
    pause: Option<Pin<Box<Sleep>>>,
    _live: Live,
}

impl http_body::Body for Paced {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let Some(&(pause, read)) = self.reads.front() else {
            return Poll::Ready(None);
        };
        if pause > 0 {
            let pause = Duration::from_millis(pause);
            let pause = self.pause.get_or_insert_with(|| Box::pin(sleep(pause)));
            ready!(pause.as_mut().poll(cx));
            self.pause = None;
        }
        self.reads.pop_front();
        Poll::Ready(read.map(|len| Ok(Frame::data(vec![b'x'; len].into()))))
    }

    fn size_hint(&self) -> SizeHint {
        let left: usize = self.reads.iter().filter_map(|read| read.1).sum();
        if self.exact {
            SizeHint::with_exact(u64::try_from(left).unwrap())
        } else {
            SizeHint::default()
        }
    }
}

thread_local! {
    static SCRIPT: RefCell<Option<Script>> = const { RefCell::new(None) };
}

async fn answer() -> Response {
    let live = Live::new();
    let script = SCRIPT.with_borrow(Clone::clone).unwrap();
    if script.head > 0 {
        sleep(Duration::from_millis(script.head)).await;
    }
    let body = Paced {
        reads: script.reads.into(),
        exact: script.exact,
        pause: None,
        _live: live,
    };
    let response = Response::builder().status(script.status);
    response.body(Body::new(body)).unwrap()
}

fn router() -> Router {
    Router::new().route("/", get(answer))
}

/// `SplitMix64`: deterministic cases.
struct Rng(u64);

impl Rng {
    fn pick(&mut self, len: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % len as u64).unwrap()
    }

    /// Short pauses come up more often: most answers are to be in time.
    fn pause(&mut self) -> u64 {
        let longest = [2, 2, 3, PAUSES.len()][self.pick(4)];
        PAUSES[self.pick(longest)]
    }

    fn script(&mut self) -> Script {
        let frames = self.pick(5);
        let mut reads = Vec::new();
        for _ in 0..frames {
            reads.push((self.pause(), Some([0, 1, 40, 300][self.pick(4)])));
        }
        reads.push((self.pause(), None));
        Script {
            status: [200, 200, 200, 422][self.pick(4)],
            head: self.pause(),
            reads,
            exact: self.pick(2) == 0,
        }
    }
}

fn status(wire: &[u8]) -> u16 {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    u16::try_from(header["status"].as_u64().unwrap()).unwrap()
}

/// What a direct write into some buffer ends with.
enum Written {
    Whole,
    Late,
    /// It does not fit: `held` bytes are read, the reads from `next` on are not.
    Full {
        held: usize,
        next: usize,
    },
}

/// How often each kind of answer came up.
type Seen = BTreeMap<&'static str, usize>;

/// The kinds the generator must reach.
const KINDS: [&str; 7] = [
    "in time",
    "late head",
    "late body",
    "resumed",
    "resumed past the first deadline",
    "late when resumed",
    "streamed past the deadline",
];

/// One script through every delivery.
struct Check<'a> {
    script: &'a Script,
    /// The answer of the same response without a pause.
    whole: Vec<u8>,
    header_len: usize,
    seen: &'a mut Seen,
}

impl Check<'_> {
    fn note(&mut self, kind: &'static str) {
        *self.seen.entry(kind).or_default() += 1;
    }

    /// The model of one direct write into `k` bytes, called `clock` before the
    /// first of the reads from `next` on, with `held` bytes read so far:
    /// its end, and when it comes.
    fn write(&self, mut clock: u64, mut held: usize, mut next: usize, k: usize) -> (Written, u64) {
        let reads = &self.script.reads;
        if clock > DEADLINE {
            return (Written::Late, DEADLINE);
        }
        if self.script.status == 422 && next == 0 {
            // Read whole ahead of its header, for the hoisted errors.
            clock += self.script.rest(0);
            held = self.whole.len();
            next = reads.len();
        }
        let announced = if self.script.exact {
            self.whole.len()
        } else {
            held
        };
        if clock <= DEADLINE && held.max(announced) > k {
            return (Written::Full { held, next }, clock);
        }
        while clock <= DEADLINE && next < reads.len() {
            let (pause, read) = reads[next];
            clock += pause;
            held += read.unwrap_or(0);
            next += 1;
            if clock <= DEADLINE && held > k {
                return (Written::Full { held, next }, clock);
            }
        }
        if clock > DEADLINE {
            (Written::Late, DEADLINE)
        } else {
            (Written::Whole, clock)
        }
    }

    /// The wire answer `got`, which took from `start` until now, is the whole
    /// one after `total`, or a `504` at the deadline.
    fn in_time(&self, got: &[u8], start: Instant, total: u64) {
        assert_eq!(took(start), total.min(DEADLINE));
        if total > DEADLINE {
            assert_eq!(status(got), 504);
        } else {
            assert_eq!(got, self.whole);
        }
        assert_eq!(LIVE.load(Ordering::Relaxed), 0, "something is left alive");
    }

    async fn buffered(&mut self) {
        let start = Instant::now();
        let got = dispatch_from_bytes_async(WIRE.to_vec()).await;
        let total = self.script.head + self.script.rest(0);
        self.in_time(&got, start, total);
        self.note(match self.script.head {
            _ if total < DEADLINE => "in time",
            ..DEADLINE => "late body",
            _ => "late head",
        });
    }

    async fn text(&self) {
        let start = Instant::now();
        let request = RequestEnvelope {
            method: "GET".to_owned(),
            path: "/".to_owned(),
            ..RequestEnvelope::default()
        };
        let got = dispatch_typed(router(), &request).await;
        assert_eq!(got.status, self.script.status);
        assert_eq!(got.body.len(), self.script.body_len());
        assert_eq!(took(start), self.script.head + self.script.rest(0));
    }

    async fn streamed(&self) {
        let start = Instant::now();
        let got = RefCell::new(Vec::new());
        let outcome = dispatch_streaming_with_header_async(
            WIRE.to_vec(),
            |header| got.borrow_mut().extend_from_slice(header),
            |chunk| {
                got.borrow_mut().extend_from_slice(chunk);
                ControlFlow::Continue(())
            },
        )
        .await;
        assert_eq!(outcome, StreamOutcome::Complete);
        let total = self.script.head + self.script.rest(0);
        let header = if self.script.status == 422 {
            total
        } else {
            self.script.head
        };
        if header > DEADLINE {
            self.in_time(&got.into_inner(), start, header);
        } else {
            assert_eq!(got.into_inner(), self.whole);
            assert_eq!(took(start), total);
        }
    }

    /// The legacy direct write: an overflow drains the rest to count it.
    async fn direct(&self, k: usize) {
        let start = Instant::now();
        let mut out = vec![0; k];
        let got = dispatch_into_async(WIRE.to_vec(), &mut out).await;
        let (mut written, mut clock) = self.write(self.script.head, self.header_len, 0, k);
        if let Written::Full { next, .. } = written {
            if !self.script.exact {
                clock += self.script.rest(next);
            }
            if clock > DEADLINE {
                (written, clock) = (Written::Late, DEADLINE);
            }
        }
        assert_eq!(took(start), clock);
        match (got, written) {
            (DirectWriteResult::Complete(n), Written::Whole) => assert_eq!(out[..n], self.whole),
            (DirectWriteResult::Complete(n), Written::Late) => assert_eq!(status(&out[..n]), 504),
            (DirectWriteResult::Overflow(n), Written::Late) => assert!(n > k),
            (DirectWriteResult::Overflow(n), Written::Full { .. }) => {
                assert_eq!(n, self.whole.len());
            }
            (got, _) => panic!("{got:?} into {k}"),
        }
        assert_eq!(LIVE.load(Ordering::Relaxed), 0, "something is left alive");
    }

    /// The resumable direct write into `k` bytes, then into whatever each
    /// overflow asks for; each write has a deadline of its own.
    async fn resumed(&mut self, k: usize) {
        let mut start = Instant::now();
        let mut out = vec![0; k];
        let mut got = dispatch_into_async_borrowed_resumable(WIRE, &mut out).await;
        let mut model = self.write(self.script.head, self.header_len, 0, k);
        let mut spent = 0;
        loop {
            assert_eq!(took(start), model.1);
            spent += model.1;
            let resumed = spent != model.1;
            let (held, next) = match model.0 {
                Written::Full { held, next } => (held, next),
                Written::Late => {
                    let late = whole(got, &mut out).await;
                    assert_eq!(status(&late), 504);
                    if resumed {
                        self.note("late when resumed");
                    }
                    break;
                }
                Written::Whole => {
                    assert_eq!(whole(got, &mut out).await, self.whole);
                    if resumed {
                        self.note("resumed");
                    }
                    if spent > DEADLINE {
                        self.note("resumed past the first deadline");
                    }
                    break;
                }
            };
            let pending = overflow(got);
            let unread = next < self.script.reads.len();
            let need = pending.required_bytes();
            if unread && !self.script.exact {
                assert_eq!(need, held + 1);
            } else {
                assert_eq!(need, self.whole.len());
            }
            out = vec![0; need];
            start = Instant::now();
            got = pending.write_into(&mut out).await;
            model = self.write(0, held, next, need);
        }
        assert_eq!(LIVE.load(Ordering::Relaxed), 0, "something is left alive");
    }

    /// The answer kept by an overflow of `k` bytes, streamed instead.
    async fn overflow_streamed(&mut self, k: usize) {
        let mut out = vec![0; k];
        let got = dispatch_into_async_borrowed_resumable(WIRE, &mut out).await;
        let model = self.write(self.script.head, self.header_len, 0, k).0;
        let Written::Full { next, .. } = model else {
            return;
        };
        let start = Instant::now();
        let bytes = RefCell::new(Vec::new());
        let outcome = overflow(got)
            .stream(
                |header| bytes.borrow_mut().extend_from_slice(header),
                |chunk| {
                    bytes.borrow_mut().extend_from_slice(chunk);
                    ControlFlow::Continue(())
                },
            )
            .await;
        assert_eq!(outcome, StreamOutcome::Complete);
        assert_eq!(bytes.into_inner(), self.whole);
        assert_eq!(took(start), self.script.rest(next));
        if self.script.rest(next) > DEADLINE {
            self.note("streamed past the deadline");
        }
        assert_eq!(LIVE.load(Ordering::Relaxed), 0, "something is left alive");
    }
}

/// Milliseconds since `start` on the paused clock.
fn took(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap()
}

fn overflow(got: ResumableDirectWrite) -> PendingDirectResponse {
    match got {
        ResumableDirectWrite::Overflow(pending) => pending,
        ResumableDirectWrite::Complete(n) => panic!("{n} bytes are a complete answer"),
    }
}

/// The bytes of an answer that is ready, though perhaps too large for `out`.
async fn whole(got: ResumableDirectWrite, out: &mut [u8]) -> Vec<u8> {
    match got {
        ResumableDirectWrite::Complete(n) => out[..n].to_vec(),
        ResumableDirectWrite::Overflow(pending) => {
            assert!(pending.is_exact());
            let mut out = vec![0; pending.required_bytes()];
            let written = pending.write_into(&mut out).await;
            assert!(matches!(written, ResumableDirectWrite::Complete(n) if n == out.len()));
            out
        }
    }
}

async fn check(script: &Script, seen: &mut Seen) {
    SCRIPT.set(Some(script.hurried()));
    let whole = dispatch_from_bytes_async(WIRE.to_vec()).await;
    SCRIPT.set(Some(script.clone()));
    let mut check = Check {
        script,
        header_len: whole.len() - script.body_len(),
        whole,
        seen,
    };
    assert_eq!(status(&check.whole), script.status);
    check.buffered().await;
    check.text().await;
    check.streamed().await;
    for k in [0, check.header_len, check.header_len + 41, 4096] {
        check.direct(k).await;
        check.resumed(k).await;
        check.overflow_streamed(k).await;
    }
}

#[test]
fn every_delivery_keeps_its_deadline() {
    assert!(set_dispatch_timeout(Duration::from_millis(DEADLINE)));
    register_app(router);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let mut rng = Rng(0xDEAD);
    let mut seen = Seen::default();
    for case in 0..500 {
        let script = rng.script();
        let run = std::panic::AssertUnwindSafe(|| runtime.block_on(check(&script, &mut seen)));
        if let Err(panic) = std::panic::catch_unwind(run) {
            eprintln!("case {case}: {script:?}");
            std::panic::resume_unwind(panic);
        }
    }
    for kind in KINDS {
        assert!(seen.get(kind) >= Some(&10), "{kind}: {seen:?}");
    }
}
