//! `tracing` instrumentation (cargo feature `tracing`): the per-dispatch
//! `vespera.dispatch` span and the error / panic events, captured with a
//! `Registry` + a tiny collecting `Layer`.
//!
//! Own test binary: it pins a small ingress cap (process-global `OnceLock`)
//! and registers its own default app.
#![cfg(feature = "tracing")]

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::ops::ControlFlow;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::routing::get;
use futures_util::StreamExt;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use vespera_inprocess::{
    DirectWriteResult, PendingDirectResponse, RequestChunk, ResumableDirectWrite, Router,
    StreamOutcome, dispatch_bidirectional_streaming, dispatch_from_bytes,
    dispatch_from_bytes_async, dispatch_into, dispatch_into_async_borrowed_resumable,
    dispatch_streaming_async, dispatch_streaming_with_header_async, error_wire, register_app,
    register_app_named, set_max_request_bytes,
};

const CAP: usize = 4096;

// ── Capture layer ─────────────────────────────────────────────────────

type Fields = BTreeMap<String, String>;

#[derive(Debug)]
struct SpanRec {
    name: &'static str,
    fields: Fields,
}

#[derive(Debug)]
struct EventRec {
    level: Level,
    fields: Fields,
    /// Name of the span the event belongs to (explicit or contextual parent).
    span: Option<&'static str>,
}

#[derive(Default)]
struct State {
    spans: Vec<SpanRec>,
    by_id: BTreeMap<u64, usize>,
    events: Vec<EventRec>,
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<State>>);

struct Visitor<'a>(&'a mut Fields);

impl Visit for Visitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut fields = Fields::new();
        attrs.record(&mut Visitor(&mut fields));
        let mut state = self.0.lock().unwrap();
        let index = state.spans.len();
        state.spans.push(SpanRec {
            name: attrs.metadata().name(),
            fields,
        });
        state.by_id.insert(id.into_u64(), index);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        let mut state = self.0.lock().unwrap();
        let index = state.by_id[&id.into_u64()];
        values.record(&mut Visitor(&mut state.spans[index].fields));
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::new();
        event.record(&mut Visitor(&mut fields));
        let span = ctx.event_span(event).map(|span| span.name());
        self.0.lock().unwrap().events.push(EventRec {
            level: *event.metadata().level(),
            fields,
            span,
        });
    }
}

impl Capture {
    /// Run `f` with this layer as the thread's subscriber.
    fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        let subscriber = tracing_subscriber::registry().with(self.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            f()
        })
    }

    /// The single `vespera.dispatch` span recorded so far.
    fn dispatch_span(&self) -> Fields {
        let state = self.0.lock().unwrap();
        let mut spans = state.spans.iter().filter(|s| s.name == "vespera.dispatch");
        let span = spans.next().expect("a vespera.dispatch span");
        assert!(spans.next().is_none(), "exactly one dispatch span");
        span.fields.clone()
    }

    fn events(&self) -> Vec<(Level, String, Option<&'static str>)> {
        let state = self.0.lock().unwrap();
        state
            .events
            .iter()
            .map(|e| (e.level, e.fields["message"].clone(), e.span))
            .collect()
    }
}

// ── Fixtures ──────────────────────────────────────────────────────────

async fn panics() -> &'static str {
    panic!("handler boom")
}

/// One body chunk, then a body error (after the header was committed).
async fn broken() -> axum::body::Body {
    axum::body::Body::from_stream(futures_util::stream::iter([
        Ok(bytes::Bytes::from_static(b"partial")),
        Err(std::io::Error::other("body boom")),
    ]))
}

/// Two body chunks, the second one large, then a body error.
async fn broken_later() -> axum::body::Body {
    axum::body::Body::from_stream(futures_util::stream::iter([
        Ok(bytes::Bytes::from_static(b"partial")),
        Ok(bytes::Bytes::from_static(&[b'x'; 4096])),
        Err(std::io::Error::other("body boom")),
    ]))
}

/// One body chunk, then a body that panics.
async fn panics_later() -> axum::body::Body {
    axum::body::Body::from_stream(futures_util::stream::iter(0..2).map(|frame| {
        assert_eq!(frame, 0, "body boom");
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"partial"))
    }))
}

