//! Model check of dispatches made inside dispatches, on one thread.
//!
//! The dispatch core keeps a few things per thread: the buffer escaped request
//! headers are decoded into, the one response headers are written in, a clone
//! of every app's router and (feature `tracing`) the span of the running
//! dispatch. User code runs while each of them is in use, and here it
//! dispatches again: a generated plan is a tree of requests, each sent by its
//! parent from some [`Place`], through some [`Entry`]. Some panic in such a
//! place, some are dropped at their first wait.
//!
//! Whatever goes on around a request, its handler sees what was sent, it is
//! answered what the plan says, byte for byte, no panic but its own comes out
//! of it, and its span tells its own story.
//!
//! One test in this binary: it registers the default app. The suite runs a
//! fixed slice of the plans. `VESPERA_MODEL_CASES=<n>` runs `n` on every thread
//! (use a release build for hundreds of thousands).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any, resume_unwind};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use axum::routing::{MethodRouter, post};
use bytes::Bytes;
use http::HeaderValue;
use http_body::Frame;
use serde_json::{Value, json};
use tower::Service;
use vespera_inprocess::{
    __dispatch_apart as dispatch_apart, DirectWriteResult, Principal, ResumableDirectWrite,
    StreamOutcome, dispatch_from_bytes_async, dispatch_into_async, dispatch_into_async_borrowed,
    dispatch_into_async_borrowed_resumable, dispatch_streaming_with_header_async,
    dispatch_streaming_with_outcome_async, register_app, register_app_named,
};

/// Where user code runs while a dispatch is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// The `clone` of the routed service, which axum calls for every request.
    Clone,
    /// The routed service itself, a layer around the handler.
    Layer,
    Handler,
    /// The handler, after its wait.
    Later,
    /// The response body, before its second frame.
    Body,
    /// The drop of the response body.
    BodyDrop,
    /// The drop of what the layer put into the request's extensions.
    RequestDrop,
    OnHeader,
    OnChunk,
    /// The host, between an answer it was handed and what it does with it.
    Host,
}

const PLACES: [Place; 10] = [
    Place::Clone,
    Place::Layer,
    Place::Handler,
    Place::Later,
    Place::Body,
    Place::BodyDrop,
    Place::RequestDrop,
    Place::OnHeader,
    Place::OnChunk,
    Place::Host,
];

/// The function a request is sent through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Bytes,
    Apart,
    Into,
    Borrowed,
    Resumable,
    Streaming,
    HeaderFirst,
}

const ENTRIES: [Entry; 7] = [
    Entry::Bytes,
    Entry::Apart,
    Entry::Into,
    Entry::Borrowed,
    Entry::Resumable,
    Entry::Streaming,
    Entry::HeaderFirst,
];

/// How often a text is repeated: with the last one, a header outgrows what a
/// thread keeps of its buffers (8 KiB), and a body what shares its input.
const REPEATS: &[usize] = if cfg!(miri) {
    &[0, 1, 9]
} else {
    &[0, 1, 1, 2, 9, 40, 3000]
};

/// One request of a plan, and its answer.
#[derive(Clone, Debug)]
struct Node {
    /// Whether it goes to the app `admin` instead of the default one.
    admin: bool,
    entry: Entry,
    /// The size of the first `out`, and what becomes of an overflow.
    room: usize,
    /// Request headers with a quote, a backslash and a tab in them, then ones
    /// without.
    escaped: usize,
    escaped_repeat: usize,
    plain: usize,
    sent_repeat: usize,
    status: u16,
    /// Response headers with a quote and bytes past ASCII.
    answers: usize,
    answer_repeat: usize,
    frames: usize,
    frame_repeat: usize,
    panics: Option<Place>,
    /// Dropped by the host while the handler waits.
    abandoned: bool,
    /// The requests sent from inside this one.
    children: Vec<(Place, usize)>,
}

