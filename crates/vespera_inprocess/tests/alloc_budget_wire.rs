//! Allocation budgets of the wire codec, through the public dispatch API: what
//! the header of a request and of a response adds to a dispatch (the sibling of
//! `alloc_budget.rs`, in its own binary so that its single `#[test]` owns the
//! process-global counters).
//!
//! Every figure is a **difference** between two dispatches, or an exact size,
//! so none depends on the features the crate is built with.

use std::alloc::{GlobalAlloc, Layout, System};
use std::convert::Infallible;
use std::ops::ControlFlow;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use vespera_inprocess::{
    __dispatch_apart as dispatch_apart, DirectWriteResult, dispatch_from_bytes,
    dispatch_into_async_borrowed, dispatch_streaming_async, dispatch_streaming_with_header_async,
    error_wire, handler_ran_error_wire, panic_error_wire, register_app,
};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static REALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method delegates to the `System` allocator with the exact
// same arguments; only relaxed counters are bumped first.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size.saturating_sub(layout.size()), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// `(allocations, reallocations, bytes)` of one `op`, after two settling ones.
fn cost<T>(mut op: impl FnMut() -> T) -> (usize, usize, usize) {
    let counters = || [&ALLOCS, &REALLOCS, &BYTES].map(|counter| counter.load(Ordering::Relaxed));
    drop(op());
    drop(op());
    let before = counters();
    let result = op();
    let after = counters();
    drop(result);
    (
        after[0] - before[0],
        after[1] - before[1],
        after[2] - before[2],
    )
}

static FILE: [u8; 1024 * 1024] = [7; 1024 * 1024];

/// A header value of 4000 bytes, 6000 in the JSON.
static LONG: LazyLock<String> = LazyLock::new(|| "\"a".repeat(2000));

/// A 1 MiB download with this `content-disposition`.
fn download(disposition: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    let value = |text: &'static str| {
        HeaderValue::from_maybe_shared(Bytes::from_static(text.as_bytes())).unwrap()
    };
    headers.insert("content-type", value("application/pdf"));
    headers.insert("content-disposition", value(disposition));
    headers.insert(
        "cache-control",
        value("private, max-age=0, must-revalidate"),
    );
    headers.insert(
        "etag",
        value("\"33a64df551425fcc55e4d42a148795d9f25f89d4\""),
    );
    (headers, &FILE[..]).into_response()
}

/// 24 KiB in three frames; how long it gets is not known before its end.
async fn frames() -> Body {
    let frames = FILE.chunks(8 * 1024).take(3);
    let frames = frames.map(|frame| Ok::<_, Infallible>(Bytes::from_static(frame)));
    Body::from_stream(futures_util::stream::iter(frames))
}

/// A validation envelope, with an escape in it.
fn envelope(status: StatusCode) -> Response {
    let json = HeaderValue::from_static("application/json");
    let body = r#"{"errors":[{"path":"age","message":"greater than \"120\""}]}"#;
    (status, [(CONTENT_TYPE, json)], body).into_response()
}

fn app() -> Router {
    Router::new()
        .route("/ping", get(|| async { "pong" }))
        .route(
            "/plain",
            get(|| async { download("attachment; filename=quarterly-report.pdf") }),
        )
        .route(
            "/korea",
            get(|| async { download("attachment; filename=\"2026년 4분기 보고서.pdf\"") }),
        )
        .route("/large", get(|| async { download(&LONG) }))
        .route("/frames", get(frames))
        .route("/valid", get(|| async { envelope(StatusCode::OK) }))
        .route(
            "/wrong",
            get(|| async { envelope(StatusCode::UNPROCESSABLE_ENTITY) }),
        )
}

fn get_wire(path: &str, headers: &str) -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"GET","path":"{path}","headers":{{{headers}}}}}"#);
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    // Exactly sized, like the array a JNI call copies its request into.
    wire.shrink_to_fit();
    wire
}