/// An endless-looking `text/event-stream` body (one event is enough here).
async fn events() -> axum::response::Response {
    axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
        .body(axum::body::Body::from(&b"data: tick\n\n"[..]))
        .unwrap()
}

fn app() -> Router {
    Router::new()
        .route("/ok", get(|| async { "ok" }).post(|| async { "posted" }))
        .route("/broken", get(broken))
        .route("/broken-later", get(broken_later))
        .route("/events", get(events))
        .route("/panic", get(panics))
        .route("/panics-later", get(panics_later))
        .route("/users/{id}/tokens/{token}", get(|| async { "user" }))
}

/// Every test of this binary holds this lock for its whole body. The
/// callsite interest cache is process-global, so a scoped subscriber that
/// another test installs or drops mid-dispatch can leave the `vespera.dispatch`
/// callsite cached as `never` for a capture-only test (see
/// `Capture::run`). Serializing the tests keeps each capture's interest
/// evaluation to its own subscriber.
static SERIAL: Mutex<()> = Mutex::new(());

fn setup() -> MutexGuard<'static, ()> {
    // Poison-tolerant: one failing test must not cascade into the others.
    let guard = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = set_max_request_bytes(CAP);
    register_app(app);
    register_app_named("admin", app);
    register_app_named("empty", Router::new);
    guard
}

fn wire(header: &str, body: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    wire.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
    wire.extend_from_slice(header.as_bytes());
    wire.extend_from_slice(body);
    wire
}

fn get_wire(path: &str) -> Vec<u8> {
    wire(&format!(r#"{{"v":1,"method":"GET","path":"{path}"}}"#), b"")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn status_of(wire: &[u8]) -> u16 {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    u16::try_from(header["status"].as_u64().unwrap()).unwrap()
}

fn field<'a>(fields: &'a Fields, name: &str) -> &'a str {
    fields.get(name).map_or("<unset>", String::as_str)
}

// ── Tests ─────────────────────────────────────────────────────────────

#[test]
fn success_span_records_request_status_and_duration() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        dispatch_from_bytes(
            wire(
                r#"{"v":1,"method":"GET","path":"/ok","query":"token=secret"}"#,
                b"",
            ),
            &runtime(),
        )
    });
    assert_eq!(status_of(&resp), 200);
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "mode"), "bytes");
    assert_eq!(field(&span, "method"), "GET");
    assert_eq!(field(&span, "route"), "/ok");
    assert_eq!(field(&span, "app"), "_default");
    assert_eq!(field(&span, "status"), "200");
    assert_eq!(field(&span, "panicked"), "false");
    assert!(field(&span, "duration_ms").parse::<f64>().unwrap() >= 0.0);
    assert!(
        !format!("{span:?}").contains("secret"),
        "query leaked: {span:?}"
    );
    assert!(capture.events().is_empty(), "{:?}", capture.events());
}

#[test]
fn path_query_suffix_is_never_recorded_and_named_app_is() {
    let _guard = setup();
    let capture = Capture::default();
    capture.run(|| {
        dispatch_from_bytes(
            wire(
                r#"{"v":1,"method":"GET","path":"/ok?token=secret","app":"admin"}"#,
                b"",
            ),
            &runtime(),
        )
    });
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "route"), "/ok");
    assert_eq!(field(&span, "app"), "admin");
    assert!(
        !format!("{span:?}").contains("secret"),
        "query leaked: {span:?}"
    );
}

#[test]
fn route_template_is_recorded_never_the_concrete_path() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        dispatch_from_bytes(
            get_wire("/users/alice@example.com/tokens/s3cr3t"),
            &runtime(),
        )
    });
    assert_eq!(status_of(&resp), 200);
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "route"), "/users/{id}/tokens/{token}");
    assert!(!span.contains_key("path"), "{span:?}");
    let dump = format!("{span:?}");
    assert!(
        !dump.contains("s3cr3t") && !dump.contains("alice"),
        "{dump}"
    );
}