/// `SplitMix64`: deterministic plans.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % n as u64).unwrap()
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }

    fn node(&mut self) -> Node {
        let abandoned = self.below(12) == 0;
        // Not in a drop: it may run while the thread already unwinds.
        let panics = (!abandoned && self.below(3) == 0)
            .then(|| self.pick(&PLACES))
            .filter(|place| !matches!(place, Place::BodyDrop | Place::RequestDrop));
        Node {
            admin: self.below(2) == 0,
            entry: self.pick(&ENTRIES),
            room: self.pick(&[0, 1, 90, 200, 1000, 5000, usize::MAX]),
            escaped: self.below(4),
            escaped_repeat: self.pick(REPEATS),
            plain: self.pick(&[0, 1, 5, 40]),
            sent_repeat: self.pick(REPEATS),
            status: self.pick(&[200, 200, 201, 422]),
            answers: self.below(5),
            answer_repeat: self.pick(REPEATS),
            frames: self.below(4),
            frame_repeat: self.pick(&REPEATS[1..]),
            panics,
            abandoned,
            children: Vec::new(),
        }
    }

    /// A tree: the parent of a node comes before it.
    fn plan(&mut self) -> Vec<Node> {
        let mut nodes = vec![self.node()];
        for child in 1..=self.below(9) {
            let parent = self.below(child);
            nodes[parent].children.push((self.pick(&PLACES), child));
            nodes.push(self.node());
        }
        nodes
    }
}

// ── What is sent, and what comes back ────────────────────────────────

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

/// `[u32 BE header_len | JSON header | body]`.
fn framed(header: &str, body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(header.len()).unwrap().to_be_bytes();
    [&len, header.as_bytes(), body].concat()
}

/// Every third request has a principal, with something to escape.
fn principal(id: usize) -> Option<(String, String)> {
    id.is_multiple_of(3)
        .then(|| (format!("\"{id}\""), format!("\\{id}")))
}

impl Node {
    fn sent_headers(&self, id: usize) -> Vec<(String, String)> {
        let mut headers = vec![("content-type".to_owned(), "text/plain".to_owned())];
        headers.extend((0..self.escaped).map(|i| {
            let value = format!("\"{id}\\{i}\t\"").repeat(self.escaped_repeat);
            (format!("x-escaped-{i}"), value)
        }));
        headers.extend((0..self.plain).map(|i| (format!("x-plain-{i}"), format!("{id}-{i}"))));
        headers
    }

    fn sent_body(&self, id: usize) -> Vec<u8> {
        format!("body of {id},").repeat(self.sent_repeat).into()
    }

