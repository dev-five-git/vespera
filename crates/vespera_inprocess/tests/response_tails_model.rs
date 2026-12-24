//! Model check of the response tails. A generated response (status, body
//! frames, pauses, trailers, a failing body, every kind of size hint) goes
//! through the buffered dispatch, the text envelope, the direct write into
//! `out` buffers of every interesting size, the resumed direct write and both
//! header-first streams. Each delivery is compared with the script and with the
//! others:
//!
//! - a complete answer is the buffered answer, byte for byte, in one piece or
//!   apart from its header;
//! - a body that fails or passes the cap is a `500`, never a shorter success;
//! - an overflow asks for more than it was given, for the exact size when that
//!   is knowable, and following it ends;
//! - a stream carries the whole body (it has no cap) or reports a truncation.
//!
//! One test in this binary: the response cap is process-wide.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use axum::routing::get;
use bytes::Bytes;
use http::HeaderMap;
use http_body::{Frame, SizeHint};
use serde_json::Value;
use vespera_inprocess::{
    __WireResponse as WireResponse, __dispatch_apart as dispatch_apart, DirectWriteResult,
    RequestEnvelope, ResumableDirectWrite, StreamOutcome, dispatch_from_bytes_async,
    dispatch_into_async, dispatch_into_async_borrowed, dispatch_into_async_borrowed_resumable,
    dispatch_streaming_with_header_async, dispatch_typed, register_app,
    set_max_buffered_response_bytes,
};

const CAP: usize = 100;
const WIRE: &[u8] = b"\0\0\0\x21{\"v\":1,\"method\":\"GET\",\"path\":\"/\"}";
const ERRORS: &str = r#"{"errors":[{"path":"name","message":"too short"}]}"#;

#[derive(Clone, Debug)]
enum Step {
    Data(Vec<u8>),
    Pending,
    Trailers,
    Fail,
}

/// What the body's size hint claims about the bytes left.
#[derive(Clone, Copy, Debug)]
enum Hint {
    Unknown,
    Exact,
    /// Exact only once at most this many steps are left.
    Late(usize),
    /// Exact, and wrong by this much.
    Wrong(i64),
}

#[derive(Clone, Debug)]
struct Script {
    status: u16,
    content_type: Option<&'static str>,
    steps: VecDeque<Step>,
    hint: Hint,
}

impl Script {
    /// Every byte the body would yield if it never failed.
    fn whole(&self) -> Vec<u8> {
        let data = self.steps.iter().filter_map(|step| match step {
            Step::Data(data) => Some(data.as_slice()),
            _ => None,
        });
        data.collect::<Vec<_>>().concat()
    }

    fn fails(&self) -> bool {
        self.steps.iter().any(|step| matches!(step, Step::Fail))
    }

    /// An event stream with something still to come.
    fn is_open_event_stream(&self) -> bool {
        self.content_type == Some("text/event-stream") && !self.steps.is_empty()
    }
}

impl http_body::Body for Script {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        Poll::Ready(match self.steps.pop_front() {
            Some(Step::Data(data)) => Some(Ok(Frame::data(data.into()))),
            Some(Step::Trailers) => Some(Ok(Frame::trailers(HeaderMap::new()))),
            Some(Step::Fail) => Some(Err(io::Error::other("scripted"))),
            Some(Step::Pending) => {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            None => None,
        })
    }

    fn is_end_stream(&self) -> bool {
        self.steps.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        let left = u64::try_from(self.whole().len()).unwrap();
        match self.hint {
            Hint::Exact => SizeHint::with_exact(left),
            Hint::Late(steps) if self.steps.len() <= steps => SizeHint::with_exact(left),
            Hint::Wrong(by) => SizeHint::with_exact(left.saturating_add_signed(by)),
            Hint::Unknown | Hint::Late(_) => SizeHint::default(),
        }
    }
}

thread_local! {
    static SCRIPT: RefCell<Option<Script>> = const { RefCell::new(None) };
}

async fn answer() -> Response {
    let script = SCRIPT.with_borrow(Clone::clone).unwrap();
    let mut response = Response::builder().status(script.status);
    if let Some(content_type) = script.content_type {
        response = response.header("content-type", content_type);
    }
    response.body(Body::new(script)).unwrap()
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

    fn script(&mut self) -> Script {
        let status = [200, 200, 201, 422, 422, 500][self.pick(6)];
        let mut steps = VecDeque::new();
        if status == 422 && self.pick(2) == 0 {
            // The hoisted shape, in one frame or cut anywhere.
            let (head, tail) = ERRORS.split_at(self.pick(ERRORS.len()));
            steps.extend([head, tail].map(|part| Step::Data(part.into())));
        }
        for _ in 0..self.pick(6) {
            steps.push_back(match self.pick(12) {
                0 => Step::Pending,
                1 => Step::Trailers,
                2 if self.pick(3) == 0 => Step::Fail,
                _ => {
                    let len = [0, 1, 2, 7, 30, 64, CAP, CAP + 1][self.pick(8)];
                    Step::Data((0..len).map(|_| b"response"[self.pick(8)]).collect())
                }
            });
        }
        let content_types = [
            None,
            Some("application/json"),
            Some("application/json"),
            Some("text/event-stream"),
        ];
        Script {
            status,
            content_type: content_types[self.pick(4)],
            steps,
            hint: match self.pick(8) {
                0..3 => Hint::Unknown,
                3..5 => Hint::Exact,
                5 => Hint::Late(self.pick(4)),
                6 => Hint::Wrong([1, 5, 200, 1 << 40][self.pick(4)]),
                _ => Hint::Wrong([-1, -5, -200][self.pick(3)]),
            },
        }
    }
}

