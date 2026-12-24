//! Optional `tracing` instrumentation (cargo feature `tracing`, off by
//! default).
//!
//! The whole module is compiled only with the feature on; every call site is
//! `#[cfg(feature = "tracing")]` (or the `traced!` macro in `lib.rs`, which
//! expands to the bare body when the feature is off), so a default build
//! carries no instrumentation code, no `tracing` dependency and no extra
//! work on the dispatch hot path.
//!
//! # What is emitted
//!
//! * One `vespera.dispatch` **span** per wire dispatch (INFO level), opened
//!   by the entry point and entered on every poll of the dispatch future.
//!   Fields: `mode` (`bytes` / `async` / `direct` / `streaming` /
//!   `bidirectional`), `method`, `route`, `app`,
//!   `status` (the final wire status, including synthesised error statuses),
//!   `duration_ms` (recorded when the dispatch future completes or is
//!   dropped) and `panicked` (`false` unless a panic unwound out of it).
//!   `route` is the axum route **template** that matched (`MatchedPath`,
//!   e.g. `/users/{id}`), never the concrete request path: path segments
//!   can carry secrets (tokens, e-mails) and would make the field
//!   unbounded-cardinality.  It is recorded by a `route_layer` on the
//!   [`TracedApp`] twin of every registered app, so a request no route
//!   matched (`404` fallback, rejected before routing) leaves it unset.
//! * A WARN / ERROR **event** for every synthesised error response
//!   ([`error_response`], hooked into `wire::error_wire`): malformed wire /
//!   request (`400`), size limit (`413`), too many headers (`431`), runtime
//!   shut down / overloaded (`503`), deadline (`504`), other `4xx` (WARN)
//!   and engine `5xx` (ERROR).  Handler-produced responses never emit an
//!   event — only the span's `status` field.
//! * For the streaming modes, a response body that errored after the header
//!   was committed is an engine `500` (ERROR event, `status = 500`); a host
//!   sink that stopped accepting the body (the client disconnected) records
//!   `status = 499` with a DEBUG event only ([`stream_outcome`]).  Both are
//!   emitted inside the span, before it closes.
//! * An ERROR event when a panic unwinds out of the dispatch future, or out
//!   of the rest of a response that did not fit its buffer, which also sets
//!   `panicked = true` and `status = 500` on the span.  The event
//!   is parented to the span; when the span is disabled (no interested
//!   subscriber, e.g. a warn-level filter) it is emitted without a parent.
//!
//! Cost with the feature on but no interested subscriber: the span macro's
//! cached callsite-interest check, after which the future is awaited
//! unwrapped.  With a subscriber: one span (no field allocations — every
//! value is a `&str` / integer / `f64`), one `Instant::now()` pair, and the
//! route-recording layer's service hop.  The record points find the span
//! through a thread-local pointer [`instrument`] sets for the duration of
//! each poll ([`with_dispatch_span`]) — no `Span::current()` lookup, no
//! span clone / close round trip through the subscriber.  Without an
//! interested subscriber the registry hands out the uninstrumented router,
//! so the only extra work is that thread-local read.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use tracing::Span;
use tracing::field::Empty;

/// `mode` of the buffered wire entry point: `async` when it is polled as a
/// spawned Tokio task (the JNI `dispatchAsync` path), `bytes` when it is
/// driven by `block_on` (the JNI `dispatchBytes` / `dispatch_from_bytes`
/// path).
pub fn buffered_mode() -> &'static str {
    if tokio::task::try_id().is_some() {
        "async"
    } else {
        "bytes"
    }
}

/// Run the future `make` returns inside a fresh `vespera.dispatch` span (see
/// the module docs).  It is made in here because a future passed in would be
/// stored twice: as this one's argument, and again where it is pinned.
pub async fn instrument<F: Future>(mode: &'static str, make: impl FnOnce() -> F) -> F::Output {
    let span = tracing::info_span!(
        "vespera.dispatch",
        mode,
        method = Empty,
        route = Empty,
        app = Empty,
        status = Empty,
        duration_ms = Empty,
        panicked = false,
    );
    let mut fut = std::pin::pin!(make());
    if span.is_disabled() {
        // Nothing to enter or record, but a panic still gets its ERROR event
        // (see the module docs), parentless.
        return std::future::poll_fn(|cx| PanicGuard(None).poll(fut.as_mut(), cx)).await;
    }
    let _timer = Timer {
        span: &span,
        start: Instant::now(),
    };
    std::future::poll_fn(|cx| {
        let _entered = span.enter();
        let _current = DispatchSpanScope::enter(&span);
        PanicGuard(Some(&span)).poll(fut.as_mut(), cx)
    })
    .await
}