    fn request(&self, id: usize) -> Vec<u8> {
        let headers = self.sent_headers(id);
        let headers: Vec<_> = headers
            .iter()
            .map(|(name, value)| format!("{}:{}", quoted(name), quoted(value)))
            .collect();
        let app = if self.admin { r#","app":"admin""# } else { "" };
        let principal = principal(id).map_or_else(String::new, |(name, authority)| {
            let (name, authority) = (quoted(&name), quoted(&authority));
            format!(r#","principal":{{"name":{name},"authorities":[{authority}]}}"#)
        });
        let header = format!(
            r#"{{"v":1,"method":"POST","path":"/n/{id}","headers":{{{}}}{app}{principal}}}"#,
            headers.join(",")
        );
        framed(&header, &self.sent_body(id))
    }

    /// Response headers in the handler's order.
    fn answer_headers(&self, id: usize) -> Vec<(&'static str, String)> {
        let names = ["set-cookie", "x-answer", "x-answer-to"];
        let value = |i| format!("\"{id}/{i}\u{e9}\"").repeat(self.answer_repeat);
        (0..self.answers)
            .map(|i| (names[i % 3], value(i)))
            .collect()
    }

    fn answer_frames(&self, id: usize) -> Vec<Bytes> {
        let frames = (0..self.frames).map(|n| format!("[{id}:{n}]").repeat(self.frame_repeat));
        frames.map(Bytes::from).collect()
    }

    /// The wire response this node must get.
    fn answer(&self, id: usize) -> Vec<u8> {
        let mut headers = BTreeMap::from([("content-type", json!("application/json"))]);
        for (name, value) in self.answer_headers(id) {
            // One `char` per byte.
            let value: String = value.bytes().map(char::from).collect();
            match headers.get_mut(name) {
                None => {
                    headers.insert(name, json!(value));
                }
                Some(Value::Array(values)) => values.push(json!(value)),
                Some(first) => *first = json!([first.take(), value]),
            }
        }
        let (body, errors) = if self.status == 422 {
            let body = envelope(id).into_bytes();
            headers.insert("content-length", json!(body.len().to_string()));
            let hoisted =
                format!(r#","validation_errors":[{{"path":"p{id}\"","message":"é{id}"}}]"#);
            (body, hoisted)
        } else {
            (self.answer_frames(id).concat(), String::new())
        };
        let header = format!(
            r#"{{"v":1,"status":{},"headers":{},"metadata":{{"version":"{}"}}{errors}}}"#,
            self.status,
            serde_json::to_string(&headers).unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        framed(&header, &body)
    }

    /// Whether a dispatch that is neither dropped nor stopped by a panic gets
    /// to `place` for certain.
    fn reaches(&self, place: Place) -> bool {
        let streams = matches!(self.entry, Entry::Streaming | Entry::HeaderFirst);
        match place {
            Place::Clone | Place::Layer | Place::Handler | Place::Later => true,
            Place::Body => self.status != 422 && self.frames > 1,
            Place::OnHeader => self.entry == Entry::HeaderFirst,
            Place::OnChunk => streams && (self.status == 422 || self.frames > 0),
            Place::Host => self.entry == Entry::Apart,
            Place::BodyDrop | Place::RequestDrop => false,
        }
    }
}

/// The body of a `422`, whose errors go into the wire header, decoded.
fn envelope(id: usize) -> String {
    format!(r#"{{"errors":[{{"message":"\u00e9{id}","path":"p{id}\""}}]}}"#)
}

// ── The user code ────────────────────────────────────────────────────

/// What a planned panic carries: the request it belongs to.
struct Asked(usize);

/// How often requests were sent from each place, and what became of them.
static SEEN: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

fn note(kind: String) {
    *SEEN.lock().unwrap().entry(kind).or_default() += 1;
}

thread_local! {
    static PLAN: RefCell<Arc<Vec<Node>>> = RefCell::default();
    /// The request whose service was not cloned yet.
    static CLONING: Cell<Option<usize>> = const { Cell::new(None) };
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

fn node(id: usize) -> Node {
    PLAN.with_borrow(|plan| plan[id].clone())
}

/// Request `id` has come to `place`: send what the plan sends from there, then
/// panic if it says so.
fn at(id: usize, place: Place) {
    let node = node(id);
    for &(from, child) in &node.children {
        if from == place {
            note(format!("{place:?}"));
            run(child);
        }
    }
    if node.panics == Some(place) {
        panic_any(Asked(id));
    }
}

struct WhenDropped(usize, Place);

impl Drop for WhenDropped {
    fn drop(&mut self) {
        at(self.0, self.1);
    }
}

struct Frames {
    id: usize,
    left: std::vec::IntoIter<Bytes>,
    sent: usize,
    _drop: WhenDropped,
}

impl http_body::Body for Frames {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let frame = self.left.next();
        if self.sent == 1 && frame.is_some() {
            at(self.id, Place::Body);
        }
        self.sent += 1;
        Poll::Ready(frame.map(|data| Ok(Frame::data(data))))
    }
}

async fn handler(request: Request) -> Response {
    let id = id_of(&request);
    let node = node(id);
    let (parts, body) = request.into_parts();
    let headers = parts.headers.iter().map(|(name, value)| {
        let value = value.to_str().unwrap();
        (name.as_str().to_owned(), value.to_owned())
    });
    assert_eq!(headers.collect::<Vec<_>>(), node.sent_headers(id));
    let got = parts.extensions.get::<Principal>();
    let got = got.map(|got| (got.name.clone(), got.authorities.concat()));
    assert_eq!(got, principal(id));
    at(id, Place::Handler);

    let mut waited = false;
    poll_fn(|_| {
        if std::mem::replace(&mut waited, true) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    at(id, Place::Later);

    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(body, node.sent_body(id));
    let body = if node.status == 422 {
        Body::from(envelope(id))
    } else {
        Body::new(Frames {
            id,
            left: node.answer_frames(id).into_iter(),
            sent: 0,
            _drop: WhenDropped(id, Place::BodyDrop),
        })
    };
    let mut response = Response::builder()
        .status(node.status)
        .header("content-type", "application/json");
    for (name, value) in node.answer_headers(id) {
        response = response.header(name, HeaderValue::from_bytes(value.as_bytes()).unwrap());
    }
    response.body(body).unwrap()
}

fn id_of(request: &Request) -> usize {
    let id = request.uri().path().strip_prefix("/n/").unwrap();
    id.parse().unwrap()
}

/// What is routed to: the handler with a layer around it.
struct Layered {
    handler: MethodRouter,
    /// Whether it is routed to by the app `admin`.
    admin: bool,
}

impl Clone for Layered {
    fn clone(&self) -> Self {
        if let Some(id) = CLONING.take() {
            at(id, Place::Clone);
        }
        Self {
            handler: self.handler.clone(),
            admin: self.admin,
        }
    }
}

impl Service<Request> for Layered {
    type Response = Response;
    type Error = Infallible;
    type Future = <MethodRouter as Service<Request>>::Future;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        let id = id_of(&request);
        assert_eq!(self.admin, node(id).admin, "the app of {id}");
        at(id, Place::Layer);
        let kept = Arc::new(WhenDropped(id, Place::RequestDrop));
        request.extensions_mut().insert(kept);
        self.handler.call(request)
    }
}

fn app(admin: bool) -> Router {
    let handler = post(handler);
    Router::new().route_service("/n/{id}", Layered { handler, admin })
}

// ── The host ─────────────────────────────────────────────────────────

/// Poll `future` to its end, or drop it at its first wait (`None`).
fn drive<F: Future>(future: F, abandoned: bool) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return Some(output),
            Poll::Pending if abandoned => return None,
            Poll::Pending => {}
        }
    }
}

/// A host callback that comes to `place` with the first piece it is lent, which
/// must not change under what is sent from there.
fn collect(id: usize, place: Place, got: &RefCell<Vec<u8>>) -> impl FnMut(&[u8]) + '_ {
    let mut first = true;
    move |lent| {
        let before = lent.to_vec();
        if std::mem::take(&mut first) {
            at(id, place);
        }
        assert!(lent == before, "what {id} was lent has changed");
        got.borrow_mut().extend_from_slice(lent);
    }
}

fn sink(id: usize, got: &RefCell<Vec<u8>>) -> impl FnMut(&[u8]) -> ControlFlow<()> + '_ {
    let mut collect = collect(id, Place::OnChunk, got);
    move |chunk| {
        collect(chunk);
        ControlFlow::Continue(())
    }
}

/// Send request `id`, whose answer has `len` bytes: the wire response, in one
/// piece whatever way it came, or `None` when the dispatch was dropped.
fn send(id: usize, node: &Node, len: usize) -> Option<Vec<u8>> {
    let request = node.request(id);
    let got = RefCell::default();
    match node.entry {
        Entry::Bytes => drive(dispatch_from_bytes_async(request), node.abandoned),
        Entry::Apart => {
            let response = drive(dispatch_apart(request, node.room), node.abandoned)?;
            at(id, Place::Host);
            Some(response.into_vec())
        }
        Entry::Into | Entry::Borrowed => {
            let mut out = vec![0; len];
            let written = if node.entry == Entry::Into {
                drive(dispatch_into_async(request, &mut out), node.abandoned)
            } else {
                let written = dispatch_into_async_borrowed(&request, &mut out);
                drive(written, node.abandoned)
            };
            assert_eq!(written?, DirectWriteResult::Complete(len));
            Some(out)
        }
        Entry::Resumable => resumed(id, node, &request, len),
        Entry::Streaming => {
            let streamed = dispatch_streaming_with_outcome_async(request, sink(id, &got));
            let (header, outcome) = drive(streamed, node.abandoned)?;
            assert_eq!(outcome, StreamOutcome::Complete);
            Some([header, got.into_inner()].concat())
        }
        Entry::HeaderFirst => {
            let on_header = collect(id, Place::OnHeader, &got);
            let streamed = dispatch_streaming_with_header_async(request, on_header, sink(id, &got));
            assert_eq!(drive(streamed, node.abandoned)?, StreamOutcome::Complete);
            Some(got.into_inner())
        }
    }
}

/// The resumable direct write: an overflow is continued in the room it asks
/// for, the third at the latest is streamed.
fn resumed(id: usize, node: &Node, request: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; node.room.min(len)];
    let written = dispatch_into_async_borrowed_resumable(request, &mut out);
    let mut written = drive(written, node.abandoned)?;
    let mut overflows = 0;
    loop {
        let pending = match written {
            ResumableDirectWrite::Complete(n) => {
                out.truncate(n);
                return Some(out);
            }
            ResumableDirectWrite::Overflow(pending) => pending,
        };
        if overflows == 0 {
            at(id, Place::Host);
        }
        if overflows == node.room % 3 {
            let got = RefCell::default();
            let on_header = collect(id, Place::OnHeader, &got);
            let streamed = drive(pending.stream(on_header, sink(id, &got)), false)?;
            assert_eq!(streamed, StreamOutcome::Complete);
            return Some(got.into_inner());
        }
        overflows += 1;
        out = vec![0; pending.required_bytes()];
        written = drive(pending.write_into(&mut out), false)?;
    }
}

