//! C ABI shutdown: `vespera_shutdown` drains, drops a still-running async
//! dispatch with a `503` callback, ends a synchronous one that waits for a
//! timer with a `500`, and every later call answers `503` /
//! `VESPERA_ERR_RUNTIME`.  Own process: shutdown is irreversible.
#![cfg(feature = "ffi")]
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use vespera_inprocess::ffi::{
    ASYNC_DROPPED_MSG, VESPERA_ERR_RUNTIME, VESPERA_OK, vespera_dispatch, vespera_dispatch_async,
    vespera_dispatch_into, vespera_free, vespera_shutdown,
};
use vespera_inprocess::runtime::RUNTIME_SHUT_DOWN_MSG;

/// How many `slow` handlers have started.
static STARTED: AtomicUsize = AtomicUsize::new(0);

async fn slow() -> &'static str {
    STARTED.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(30)).await;
    "late"
}

/// Waits (bounded) until so many handlers are running, so the dispatches are
/// really in flight when shutdown gives up on them.
fn wait_started(handlers: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while STARTED.load(Ordering::SeqCst) < handlers {
        assert!(Instant::now() < deadline, "a handler never started");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn app() -> Router {
    Router::new().route("/slow", get(slow))
}

vespera_inprocess::ffi_app!(app);

fn request(path: &str) -> Vec<u8> {
    let header =
        serde_json::to_vec(&serde_json::json!({"v": 1, "method": "GET", "path": path})).unwrap();
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(&header);
    wire
}

fn parse(wire: &[u8]) -> (u64, Vec<u8>) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    (header["status"].as_u64().unwrap(), wire[4 + len..].to_vec())
}

unsafe extern "C" fn on_response(user_data: *mut c_void, response: *mut u8, len: usize) {
    // SAFETY: boxed sender leaked by `start_async`; the response is freed once.
    unsafe {
        let sender = Box::from_raw(user_data.cast::<mpsc::Sender<Vec<u8>>>());
        let _ = sender.send(std::slice::from_raw_parts(response, len).to_vec());
        vespera_free(response, len);
    }
}

fn start_async(req: &[u8]) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let user_data = Box::into_raw(Box::new(tx)).cast::<c_void>();
    // SAFETY: live request; the boxed sender is reclaimed by the callback.
    let code =
        unsafe { vespera_dispatch_async(req.as_ptr(), req.len(), Some(on_response), user_data) };
    assert_eq!(code, VESPERA_OK);
    rx
}

fn dispatch(req: &[u8]) -> Vec<u8> {
    let (mut out, mut out_len) = (std::ptr::null_mut(), 0);
    // SAFETY: a live request; the response is copied and freed once.
    unsafe {
        let code = vespera_dispatch(req.as_ptr(), req.len(), &raw mut out, &raw mut out_len);
        assert_eq!(code, VESPERA_OK);
        let wire = std::slice::from_raw_parts(out, out_len).to_vec();
        vespera_free(out, out_len);
        wire
    }
}

#[test]
fn shutdown_drops_pending_work_and_refuses_new_dispatches() {
    assert_eq!(vespera_init(), VESPERA_OK);
    let slow = request("/slow");
    let pending = start_async(&slow);
    let driven = std::thread::spawn(|| dispatch(&request("/slow")));
    wait_started(2);

    assert_eq!(vespera_shutdown(50), VESPERA_OK);
    let (status, body) = parse(&pending.recv_timeout(Duration::from_secs(10)).unwrap());
    assert_eq!(
        (status, body.as_slice()),
        (503, ASYNC_DROPPED_MSG.as_bytes())
    );
    // Its host thread drives this one: it ends with its handler's timer.
    assert_eq!(parse(&driven.join().unwrap()).0, 500);

    assert_eq!(vespera_shutdown(0), VESPERA_ERR_RUNTIME);
    assert_eq!(vespera_init(), VESPERA_ERR_RUNTIME);

    assert_eq!(
        parse(&dispatch(&slow)),
        (503, RUNTIME_SHUT_DOWN_MSG.as_bytes().to_vec())
    );
    let mut buf = vec![0u8; 4096];
    let mut written = 0usize;
    // SAFETY: live, disjoint buffers.
    unsafe {
        assert_eq!(
            vespera_dispatch_into(
                slow.as_ptr(),
                slow.len(),
                buf.as_mut_ptr(),
                buf.len(),
                &raw mut written
            ),
            VESPERA_OK
        );
    }
    assert_eq!(parse(&buf[..written]).0, 503);
    let refused = start_async(&slow)
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    assert_eq!(parse(&refused).0, 503);
}