/// `(header JSON, body)` of a complete wire response.
fn split(wire: &[u8]) -> (Value, &[u8]) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    (header, &wire[4 + len..])
}

fn status(wire: &[u8]) -> u64 {
    split(wire).0["status"].as_u64().unwrap()
}

/// How often each kind of answer came up.
type Seen = BTreeMap<&'static str, usize>;

/// The kinds the generator must reach.
const KINDS: [&str; 11] = [
    "whole",
    "apart",
    "failed",
    "over the cap",
    "hoisted",
    "overflow",
    "refused event stream",
    "resumed",
    "resumed twice",
    "streamed",
    "truncated",
];

fn note(seen: &mut Seen, kind: &'static str) {
    *seen.entry(kind).or_default() += 1;
}

/// One script through every tail.
struct Check<'a> {
    script: &'a Script,
    /// The buffered answer.
    buffered: Vec<u8>,
    /// The header and the body of the header-first stream.
    streamed: Vec<u8>,
    /// Whether the hint and the body leave only one possible answer.
    certain: bool,
    /// Whether the body claims to be over the cap, and is not or fails.
    overclaims: bool,
}

impl Check<'_> {
    /// The legacy direct write into `k` bytes.
    async fn direct(&self, k: usize, seen: &mut Seen) {
        let mut out = vec![0xAA; k];
        let written = if k.is_multiple_of(2) {
            dispatch_into_async_borrowed(WIRE, &mut out).await
        } else {
            dispatch_into_async(WIRE.to_vec(), &mut out).await
        };
        match written {
            DirectWriteResult::Complete(n) if self.script.is_open_event_stream() => {
                let (header, body) = split(&out[..n]);
                assert_eq!(header["status"], 500);
                assert!(body.starts_with(b"text/event-stream needs a streaming"));
                note(seen, "refused event stream");
            }
            DirectWriteResult::Complete(n) => assert_eq!(out[..n], self.buffered),
            DirectWriteResult::Overflow(n) => {
                assert!(n > k, "an overflow asks for more than {k}: {n}");
                if self.certain && !self.script.is_open_event_stream() {
                    assert_eq!(n, self.buffered.len(), "the size of the retry");
                }
                note(seen, "overflow");
            }
        }
    }

    /// The resumable direct write into `k` bytes, then into whatever each
    /// overflow asks for.
    async fn resumed(&self, k: usize, seen: &mut Seen) {
        let mut out = vec![0xAA; k];
        let mut result = dispatch_into_async_borrowed_resumable(WIRE, &mut out).await;
        let mut overflows = 0;
        let n = loop {
            let pending = match result {
                ResumableDirectWrite::Complete(n) => break n,
                ResumableDirectWrite::Overflow(pending) => pending,
            };
            let first = overflows == 0;
            overflows += 1;
            assert!(overflows <= self.script.steps.len() + 3, "no progress");
            let streams = self.script.is_open_event_stream();
            let need = pending.required_bytes();
            assert!(need > out.len() || streams && first, "{need} for {k}");
            assert!(pending.held_bytes() <= need);
            if self.certain && pending.is_exact() {
                // The two differ for a body over the cap, which only
                // `stream` delivers.
                let sizes = [self.buffered.len(), self.streamed.len()];
                assert!(sizes.contains(&need), "exactly {need}, not {sizes:?}");
            }
            if need > 1 << 20 || self.overclaims && pending.prefers_streaming() {
                // Only an event stream claims more than the cap unanswered.
                assert!(pending.prefers_streaming());
                return;
            }
            out = vec![0xAA; need];
            result = pending.write_into(&mut out).await;
        };
        assert_eq!(out[..n], self.buffered, "after {overflows} overflows");
        if overflows > 0 {
            let kind = ["resumed", "resumed twice"][usize::from(overflows > 1)];
            note(seen, kind);
        }
    }

    /// The answer kept by an overflow of `k` bytes, streamed instead.
    async fn overflow_streamed(&self, k: usize, seen: &mut Seen) {
        let mut out = vec![0xAA; k];
        let result = dispatch_into_async_borrowed_resumable(WIRE, &mut out).await;
        let ResumableDirectWrite::Overflow(pending) = result else {
            return;
        };
        let got = RefCell::new(Vec::new());
        let on_header = |header: &[u8]| {
            assert!(got.borrow().is_empty(), "one header, first");
            got.borrow_mut().extend_from_slice(header);
        };
        let on_chunk = |chunk: &[u8]| {
            got.borrow_mut().extend_from_slice(chunk);
            ControlFlow::Continue(())
        };
        let outcome = pending.stream(on_header, on_chunk).await;
        let got = got.into_inner();
        if outcome == StreamOutcome::Complete {
            assert!(got == self.streamed && !self.script.fails() || got == self.buffered);
            note(seen, "streamed");
        } else {
            assert!(self.script.fails());
            assert_eq!(status(&got), u64::from(self.script.status));
            note(seen, "truncated");
        }
    }
}