/// Send request `id` and check what comes back.
fn run(id: usize) {
    let node = node(id);
    let expected = node.answer(id);
    DEPTH.set(DEPTH.get() + 1);
    if DEPTH.get() == 4 {
        note("four deep".to_owned());
    }
    #[cfg(feature = "tracing")]
    let span = spans::next();

    let cloning = CLONING.replace(Some(id));
    let answered = catch_unwind(AssertUnwindSafe(|| send(id, &node, expected.len())));
    CLONING.set(cloning);
    // What its span must say: the status, and whether the dispatch panicked.
    #[cfg_attr(not(feature = "tracing"), expect(unused_variables))]
    let (status, panicked) = match answered {
        Ok(None) => {
            assert!(node.abandoned);
            note("abandoned".to_owned());
            (None, Some(false))
        }
        Ok(Some(got)) => {
            assert!(!node.abandoned && !node.panics.is_some_and(|place| node.reaches(place)));
            assert!(
                got == expected,
                "the answer to {id}: {}\nnot {}",
                got.escape_ascii(),
                expected.escape_ascii()
            );
            (Some(node.status), Some(false))
        }
        Err(payload) => {
            let Some(&Asked(by)) = payload.downcast_ref() else {
                resume_unwind(payload);
            };
            assert_eq!(by, id, "the panic of another request");
            note("panicked".to_owned());
            match (node.panics, node.entry) {
                // The host's own, after the dispatch.
                (Some(Place::Host), _) => (Some(node.status), Some(false)),
                // In the dispatch, or in what continues it: that records none.
                (Some(Place::Body), Entry::Resumable) => (None, None),
                (Some(Place::OnHeader | Place::OnChunk), Entry::Resumable) => {
                    (Some(node.status), Some(false))
                }
                _ => (Some(500), Some(true)),
            }
        }
    };
    #[cfg(feature = "tracing")]
    spans::check(span, &node, status, panicked);
    DEPTH.set(DEPTH.get() - 1);
}