thread_local! {
    /// The recording `vespera.dispatch` span of the poll running on this
    /// thread (null outside one): set by [`DispatchSpanScope`] around every
    /// poll of an instrumented dispatch, read by [`with_dispatch_span`].
    static DISPATCH_SPAN: Cell<*const Span> = const { Cell::new(std::ptr::null()) };
}

/// Publishes `span` as this thread's dispatch span for one poll, restoring
/// the previous value (a nested dispatch's poll, or null) when dropped —
/// on return AND on unwind.
struct DispatchSpanScope(*const Span);

impl DispatchSpanScope {
    fn enter(span: &Span) -> Self {
        Self(DISPATCH_SPAN.with(|current| current.replace(std::ptr::from_ref(span))))
    }
}

impl Drop for DispatchSpanScope {
    fn drop(&mut self) {
        DISPATCH_SPAN.with(|current| current.set(self.0));
    }
}

/// Run `f` with the recording `vespera.dispatch` span of the dispatch being
/// polled on this thread (`None` outside one, or when no subscriber records
/// it) — no `Span::current()`
/// lookup and no span clone / close through the subscriber.  Unlike
/// `Span::current()` it also finds the dispatch span while a span of the
/// handler's own is entered inside the poll.
pub fn with_dispatch_span<R>(f: impl FnOnce(Option<&Span>) -> R) -> R {
    let span = DISPATCH_SPAN.with(Cell::get);
    // SAFETY: the pointer is non-null only between a `DispatchSpanScope`'s
    // `enter` and its drop, which bracket one `poll` call on this thread's
    // stack.  The span it points to is owned by the `instrument` future being
    // polled, which is pinned for that whole poll, or borrowed by the
    // `Reentered` that holds the scope, so the span neither moves nor drops
    // while the pointer is published; the scope restores the previous value
    // before the poll returns, even when it unwinds.  `f` runs synchronously
    // inside that poll.
    f(unsafe { span.as_ref() })
}

/// Records `duration_ms` when the dispatch future completes, is dropped
/// (cancelled) or unwinds.
struct Timer<'a> {
    span: &'a Span,
    start: Instant,
}

impl Drop for Timer<'_> {
    fn drop(&mut self) {
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        self.span.record("duration_ms", ms);
    }
}

/// Alive across exactly one poll of the dispatch future and forgotten when
/// that poll returns: dropped means a panic unwound out of it.  Noticed in
/// the poll itself (not on the future's drop) because an executor such as
/// `tokio::spawn` catches the panic first and drops the future afterwards.
/// (`std::thread::panicking()` would not do: it is also `true` for a dispatch
/// made from a `Drop` while the thread unwinds from an unrelated panic.)
///
/// `None` when the span is disabled (no interested subscriber): there is
/// nothing to record on, so the event is emitted without a parent.
struct PanicGuard<'a>(Option<&'a Span>);

impl PanicGuard<'_> {
    fn poll<F: Future>(self, fut: Pin<&mut F>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let polled = fut.poll(cx);
        std::mem::forget(self);
        polled
    }
}

impl Drop for PanicGuard<'_> {
    fn drop(&mut self) {
        if let Some(span) = self.0 {
            span.record("panicked", true);
            span.record("status", 500u16);
            tracing::error!(parent: span, "vespera dispatch panicked");
        } else {
            tracing::error!(parent: None, "vespera dispatch panicked");
        }
    }
}

/// Whether a recording `vespera.dispatch` span is being polled on this
/// thread (one thread-local read).
fn in_dispatch_span() -> bool {
    with_dispatch_span(|span| span.is_some())
}

/// Record the request method (never the concrete path) onto the dispatch
/// span ([`with_dispatch_span`]), as [`span_method`] buckets it.
pub fn record_request(method: &str) {
    with_dispatch_span(|span| {
        if let Some(span) = span {
            span.record("method", span_method(method));
        }
    });
}

/// The `method` span value: one of the nine standard methods verbatim,
/// anything else (an extension token, an invalid string -- the raw wire text
/// is client-controlled, up to the 1 MiB header cap) the fixed `_OTHER`, as
/// OpenTelemetry's HTTP semantic conventions do.  Like `app` and `route`,
/// raw client text never reaches the span and the cardinality stays bounded.
fn span_method(method: &str) -> &'static str {
    match method {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "POST" => "POST",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        "CONNECT" => "CONNECT",
        "OPTIONS" => "OPTIONS",
        "TRACE" => "TRACE",
        "PATCH" => "PATCH",
        _ => "_OTHER",
    }
}