async fn check(script: &Script, seen: &mut Seen) {
    let whole = script.whole();
    let buffered = dispatch_from_bytes_async(WIRE.to_vec()).await;
    let (header, body) = split(&buffered);
    let claims = http_body::Body::size_hint(script).exact().unwrap_or(0);
    let capped = whole.len() > CAP || claims > CAP as u64;
    if header["status"] == script.status && body == whole {
        assert!(!script.fails() && whole.len() <= CAP);
        let hoisted = header.get("validation_errors").is_some();
        note(seen, ["whole", "hoisted"][usize::from(hoisted)]);
    } else {
        assert_eq!(header["status"], 500);
        let failed = script.fails() && body == b"response body stream error";
        assert!(failed || capped && body.starts_with(b"response body exceeds the configured"));
        note(seen, ["over the cap", "failed"][usize::from(failed)]);
    }

    let apart = dispatch_apart(WIRE.to_vec(), 2).await;
    assert_eq!(apart.pieces().concat(), buffered);
    if let WireResponse::Apart(pieces) = &apart {
        // Not copied, so the body is one frame of it, and no other.
        assert!(pieces.1.len() >= 2 && pieces.1 == whole);
        assert_eq!(pieces.0.len(), pieces.0.capacity());
        note(seen, "apart");
    } else if let ([Step::Data(data)], Hint::Exact) = (script.steps.as_slices().0, script.hint) {
        assert!(data.len() < 2 || data.len() > CAP || script.status == 422);
    }
    assert_eq!(apart.into_vec(), buffered);

    let request = RequestEnvelope {
        method: "GET".to_owned(),
        path: "/".to_owned(),
        ..RequestEnvelope::default()
    };
    let text = dispatch_typed(router(), &request).await;
    let overclaims = claims > CAP as u64 && (whole.len() <= CAP || script.fails());
    if overclaims {
        // A wrong claim: the wire refuses it, the text path counts the bytes.
        assert_eq!(text.status == 500, script.fails() || script.status == 500);
    } else {
        assert_eq!(header["status"], text.status);
        assert!(text.status == 500 || text.body.as_bytes() == body);
    }

    let streamed = RefCell::new(Vec::new());
    let outcome = dispatch_streaming_with_header_async(
        WIRE.to_vec(),
        |header| streamed.borrow_mut().extend_from_slice(header),
        |chunk| {
            streamed.borrow_mut().extend_from_slice(chunk);
            ControlFlow::Continue(())
        },
    )
    .await;
    let streamed = streamed.into_inner();
    if script.fails() {
        // A failing `422` is found out before its header is committed.
        assert!(outcome == StreamOutcome::BodyError || status(&streamed) == 500);
    } else {
        assert_eq!(outcome, StreamOutcome::Complete);
        assert_eq!(status(&streamed), u64::from(script.status));
        assert_eq!(split(&streamed).1, whole);
        assert!(capped || streamed == buffered);
    }

    let header_len = buffered.len() - split(&buffered).1.len();
    let mut sizes = vec![0, header_len - 1, header_len, header_len + 1, 4096];
    sizes.extend([buffered.len() - 1, buffered.len(), buffered.len() + 1]);
    let mut end = header_len;
    for step in &script.steps {
        if let Step::Data(data) = step {
            end += data.len();
            sizes.extend([end - 1, end]);
        }
    }
    sizes.sort_unstable();
    sizes.dedup();
    let check = Check {
        script,
        certain: !script.fails() && !matches!(script.hint, Hint::Wrong(_)),
        overclaims,
        buffered,
        streamed,
    };
    for k in sizes {
        check.direct(k, seen).await;
        check.resumed(k, seen).await;
        check.overflow_streamed(k, seen).await;
    }
}

#[test]
fn every_tail_delivers_the_same_answer() {
    assert!(set_max_buffered_response_bytes(CAP));
    register_app(router);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut rng = Rng(0x7A11);
    let mut seen = Seen::default();
    for case in 0..1000 {
        let script = rng.script();
        SCRIPT.set(Some(script.clone()));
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