#[test]
fn unmatched_requests_and_route_less_apps_record_no_route() {
    let _guard = setup();
    for (header, app) in [
        (
            r#"{"v":1,"method":"GET","path":"/missing/s3cr3t"}"#,
            "_default",
        ),
        (
            r#"{"v":1,"method":"GET","path":"/ok","app":"empty"}"#,
            "empty",
        ),
    ] {
        let capture = Capture::default();
        let resp = capture.run(|| dispatch_from_bytes(wire(header, b""), &runtime()));
        assert_eq!(status_of(&resp), 404);
        let span = capture.dispatch_span();
        assert_eq!(field(&span, "route"), "<unset>");
        assert_eq!(field(&span, "app"), app);
        assert_eq!(field(&span, "status"), "404");
        assert!(!format!("{span:?}").contains("s3cr3t"));
    }
}

#[test]
fn spawned_buffered_dispatch_is_async_mode() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        runtime()
            .block_on(async { tokio::spawn(dispatch_from_bytes_async(get_wire("/ok"))).await })
            .unwrap()
    });
    assert_eq!(status_of(&resp), 200);
    assert_eq!(field(&capture.dispatch_span(), "mode"), "async");
}

/// A dispatch made while its thread already unwinds from a panic of its own
/// (a guard that dispatches from its `Drop`) is not the one that panicked.
#[test]
fn a_dispatch_made_while_unwinding_is_not_recorded_as_panicked() {
    struct DispatchOnDrop;
    impl Drop for DispatchOnDrop {
        fn drop(&mut self) {
            assert!(std::thread::panicking());
            let resp = dispatch_from_bytes(get_wire("/ok"), &runtime());
            assert_eq!(status_of(&resp), 200);
        }
    }
    let _guard = setup();
    let capture = Capture::default();
    let caught = capture.run(|| {
        std::panic::catch_unwind(|| {
            let _dispatching = DispatchOnDrop;
            panic!("unrelated");
        })
    });
    assert!(caught.is_err());
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "panicked"), "false");
    assert_eq!(field(&span, "status"), "200");
    assert!(capture.events().is_empty(), "{:?}", capture.events());
}

#[test]
fn panic_marks_span_and_emits_error_event() {
    let _guard = setup();
    let capture = Capture::default();
    let caught = capture
        .run(|| std::panic::catch_unwind(|| dispatch_from_bytes(get_wire("/panic"), &runtime())));
    assert!(caught.is_err(), "the handler panic propagates to the host");
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "panicked"), "true");
    assert_eq!(field(&span, "status"), "500");
    assert_eq!(field(&span, "route"), "/panic");
    assert!(field(&span, "duration_ms").parse::<f64>().is_ok());
    assert_eq!(
        capture.events(),
        [(
            Level::ERROR,
            "vespera dispatch panicked".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// With a warn-level filter the dispatch span is disabled (nothing is
/// recorded on it), yet a handler panic must still emit the ERROR event the
/// module docs promise, without a parent span.
#[test]
fn panic_under_a_disabled_span_still_emits_error_event() {
    let _guard = setup();
    let capture = Capture::default();
    let subscriber =
        tracing_subscriber::registry().with(capture.clone().with_filter(LevelFilter::WARN));
    let caught = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        std::panic::catch_unwind(|| dispatch_from_bytes(get_wire("/panic"), &runtime()))
    });
    assert!(caught.is_err(), "the handler panic propagates to the host");
    assert_eq!(
        capture.events(),
        [(Level::ERROR, "vespera dispatch panicked".to_owned(), None)]
    );
}

/// The same disabled-span panic, but inside an enabled host span (a `WARN`
/// request span the host opened around the dispatch): the event must still
/// have no parent, not attach to the host's span.
#[test]
fn panic_under_a_disabled_span_inside_a_host_span_has_no_parent() {
    let _guard = setup();
    let capture = Capture::default();
    let subscriber =
        tracing_subscriber::registry().with(capture.clone().with_filter(LevelFilter::WARN));
    let caught = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        let host = tracing::warn_span!("request");
        let _entered = host.enter();
        std::panic::catch_unwind(|| dispatch_from_bytes(get_wire("/panic"), &runtime()))
    });
    assert!(caught.is_err(), "the handler panic propagates to the host");
    assert_eq!(
        capture.events(),
        [(Level::ERROR, "vespera dispatch panicked".to_owned(), None)]
    );
}

