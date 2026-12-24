//! A copy that finds no memory answers the request; it does not abort the host
//! process. Two copies of a dispatch are as large as the caller makes them:
//!
//! - the request body, by the entry points that only borrow the request: `413`,
//!   like the copies of the JNI and C ABI layers;
//! - what a resumable direct write has put into `out` when the body turns out
//!   not to fit: `500`, like the buffered response.
//!
//! Own test binary, with one test: its global allocator refuses one size.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::routing::{get, post};
use bytes::Bytes;
use vespera_inprocess::{
    DirectWriteResult, PendingDirectResponse, RequestEnvelope, ResumableDirectWrite,
    dispatch_into_async_borrowed, dispatch_into_async_borrowed_resumable, dispatch_typed,
    register_app,
};

/// A size nothing else asks for.
const LARGE: usize = 1_234_567;

/// The size that is refused.
static REFUSED: AtomicUsize = AtomicUsize::new(usize::MAX);

struct RefusesOneSize;

// SAFETY: hands every other request to `System`; NULL is how `alloc` reports
// a failure.
unsafe impl GlobalAlloc for RefusesOneSize {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == REFUSED.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract; `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: RefusesOneSize = RefusesOneSize;

/// A body of unknown length: `LARGE` bytes, then one, then `LARGE` more.
async fn growing() -> Body {
    let frames = [LARGE, 1, LARGE].map(|len| Ok::<_, Infallible>(Bytes::from(vec![b'r'; len])));
    Body::from_stream(futures_util::stream::iter(frames))
}

fn router() -> Router {
    Router::new()
        .route(
            "/",
            post(|body: Bytes| async move { body.len().to_string() }),
        )
        .route("/growing", get(growing))
}

/// A wire request with a body of `body_len` bytes.
fn wire(method: &str, path: &str, body_len: usize) -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"{method}","path":"{path}"}}"#);
    // Two bytes to spare: this allocation is not the refused one.
    let mut wire = Vec::with_capacity(4 + header.len() + body_len + 2);
    wire.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
    wire.extend_from_slice(header.as_bytes());
    wire.resize(wire.len() + body_len, b'q');
    wire
}

/// Status and body of a complete wire response.
fn parse(wire: &[u8]) -> (u64, String) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    let body = String::from_utf8(wire[4 + len..].to_vec()).unwrap();
    (header["status"].as_u64().unwrap(), body)
}

fn complete(result: ResumableDirectWrite, out: &[u8]) -> (u64, String) {
    match result {
        ResumableDirectWrite::Complete(n) => parse(&out[..n]),
        ResumableDirectWrite::Overflow(pending) => panic!("{pending:?}"),
    }
}

fn overflow(result: ResumableDirectWrite) -> PendingDirectResponse {
    match result {
        ResumableDirectWrite::Overflow(pending) => pending,
        ResumableDirectWrite::Complete(n) => panic!("{n} bytes are complete"),
    }
}

async fn a_request_body_that_cannot_be_copied_is_a_413() {
    let mut out = vec![0; 4096];
    let request = wire("POST", "/", LARGE);
    let expected = (
        413,
        format!("request body of {LARGE} bytes could not be allocated"),
    );
    REFUSED.store(LARGE, Ordering::Relaxed);

    let written = dispatch_into_async_borrowed(&request, &mut out).await;
    let DirectWriteResult::Complete(n) = written else {
        panic!("{written:?}");
    };
    assert_eq!(parse(&out[..n]), expected);
    let written = dispatch_into_async_borrowed_resumable(&request, &mut out).await;
    assert_eq!(complete(written, &out), expected);

    let mut body = String::with_capacity(LARGE + 1);
    body.extend(std::iter::repeat_n('q', LARGE));
    let mut envelope = RequestEnvelope {
        method: "POST".to_owned(),
        path: "/".to_owned(),
        body,
        ..RequestEnvelope::default()
    };
    let response = dispatch_typed(router(), &envelope).await;
    assert_eq!((u64::from(response.status), response.body), expected);

    // The next request finds its memory.
    let request = wire("POST", "/", LARGE - 1);
    let written = dispatch_into_async_borrowed_resumable(&request, &mut out).await;
    assert_eq!(complete(written, &out), (200, (LARGE - 1).to_string()));
    envelope.body.pop();
    let response = dispatch_typed(router(), &envelope).await;
    assert_eq!(response.body, (LARGE - 1).to_string());
}

async fn a_written_prefix_that_cannot_be_kept_is_a_500() {
    let request = wire("GET", "/growing", 0);
    let mut small = vec![0; 1024];
    REFUSED.store(usize::MAX, Ordering::Relaxed);
    let pending = overflow(dispatch_into_async_borrowed_resumable(&request, &mut small).await);
    let header_len = pending.held_bytes() - LARGE;

    // The first write: the first frame fits, the second does not.
    let written = header_len + LARGE;
    let refused = |len| {
        (
            500,
            format!("response buffer of {len} bytes could not be allocated"),
        )
    };
    REFUSED.store(written, Ordering::Relaxed);
    let mut out = Vec::with_capacity(written + 2);
    out.resize(written, 0);
    let result = dispatch_into_async_borrowed_resumable(&request, &mut out).await;
    assert_eq!(complete(result, &out), refused(written));
    // The legacy write keeps nothing, so it needs no memory to name the size.
    let result = dispatch_into_async_borrowed(&request, &mut out).await;
    let needed = header_len + 2 * LARGE + 1;
    assert_eq!(result, DirectWriteResult::Overflow(needed));

    // The resumed write: the second frame fits as well, the third does not.
    let written = written + 1;
    REFUSED.store(written, Ordering::Relaxed);
    out.push(0);
    let result = pending.write_into(&mut out).await;
    assert_eq!(complete(result, &out), refused(written));

    // With memory it is kept, and all of it arrives.
    REFUSED.store(usize::MAX, Ordering::Relaxed);
    let pending = overflow(dispatch_into_async_borrowed_resumable(&request, &mut out).await);
    let mut out = vec![0; pending.required_bytes()];
    let (status, body) = complete(pending.write_into(&mut out).await, &out);
    assert_eq!((status, body.len()), (200, 2 * LARGE + 1));
}

#[test]
fn a_copy_without_memory_is_an_answer() {
    register_app(router);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(a_request_body_that_cannot_be_copied_is_a_413());
    runtime.block_on(a_written_prefix_that_cannot_be_kept_is_a_500());
}