/// Record the app a request **resolved** to (called only after
/// `resolve_app` hit), as the registry looked it up: trimmed, empty →
/// `_default`.  An invalid or unregistered name is never recorded — the
/// client-controlled raw value would otherwise put arbitrary text and
/// unbounded cardinality into every subscriber's span (the reason `route`
/// is the matched template, not the path).
pub fn record_app(app: Option<&str>) {
    with_dispatch_span(|span| {
        if let Some(span) = span {
            let app = app
                .map(str::trim_ascii)
                .filter(|app| !app.is_empty())
                .unwrap_or(crate::DEFAULT_APP_NAME);
            span.record("app", app);
        }
    });
}

/// A registered app as the registry stores it with the feature on: the
/// factory's router, plus a twin whose routes carry [`RecordRouteLayer`]
/// (built once per registration, never per request; both share the
/// handlers).  [`TracedApp::router_mut`] lends the twin only while a
/// `vespera.dispatch` span is recording, so a build with the feature on but
/// no interested subscriber dispatches the exact uninstrumented router.
#[derive(Clone)]
pub struct TracedApp {
    plain: crate::Router,
    traced: crate::Router,
}

impl TracedApp {
    /// Pair `router` with its route-recording twin (a router without routes
    /// is used as is: axum rejects a `route_layer` on it).
    pub fn new(router: crate::Router) -> Self {
        let traced = if router.has_routes() {
            router.clone().route_layer(RecordRouteLayer)
        } else {
            router.clone()
        };
        Self {
            plain: router,
            traced,
        }
    }

    /// The router to dispatch — the twin inside a recording dispatch span —
    /// lent by `&mut`: the registry keeps a copy of the app per thread and
    /// calls it in place, so no router is cloned per dispatch.
    pub fn router_mut(&mut self) -> &mut crate::Router {
        if in_dispatch_span() {
            &mut self.traced
        } else {
            &mut self.plain
        }
    }
}

/// `route_layer` that records the matched route template.
#[derive(Clone, Copy)]
pub struct RecordRouteLayer;

impl<S> tower::Layer<S> for RecordRouteLayer {
    type Service = RecordRoute<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RecordRoute(inner)
    }
}

/// Service half of [`RecordRouteLayer`]: runs after axum routed the
/// request (so `MatchedPath` is set) and inside the dispatch span's poll.
#[derive(Clone)]
pub struct RecordRoute<S>(S);

impl<S: tower::Service<axum::extract::Request>> tower::Service<axum::extract::Request>
    for RecordRoute<S>
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: axum::extract::Request) -> Self::Future {
        if let Some(route) = request.extensions().get::<axum::extract::MatchedPath>() {
            record_route(route.as_str());
        }
        self.0.call(request)
    }
}

/// Record the matched route template onto the current dispatch span.
fn record_route(route: &str) {
    with_dispatch_span(|span| {
        if let Some(span) = span {
            span.record("route", route);
        }
    });
}

/// Record the response status onto the current dispatch span.
pub fn record_status(status: u16) {
    with_dispatch_span(|span| {
        if let Some(span) = span {
            span.record("status", status);
        }
    });
}

/// Hook for every synthesised error response (`wire::error_wire`): record
/// its status on the current dispatch span and emit the matching event.
pub fn error_response(status: u16, detail: &str) {
    record_status(status);
    match status {
        400 => tracing::warn!(status, detail, "vespera dispatch: malformed request"),
        413 => tracing::warn!(
            status,
            detail,
            "vespera dispatch: request exceeds size limit"
        ),
        431 => tracing::warn!(status, detail, "vespera dispatch: too many request headers"),
        // 503 covers shutdown, the async in-flight cap and the DIRECT stash
        // ceiling: the message stays neutral, `detail` names the cause.
        503 => tracing::warn!(status, detail, "vespera dispatch: service unavailable"),
        504 => tracing::warn!(status, detail, "vespera dispatch: deadline exceeded"),
        0..500 => tracing::warn!(status, detail, "vespera dispatch: request rejected"),
        _ => tracing::error!(status, detail, "vespera dispatch: internal error"),
    }
}

/// `status` recorded for a stream whose host sink stopped accepting the
/// response body — the client went away (nginx's "client closed request").
pub const CLIENT_CLOSED_STATUS: u16 = 499;

/// Hook for every streaming outcome, called inside the dispatch span once
/// the response body drained (or stopped): a [`crate::StreamOutcome::BodyError`]
/// is an engine `500` (ERROR event, like [`error_response`]); a
/// [`crate::StreamOutcome::SinkStopped`] means the host's sink stopped
/// accepting the body — usually a client that disconnected — so it records
/// [`CLIENT_CLOSED_STATUS`] and emits only a DEBUG event.
pub fn stream_outcome(outcome: crate::StreamOutcome) {
    match outcome {
        crate::StreamOutcome::Complete => {}
        crate::StreamOutcome::BodyError => {
            error_response(500, crate::internal::BODY_STREAM_ERROR_MSG);
        }
        crate::StreamOutcome::SinkStopped => {
            record_status(CLIENT_CLOSED_STATUS);
            tracing::debug!(
                status = CLIENT_CLOSED_STATUS,
                "vespera dispatch: response sink stopped (client disconnected)"
            );
        }
    }
}