#[test]
fn oversized_request_is_413_with_warn_event() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        dispatch_from_bytes(
            wire(r#"{"v":1,"method":"POST","path":"/ok"}"#, &[b'x'; CAP]),
            &runtime(),
        )
    });
    assert_eq!(status_of(&resp), 413);
    assert_eq!(field(&capture.dispatch_span(), "status"), "413");
    assert_eq!(
        capture.events(),
        [(
            Level::WARN,
            "vespera dispatch: request exceeds size limit".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

#[test]
fn malformed_wire_is_400_with_warn_event() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| dispatch_from_bytes(vec![0, 0], &runtime()));
    assert_eq!(status_of(&resp), 400);
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "status"), "400");
    assert_eq!(field(&span, "method"), "<unset>", "nothing parsed");
    assert_eq!(
        capture.events(),
        [(
            Level::WARN,
            "vespera dispatch: malformed request".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

#[test]
fn unknown_app_is_a_rejected_request() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        dispatch_from_bytes(
            wire(r#"{"v":1,"method":"GET","path":"/ok","app":"nope"}"#, b""),
            &runtime(),
        )
    });
    assert_eq!(status_of(&resp), 404);
    let span = capture.dispatch_span();
    // Only the span's `app` field withholds the raw client value of an app
    // that did not resolve; the WARN event's detail text (the 404 "no app
    // registered with name ..." message) does name it.
    assert_eq!(field(&span, "app"), "<unset>");
    assert_eq!(field(&span, "status"), "404");
    assert_eq!(
        capture.events(),
        [(
            Level::WARN,
            "vespera dispatch: request rejected".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// Round 11: `app` is recorded from the RESOLVED name only — trimmed like the
/// registry looks it up, and never for an invalid (`400`) name, whose raw
/// client text would otherwise reach every subscriber's span.  Round 23: the
/// invalid-name WARN event's `detail` echoes at most 64 bytes, because the
/// length check runs first and rejects anything longer.
#[test]
fn app_field_is_the_resolved_name_never_the_raw_client_value() {
    let _guard = setup();
    // Past the 64-byte name limit, under the suite's 4 KiB request cap.
    let long = "x".repeat(2 * 1024);
    // Long AND invalid: the length check runs first, so the too-long message
    // is returned and the name is not echoed at all.
    let long_invalid = format!("{long}!");
    for (app, status, recorded) in [
        (" admin ", 200, "admin"),
        ("bad name!", 400, "<unset>"),
        (long.as_str(), 400, "<unset>"),
        (long_invalid.as_str(), 400, "<unset>"),
    ] {
        let capture = Capture::default();
        let header = format!(r#"{{"v":1,"method":"GET","path":"/ok","app":"{app}"}}"#);
        let resp = capture.run(|| dispatch_from_bytes(wire(&header, b""), &runtime()));
        assert_eq!(status_of(&resp), status);
        let span = capture.dispatch_span();
        assert_eq!(field(&span, "app"), recorded);
        assert!(!format!("{span:?}").contains("xxxxxxxx"), "{span:?}");
        let state = capture.0.lock().unwrap();
        let logged = format!("{:?}{:?}", state.spans, state.events);
        assert!(!logged.contains(&"x".repeat(65)), "{logged:.512}");
    }
}

/// Round 12: `method` is client text too — standard methods are recorded
/// verbatim, every other (extension or invalid) one as the fixed `_OTHER`,
/// and the `405` event's `detail` echoes at most a 64-byte prefix.
#[test]
fn method_field_is_bucketed_never_the_raw_client_value() {
    let _guard = setup();
    let long = "x".repeat(2 * 1024);
    let invalid = format!("BAD {long}");
    for (method, status, recorded) in [
        ("POST", 200, "POST"),
        ("XCUSTOM", 405, "_OTHER"),
        ("get", 405, "_OTHER"),
        (invalid.as_str(), 405, "_OTHER"),
    ] {
        let capture = Capture::default();
        let header = format!(r#"{{"v":1,"method":"{method}","path":"/ok"}}"#);
        let resp = capture.run(|| dispatch_from_bytes(wire(&header, b""), &runtime()));
        assert_eq!(status_of(&resp), status, "{method:.16}");
        let span = capture.dispatch_span();
        assert_eq!(field(&span, "method"), recorded);
        let state = capture.0.lock().unwrap();
        let logged = format!("{:?}{:?}", state.spans, state.events);
        assert!(!logged.contains(&"x".repeat(65)), "{logged:.512}");
    }
    let capture = Capture::default();
    let header = format!(r#"{{"v":1,"method":"{invalid}","path":"/ok"}}"#);
    let resp = capture.run(|| dispatch_from_bytes(wire(&header, b""), &runtime()));
    let len = u32::from_be_bytes(resp[..4].try_into().unwrap()) as usize;
    let expected = format!(
        "Method Not Allowed: 'BAD {}...' is not a valid HTTP method",
        "x".repeat(60)
    );
    assert_eq!(String::from_utf8_lossy(&resp[4 + len..]), expected);
    let state = capture.0.lock().unwrap();
    assert_eq!(state.events.len(), 1);
    assert_eq!(state.events[0].fields["detail"], expected);
}

#[test]
fn direct_streaming_and_bidirectional_modes() {
    let _guard = setup();
    let capture = Capture::default();
    capture.run(|| {
        let rt = runtime();
        let mut out = vec![0u8; 1024];
        let written = dispatch_into(get_wire("/ok"), &mut out, &rt);
        assert!(matches!(written, DirectWriteResult::Complete(_)));
        rt.block_on(dispatch_streaming_async(get_wire("/ok"), |_| {
            ControlFlow::Continue(())
        }));
        rt.block_on(dispatch_bidirectional_streaming(
            get_wire("/ok"),
            || RequestChunk::End,
            |_| ControlFlow::Continue(()),
        ));
    });
    let state = capture.0.lock().unwrap();
    let modes: Vec<_> = state
        .spans
        .iter()
        .map(|s| (s.fields["mode"].as_str(), s.fields["status"].as_str()))
        .collect();
    assert_eq!(
        modes,
        [
            ("direct", "200"),
            ("streaming", "200"),
            ("bidirectional", "200")
        ]
    );
}

/// A host sink that stops accepting the body (the client went away) is not
/// an engine error: the span records `499` and only a DEBUG event is
/// emitted — inside the span, although the bidirectional entry point builds
/// its `500` wire after the span closed.
#[test]
fn sink_stop_is_a_client_disconnect_not_an_error() {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        runtime().block_on(dispatch_bidirectional_streaming(
            get_wire("/ok"),
            || RequestChunk::End,
            |_| ControlFlow::Break(()),
        ))
    });
    assert_eq!(status_of(&resp), 500);
    assert_eq!(field(&capture.dispatch_span(), "status"), "499");
    assert_eq!(
        capture.events(),
        [(
            Level::DEBUG,
            "vespera dispatch: response sink stopped (client disconnected)".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// A pre-header error response (here `404` for an unknown app) whose body the
/// host sink refuses is a client disconnect too: `499` and a DEBUG event
/// inside the span, after the WARN for the rejection, not a WARN-only end state.
#[test]
fn pre_header_error_sink_stop_is_a_client_disconnect_inside_the_span() {
    let _guard = setup();
    let capture = Capture::default();
    let outcome = capture.run(|| {
        runtime().block_on(dispatch_streaming_with_header_async(
            wire(r#"{"v":1,"method":"GET","path":"/ok","app":"nope"}"#, b""),
            |_| {},
            |_| ControlFlow::Break(()),
        ))
    });
    assert_eq!(outcome, StreamOutcome::SinkStopped);
    assert_eq!(field(&capture.dispatch_span(), "status"), "499");
    assert_eq!(
        capture.events(),
        [
            (
                Level::WARN,
                "vespera dispatch: request rejected".to_owned(),
                Some("vespera.dispatch")
            ),
            (
                Level::DEBUG,
                "vespera dispatch: response sink stopped (client disconnected)".to_owned(),
                Some("vespera.dispatch")
            ),
        ]
    );
}

/// A response body that errors after the header is an engine `500`,
/// reported once and inside the span in every streaming mode.
#[rstest::rstest]
#[case::streaming("streaming")]
#[case::bidirectional("bidirectional")]
fn post_header_body_error_is_an_error_event_inside_the_span(#[case] mode: &str) {
    let _guard = setup();
    let capture = Capture::default();
    let resp = capture.run(|| {
        let rt = runtime();
        if mode == "streaming" {
            rt.block_on(dispatch_streaming_async(get_wire("/broken"), |_| {
                ControlFlow::Continue(())
            }))
        } else {
            rt.block_on(dispatch_bidirectional_streaming(
                get_wire("/broken"),
                || RequestChunk::End,
                |_| ControlFlow::Continue(()),
            ))
        }
    });
    assert_eq!(status_of(&resp), 500);
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "mode"), mode);
    assert_eq!(field(&span, "status"), "500");
    assert_eq!(
        capture.events(),
        [(
            Level::ERROR,
            "vespera dispatch: internal error".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

#[test]
fn error_wire_events_by_status_outside_a_dispatch() {
    let _guard = setup();
    let capture = Capture::default();
    capture.run(|| {
        // A host span with a `status` field is never written to.
        let host = tracing::info_span!("host", status = tracing::field::Empty);
        let _entered = host.enter();
        for status in [431, 503, 504, 405, 500] {
            let _ = error_wire(status, "detail");
        }
    });
    let messages: Vec<_> = capture
        .events()
        .into_iter()
        .map(|(level, message, _)| (level, message))
        .collect();
    assert_eq!(
        messages,
        [
            (
                Level::WARN,
                "vespera dispatch: too many request headers".to_owned()
            ),
            (
                Level::WARN,
                "vespera dispatch: service unavailable".to_owned()
            ),
            (
                Level::WARN,
                "vespera dispatch: deadline exceeded".to_owned()
            ),
            (Level::WARN, "vespera dispatch: request rejected".to_owned()),
            (Level::ERROR, "vespera dispatch: internal error".to_owned()),
        ]
    );
    let state = capture.0.lock().unwrap();
    assert!(!state.spans[0].fields.contains_key("status"));
}

/// A resumable overflow of a `text/event-stream` body is streamed after its
/// `direct` dispatch span closed: the sink stop is still `499` plus a DEBUG
/// event inside that span (the stash path the JNI `DirectStash.stream0` uses).
#[test]
fn resumable_overflow_stream_stop_is_reported_inside_the_direct_span() {
    let _guard = setup();
    let capture = Capture::default();
    let outcome = capture.run(|| {
        let rt = runtime();
        let mut out = [0u8; 8];
        let ResumableDirectWrite::Overflow(pending) = rt.block_on(
            dispatch_into_async_borrowed_resumable(&get_wire("/events"), &mut out),
        ) else {
            panic!("the response does not fit an 8-byte buffer");
        };
        rt.block_on(pending.stream(|_| {}, |_| ControlFlow::Break(())))
    });
    assert_eq!(outcome, StreamOutcome::SinkStopped);
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "mode"), "direct");
    assert_eq!(field(&span, "status"), "499");
    assert_eq!(
        capture.events(),
        [(
            Level::DEBUG,
            "vespera dispatch: response sink stopped (client disconnected)".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// The same for a response that did not fit a second, larger buffer either:
/// streaming its rest is still part of the dispatch that produced it.
#[test]
fn a_twice_overflowed_response_streams_inside_its_dispatch_span() {
    let _guard = setup();
    let capture = Capture::default();
    let outcome = capture.run(|| {
        let rt = runtime();
        let mut out = [0u8; 1024];
        let first = rt.block_on(dispatch_into_async_borrowed_resumable(
            &get_wire("/broken-later"),
            &mut out[..8],
        ));
        let ResumableDirectWrite::Overflow(pending) = first else {
            panic!("the response does not fit an 8-byte buffer");
        };
        let ResumableDirectWrite::Overflow(pending) = rt.block_on(pending.write_into(&mut out))
        else {
            panic!("the second chunk does not fit 1 KiB");
        };
        rt.block_on(pending.stream(|_| {}, |_| ControlFlow::Continue(())))
    });
    assert_eq!(outcome, StreamOutcome::BodyError);
    assert_eq!(field(&capture.dispatch_span(), "status"), "500");
    assert_eq!(
        capture.events(),
        [(
            Level::ERROR,
            "vespera dispatch: internal error".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// What is left of a response that did not fit its buffer: `GET path` with
/// room for nothing but the start of its header.
fn overflow(rt: &tokio::runtime::Runtime, path: &str) -> PendingDirectResponse {
    let first = rt.block_on(dispatch_into_async_borrowed_resumable(
        &get_wire(path),
        &mut [0; 8],
    ));
    let ResumableDirectWrite::Overflow(pending) = first else {
        panic!("the response does not fit an 8-byte buffer");
    };
    pending
}

/// The body error of a response that is written into a larger buffer is the
/// answer of the dispatch that produced it.
#[test]
fn a_body_error_of_a_continued_write_is_recorded_on_its_dispatch_span() {
    let _guard = setup();
    let capture = Capture::default();
    let mut out = [0; 8192];
    let written = capture.run(|| {
        let rt = runtime();
        rt.block_on(overflow(&rt, "/broken-later").write_into(&mut out))
    });
    assert!(matches!(written, ResumableDirectWrite::Complete(_)));
    assert_eq!(status_of(&out), 500);
    assert_eq!(field(&capture.dispatch_span(), "status"), "500");
    assert_eq!(
        capture.events(),
        [(
            Level::ERROR,
            "vespera dispatch: internal error".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// A body that panics while the rest of its response is written into a larger
/// buffer or streamed: reported like a panic of the dispatch itself, though
/// that has returned.
#[rstest::rstest]
#[case::written(|rt: &tokio::runtime::Runtime, pending: PendingDirectResponse| {
    let _ = rt.block_on(pending.write_into(&mut [0; 8192]));
})]
#[case::streamed(|rt: &tokio::runtime::Runtime, pending: PendingDirectResponse| {
    let _ = rt.block_on(pending.stream(|_| {}, |_| ControlFlow::Continue(())));
})]
fn a_body_that_panics_after_an_overflow_marks_its_dispatch_span(
    #[case] go_on: fn(&tokio::runtime::Runtime, PendingDirectResponse),
) {
    let _guard = setup();
    let capture = Capture::default();
    let caught = capture.run(|| {
        let rt = runtime();
        let pending = overflow(&rt, "/panics-later");
        std::panic::catch_unwind(AssertUnwindSafe(|| go_on(&rt, pending)))
    });
    assert!(caught.is_err(), "the panic propagates to the host");
    let span = capture.dispatch_span();
    assert_eq!(field(&span, "panicked"), "true");
    assert_eq!(field(&span, "status"), "500");
    assert_eq!(
        capture.events(),
        [(
            Level::ERROR,
            "vespera dispatch panicked".to_owned(),
            Some("vespera.dispatch")
        )]
    );
}

/// A response that did not fit goes on in the span of its dispatch or in none:
/// under a filter that leaves the dispatch span out, the host's own span around
/// it is not written to.
#[test]
fn an_overflow_under_a_disabled_span_never_writes_to_the_host_span() {
    let _guard = setup();
    let capture = Capture::default();
    let subscriber =
        tracing_subscriber::registry().with(capture.clone().with_filter(LevelFilter::WARN));
    let outcome = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        let host = tracing::warn_span!("host", status = tracing::field::Empty);
        let _entered = host.enter();
        let rt = runtime();
        let pending = overflow(&rt, "/events");
        rt.block_on(pending.stream(|_| {}, |_| ControlFlow::Break(())))
    });
    assert_eq!(outcome, StreamOutcome::SinkStopped);
    let state = capture.0.lock().unwrap();
    assert_eq!(state.spans.len(), 1, "{:?}", state.spans);
    assert!(!state.spans[0].fields.contains_key("status"));
}

/// Smoke test only: with no subscriber a dispatch still succeeds.  Which
/// router is handed out without a recording dispatch span is asserted by the
/// `obs` unit test `router_without_a_dispatch_span_is_the_uninstrumented_one`
/// (a disabled span cannot be observed from here).
#[test]
fn no_subscriber_dispatch_smoke() {
    let _guard = setup();
    assert_eq!(
        status_of(&dispatch_from_bytes(get_wire("/ok"), &runtime())),
        200
    );
}