/// Run `cases` plans on this thread. The case number seeds the generator.
fn plans(cases: std::ops::Range<u64>) {
    for case in cases {
        let plan = Arc::new(Rng(case).plan());
        PLAN.set(Arc::clone(&plan));
        if let Err(payload) = catch_unwind(|| run(0)) {
            eprintln!("case {case}: {plan:#?}");
            resume_unwind(payload);
        }
        assert_eq!((DEPTH.get(), CLONING.get()), (0, None));
        #[cfg(feature = "tracing")]
        spans::clear();
    }
}

#[test]
fn a_dispatch_inside_a_dispatch_is_answered_as_if_alone() {
    const IN_SUITE: u64 = 500;

    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !info.payload().is::<Asked>() {
            usual(info);
        }
    }));
    #[cfg(feature = "tracing")]
    spans::install();
    register_app(|| app(false));
    register_app_named("admin", || app(true));

    let cases = std::env::var("VESPERA_MODEL_CASES");
    let cases = cases.ok().and_then(|cases| cases.parse().ok());
    let cases = cases.unwrap_or(if cfg!(miri) { 4 } else { IN_SUITE });
    std::thread::scope(|scope| {
        for thread in 0..4 {
            scope.spawn(move || plans(thread * cases..(thread + 1) * cases));
        }
    });

    let seen = SEEN.lock().unwrap().clone();
    let kinds = ["four deep", "abandoned", "panicked"].map(str::to_owned);
    let places = PLACES.map(|place| format!("{place:?}"));
    for kind in kinds.iter().chain(&places) {
        let enough = cases < IN_SUITE || seen.get(kind) >= Some(&20);
        assert!(enough, "{kind}: {seen:?}");
    }
}