/// The span of the dispatch being polled on this thread, for what goes on after
/// it ([`reenter`]).  Never a span of the host's: `Span::none()` outside a
/// dispatch, or when no subscriber records it.
pub fn dispatch_span() -> Span {
    with_dispatch_span(|span| span.cloned().unwrap_or_else(Span::none))
}

/// The dispatch span of a call that has returned, entered again and published
/// ([`with_dispatch_span`]) until this drops.
pub struct Reentered<'a> {
    _current: Option<DispatchSpanScope>,
    _entered: tracing::span::Entered<'a>,
}

/// Work on a response that did not fit its buffer goes on after the call that
/// produced it, but belongs to that call's `span`.
pub fn reenter(span: &Span) -> Reentered<'_> {
    Reentered {
        // `Span::none()`: nothing to publish.
        _current: (!span.is_disabled()).then(|| DispatchSpanScope::enter(span)),
        _entered: span.enter(),
    }
}

/// Run `rest` inside `span` ([`reenter`]) and `report` its answer there; a
/// panic is reported as in [`instrument`].  Pinned by the caller, `rest` is
/// stored once (see `bounded::Deadline::run`).
pub fn in_span<'a, T>(
    span: &'a Span,
    mut rest: Pin<&'a mut impl Future<Output = T>>,
    report: impl Fn(&T),
) -> impl Future<Output = T> {
    std::future::poll_fn(move |cx| {
        let _span = reenter(span);
        let recording = (!span.is_disabled()).then_some(span);
        let polled = PanicGuard(recording).poll(rest.as_mut(), cx);
        if let Poll::Ready(answer) = &polled {
            report(answer);
        }
        polled
    })
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::sync::{Arc, Mutex};

    use tower::ServiceExt;
    use tracing::field::{Field, Visit};
    use tracing::span::{Id, Record};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    use super::*;

    /// Collects every `route` value recorded onto any span.
    #[derive(Clone, Default)]
    struct Routes(Arc<Mutex<Vec<String>>>);

    struct RouteVisitor<'a>(&'a mut Vec<String>);

    impl Visit for RouteVisitor<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == "route" {
                self.0.push(format!("{value:?}"));
            }
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for Routes {
        fn on_record(&self, _: &Id, values: &Record<'_>, _: Context<'_, S>) {
            values.record(&mut RouteVisitor(&mut self.0.lock().unwrap()));
        }
    }

    /// Dispatch `GET /x` through `router` inside a recording
    /// `vespera.dispatch` span; the routes it recorded.
    fn routes_recorded_by(router: crate::Router) -> Vec<String> {
        let captured = Routes::default();
        let subscriber = tracing_subscriber::registry().with(captured.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("vespera.dispatch", route = Empty);
            let _entered = span.enter();
            // Published like `instrument` publishes the span for a poll.
            let _current = DispatchSpanScope::enter(&span);
            let request = axum::extract::Request::get("/x")
                .body(axum::body::Body::empty())
                .expect("request");
            let response = runtime
                .block_on(router.oneshot(request))
                .expect("infallible");
            assert_eq!(response.status(), 200);
        });
        captured.0.lock().unwrap().clone()
    }

    /// `in_span` passes a pending tail through (a resumable overflow whose
    /// body waits) and reports the outcome once it completes.
    #[test]
    fn in_span_passes_a_waiting_tail_through() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let tail = std::pin::pin!(async {
            tokio::task::yield_now().await;
            crate::StreamOutcome::Complete
        });
        let reported = Cell::new(None);
        let outcome = runtime.block_on(in_span(&Span::none(), tail, |outcome| {
            assert_eq!(reported.replace(Some(*outcome)), None, "reported once");
        }));
        assert_eq!(outcome, crate::StreamOutcome::Complete);
        assert_eq!(reported.get(), Some(outcome));
    }

    #[test]
    fn router_without_a_dispatch_span_is_the_uninstrumented_one() {
        let app =
            TracedApp::new(crate::Router::new().route("/x", axum::routing::get(|| async { "x" })));
        // Picked with no subscriber (so no recording dispatch span): the
        // plain router, which has no route-recording layer.
        assert_eq!(
            routes_recorded_by(app.clone().router_mut().clone()),
            Vec::<String>::new()
        );
        // Control: the twin records the matched route template.
        assert_eq!(routes_recorded_by(app.traced.clone()), ["\"/x\""]);
    }
}