#[test]
fn wire_headers_cost_what_they_must() {
    register_app(app);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dispatch = |wire: &[u8]| dispatch_from_bytes(wire.to_vec(), &runtime);

    // A response of known size is written into one allocation of that size,
    // whatever its header values hold: a quote, a backslash and every byte of a
    // non-ASCII file name take two bytes in the JSON.  (Reserved too short, the
    // body made the `Vec` grow to 2 MiB, copying what was there.)  The header is
    // written first, in memory the thread keeps: also a long one costs nothing.
    let [plain, korea, long] = ["/plain", "/korea", "/large"].map(|path| {
        let wire = get_wire(path, "");
        let response = dispatch(&wire);
        assert!(response.ends_with(&FILE));
        assert_eq!(response.capacity(), response.len(), "sized to the byte");
        let (allocs, reallocs, bytes) = cost(|| dispatch(&wire));
        (allocs, reallocs, bytes - response.len())
    });
    assert_eq!(plain, korea, "the response aside");
    assert_eq!(plain, long, "the response aside");
    assert_eq!(plain.1, 0, "nothing is reallocated");

    // So is a validation response, and hoisting its errors into the header
    // allocates nothing: it costs what the same body costs under a `200`.
    let [valid, wrong] = ["/valid", "/wrong"].map(|path| {
        let wire = get_wire(path, "");
        let response = dispatch(&wire);
        assert_eq!(response.capacity(), response.len(), "sized to the byte");
        let hoisted = br#","validation_errors":[{"path":"age","message":"greater than \"120\""}]"#;
        let found = response
            .windows(hoisted.len())
            .any(|window| window == hoisted);
        assert_eq!(found, path == "/wrong");
        let (allocs, reallocs, bytes) = cost(|| dispatch(&wire));
        (allocs, reallocs, bytes - response.len())
    });
    assert_eq!(valid, wrong, "the response aside");

    // Handed over apart from its header, the body is not copied at all: what is
    // allocated in its place is the header and the box of the two pieces.
    let wire = get_wire("/plain", "");
    let header = dispatch(&wire).len() - FILE.len();
    let apart = cost(|| {
        let response = runtime.block_on(dispatch_apart(wire.clone(), FILE.len()));
        assert_eq!(response.pieces().map(<[u8]>::len), [header, FILE.len()]);
        assert_eq!(response.pieces()[1].as_ptr(), FILE.as_ptr());
        response
    });
    let pieces = size_of::<(Vec<u8>, Bytes)>();
    assert_eq!(apart, (plain.0 + 1, 0, plain.2 + header + pieces));
    // A body one byte short of that is behind its header in one allocation.
    let whole = cost(|| runtime.block_on(dispatch_apart(wire.clone(), FILE.len() + 1)));
    assert_eq!(whole, (plain.0, 0, plain.2 + header + FILE.len()));

    // A streamed response lends its header to the host's callback without an
    // allocation; only the variant that returns the header makes one.  (Both
    // futures are boxed here: how `block_on` treats one depends on its size.)
    let wire = get_wire("/plain", "");
    let returned = cost(|| {
        let body = |_: &[u8]| ControlFlow::Continue(());
        runtime.block_on(Box::pin(dispatch_streaming_async(wire.clone(), body)))
    });
    let lent = cost(|| {
        let body = |_: &[u8]| ControlFlow::Continue(());
        let header = |header: &[u8]| assert!(header.len() > 4);
        let dispatch = dispatch_streaming_with_header_async(wire.clone(), header, body);
        runtime.block_on(Box::pin(dispatch))
    });
    assert_eq!((lent.0 + 1, lent.1), (returned.0, returned.1));

    // A direct write that does not fit only counts the response: it keeps no
    // copy of what `out` already holds.
    let mut out = vec![0; FILE.len() + 1024];
    for path in ["/plain", "/frames"] {
        let wire = get_wire(path, "");
        let needed = dispatch(&wire).len();
        let mut into = |room: usize, expected: DirectWriteResult| {
            cost(|| {
                let write = dispatch_into_async_borrowed(&wire, &mut out[..room]);
                assert_eq!(runtime.block_on(write), expected, "{path}");
            })
        };
        let fits = into(needed, DirectWriteResult::Complete(needed));
        for room in [needed - 1, 1024, 0] {
            let counted = into(room, DirectWriteResult::Overflow(needed));
            assert_eq!(counted, fits, "{path} into {room} bytes");
        }
    }

    // The escaped strings of a request header are decoded into memory the
    // thread keeps; a header value that is no slice of the input (nor a
    // prebuilt one, as `"Windows"` is) then needs a copy of its own.
    let plain = r#""host":"a","accept":"*/*","x-1":"1","x-2":"2","x-3":"3","x-4":"4""#;
    let base = cost(|| dispatch(&get_wire("/ping", plain)));
    for escaped in 1..=4 {
        let mut headers = plain.to_owned();
        for i in 1..=escaped {
            headers = headers.replace(&format!(r#""{i}""#), r#""\"Haiku\"""#);
        }
        let got = cost(|| dispatch(&get_wire("/ping", &headers)));
        assert_eq!(got.0, base.0 + escaped, "{escaped} escaped values");
    }

    // An error response is one allocation of its final size.
    let ops: [fn() -> Vec<u8>; 3] = [
        || error_wire(404, "no app registered"),
        || handler_ran_error_wire(507, "the response was dropped"),
        || panic_error_wire("the handler panicked"),
    ];
    for op in ops {
        let len = op().len();
        assert_eq!(op().capacity(), len);
        assert_eq!(cost(op), (1, 0, len));
    }
}
