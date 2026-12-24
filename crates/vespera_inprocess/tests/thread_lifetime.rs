//! What the dispatch core keeps per thread (the buffer escaped request headers
//! are decoded into, the one response headers are written in, a clone of every
//! app's router) at both ends of its life: a dispatch is answered without it
//! too, from a destructor that runs once it is gone, and it stays small,
//! whatever went through the thread.
//!
//! One test in this binary, as it counts bytes: `arc-swap` has one list of
//! nodes for all threads, so a thread that dispatches at the same time may take
//! the free one, and another is allocated here.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::ops::ControlFlow;
use std::pin::pin;
use std::sync::mpsc::{Sender, channel};
use std::task::{Context, Poll, Waker};

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use vespera_inprocess::{
    DirectWriteResult, StreamOutcome, dispatch_from_bytes_async, dispatch_into_async_borrowed,
    dispatch_streaming_with_header_async, register_app, register_app_named,
};

thread_local! {
    /// Bytes this thread allocated and did not free. Without a destructor, so
    /// it counts to the very end of the thread.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every method hands its arguments to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.set(LIVE.get() + layout.size().cast_signed());
        // SAFETY: the caller's contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size().cast_signed());
        // SAFETY: the caller's contract; `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const APPS: [&str; 3] = ["_default", "admin", "public"];

/// Answers with the headers of the request.
async fn mirror(request: Request) -> Response {
    let mut response = Response::new(Body::from("mirrored"));
    response.headers_mut().clone_from(request.headers());
    response
}

fn register() {
    let app = || Router::new().fallback(mirror);
    register_app(app);
    for name in &APPS[1..] {
        register_app_named(name, app);
    }
}

fn framed(header: &str, body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(header.len()).unwrap().to_be_bytes();
    [&len, header.as_bytes(), body].concat()
}

/// A request with `count` headers of this `value`, and its answer.
fn exchange(app: &str, value: &str, count: usize) -> (Vec<u8>, Vec<u8>) {
    let names = (0..count).map(|i| format!("x-{i:04}"));
    let mut headers: BTreeMap<_, _> = names.map(|name| (name, value)).collect();
    let sent = serde_json::to_string(&headers).unwrap();
    headers.insert("content-length".to_owned(), "8");
    let mirrored = serde_json::to_string(&headers).unwrap();
    let request = format!(r#"{{"v":1,"method":"GET","path":"/","headers":{sent},"app":"{app}"}}"#);
    let answer = format!(
        r#"{{"v":1,"status":200,"headers":{mirrored},"metadata":{{"version":"{}"}}}}"#,
        env!("CARGO_PKG_VERSION")
    );
    (framed(&request, b""), framed(&answer, b"mirrored"))
}

/// The handler never waits.
fn now<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("nothing to wait for"),
    }
}

/// One exchange in each of the ways a response header is taken over: copied
/// into a response, written into the caller's memory, lent to a callback.
fn dispatch(app: &str, value: &str, count: usize) {
    let (request, answer) = exchange(app, value, count);
    assert!(now(dispatch_from_bytes_async(request.clone())) == answer);

    let mut out = vec![0; answer.len()];
    let written = now(dispatch_into_async_borrowed(&request, &mut out));
    assert_eq!(written, DirectWriteResult::Complete(answer.len()));
    assert!(out == answer);

    let got = RefCell::new(Vec::new());
    let outcome = now(dispatch_streaming_with_header_async(
        request,
        |header: &[u8]| got.borrow_mut().extend_from_slice(header),
        |chunk: &[u8]| {
            got.borrow_mut().extend_from_slice(chunk);
            ControlFlow::Continue(())
        },
    ));
    assert_eq!(outcome, StreamOutcome::Complete);
    assert!(got.into_inner() == answer);
}

/// Dispatches when the thread that holds it exits, and reports the bytes that
/// are kept from it.
struct AtExit(Sender<isize>);

impl Drop for AtExit {
    fn drop(&mut self) {
        let before = LIVE.get();
        for app in APPS {
            dispatch(app, &"\"at exit\"".repeat(50), 3);
        }
        self.0.send(LIVE.get() - before).unwrap();
    }
}

/// Thread-locals are destroyed in the reverse order of their first use. One of
/// these two is used before everything the crate keeps, so it is destroyed when
/// all of that is gone, the other one while it is there (or makes it anew).
fn dispatch_while_the_thread_exits() {
    thread_local! {
        static FIRST: Cell<Option<AtExit>> = const { Cell::new(None) };
        static LAST: Cell<Option<AtExit>> = const { Cell::new(None) };
    }

    for dispatched_before in [false, true] {
        let (at_exit, kept) = channel();
        let thread = std::thread::spawn(move || {
            FIRST.set(Some(AtExit(at_exit.clone())));
            if dispatched_before {
                dispatch("admin", "\"\"", 1);
            }
            LAST.set(Some(AtExit(at_exit)));
        });
        thread.join().unwrap();
        let kept: Vec<_> = kept.iter().collect();
        assert!(kept.len() == 2 && kept[0] > 0, "{kept:?}");
        assert_eq!(kept[1], 0, "there was nothing left to keep it in");
    }
}

/// At most 8 KiB for each of the buffers, a pointer or two per app, and little
/// that the libraries below keep.
fn dispatch_much_and_keep_little() {
    const MOST: isize = 2 * 8 * 1024 + 1024;

    let shapes = [
        ("_default", "\"q\"".to_owned(), 3),
        ("admin", "\"q\"".repeat(2000), 4),
        ("public", "\"q\"".repeat(700), 3),
        ("_default", "\"q\"".to_owned(), 900),
        ("admin", "\"q\"".repeat(300), 3),
    ];
    // Whichever is the last one.
    for first in 0..shapes.len() {
        let shapes = shapes.clone();
        let thread = std::thread::spawn(move || {
            let before = LIVE.get();
            for (app, value, count) in shapes.iter().cycle().skip(first).take(10) {
                dispatch(app, value, *count);
            }
            LIVE.get() - before
        });
        let kept = thread.join().unwrap();
        assert!((1..=MOST).contains(&kept), "{kept} bytes, from {first} on");
    }
}

#[test]
fn a_thread_does_without_what_it_keeps_and_keeps_little() {
    register();
    dispatch_while_the_thread_exits();
    dispatch_much_and_keep_little();
}