/// What the subscriber was told about the dispatches of the running plan.
#[cfg(feature = "tracing")]
mod spans {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap};
    use std::fmt::Debug;

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Subscriber, subscriber::set_global_default};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    use super::{Node, Place};

    #[derive(Debug, Default)]
    struct Told {
        /// Every value of each field.
        fields: BTreeMap<&'static str, Vec<String>>,
        entered: usize,
        closed: bool,
    }

    impl Visit for Told {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            let values = self.fields.entry(field.name()).or_default();
            values.push(format!("{value:?}"));
        }
    }

    #[derive(Default)]
    struct Spans {
        /// One per dispatch of the thread, in the order they were made.
        told: Vec<Told>,
        by_id: HashMap<Id, usize>,
    }

    thread_local! {
        static SPANS: RefCell<Spans> = RefCell::default();
    }

    fn with(id: &Id, tell: impl FnOnce(&mut Told)) {
        SPANS.with_borrow_mut(|spans| {
            let told = &mut spans.told[spans.by_id[id]];
            assert!(!told.closed, "a closed span is used");
            tell(told);
        });
    }

    struct Listen;

    impl<S: Subscriber> Layer<S> for Listen {
        fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
            assert_eq!(attributes.metadata().name(), "vespera.dispatch");
            let mut told = Told::default();
            attributes.record(&mut told);
            SPANS.with_borrow_mut(|spans| {
                spans.by_id.insert(id.clone(), spans.told.len());
                spans.told.push(told);
            });
        }

        fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
            with(id, |told| values.record(told));
        }

        fn on_enter(&self, id: &Id, _: Context<'_, S>) {
            with(id, |told| told.entered += 1);
        }

        fn on_exit(&self, id: &Id, _: Context<'_, S>) {
            with(id, |told| told.entered -= 1);
        }

        fn on_close(&self, id: Id, _: Context<'_, S>) {
            with(&id, |told| told.closed = true);
        }
    }

    pub fn install() {
        set_global_default(tracing_subscriber::registry().with(Listen)).unwrap();
    }

    pub fn clear() {
        SPANS.take();
    }

    /// The place of the next dispatch's span.
    pub fn next() -> usize {
        SPANS.with_borrow(|spans| spans.told.len())
    }

    /// The span at `at` is that of `node`, closed, and says so. `None` for
    /// `panicked`: either way, with the status that goes with it.
    pub fn check(at: usize, node: &Node, status: Option<u16>, panicked: Option<bool>) {
        SPANS.with_borrow(|spans| {
            let told = &spans.told[at];
            let last = |field| told.fields.get(field).and_then(|values| values.last());
            let said_panicked = last("panicked").unwrap() == "true";
            let status = match panicked {
                None if said_panicked => Some(500),
                None => Some(node.status),
                Some(_) => status,
            };
            let app = if node.admin { "admin" } else { "_default" };
            let once = |field| told.fields.get(field).map_or(&[][..], Vec::as_slice);
            assert_eq!(once("method"), [r#""POST""#], "{told:?}");
            assert_eq!(once("app"), [format!("{app:?}")], "{told:?}");
            assert_eq!(once("duration_ms").len(), 1, "{told:?}");
            // axum clones the service before its route is recorded.
            if node.panics != Some(Place::Clone) {
                assert_eq!(once("route"), [r#""/n/{id}""#], "{told:?}");
            }
            let status = status.map(|status| status.to_string());
            assert_eq!(last("status"), status.as_ref(), "{told:?}");
            assert_eq!(said_panicked, panicked.unwrap_or(said_panicked), "{told:?}");
            assert!(told.closed && told.entered == 0, "{told:?}");
        });
    }
}
