//! A host thread that stays entered in the shared runtime's context
//! (`RuntimeLease::block_on`), through the C ABI: what a dispatch it makes
//! from inside ANOTHER runtime's `block_on` does, and what every entry point
//! and plain Tokio code on that thread answer once the runtime was shut down
//! by another thread.  Own process: shutdown is irreversible.
#![cfg(feature = "ffi")]
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use tokio::runtime::Handle;
use vespera_inprocess::ffi::{
    VESPERA_ERR_RUNTIME, VESPERA_OK, vespera_dispatch, vespera_dispatch_async,
    vespera_dispatch_into, vespera_free, vespera_shutdown,
};
use vespera_inprocess::runtime::{
    FOREIGN_CONTEXT_PATIENCE, RUNTIME_SHUT_DOWN_MSG, block_on_shared_runtime, is_shared_runtime,
    runtime, runtime_shut_down,
};

fn app() -> Router {
    Router::new()
        .route("/ok", get(|| async { "ok" }))
        .route("/ctx", get(|| async { Handle::current().id().to_string() }))
        .route(
            "/spawn",
            get(|| async { tokio::spawn(async { "spawned" }).await.unwrap() }),
        )
        .route(
            "/sleep",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                "slept"
            }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(FOREIGN_CONTEXT_PATIENCE * 2).await;
                "slow"
            }),
        )
}

vespera_inprocess::ffi_app!(app);

fn request(path: &str) -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"GET","path":"{path}"}}"#);
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

struct Response {
    status: u64,
    panicked: bool,
    body: String,
}

fn parse(wire: &[u8]) -> Response {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    Response {
        status: header["status"].as_u64().unwrap(),
        panicked: header["metadata"]["panicked"] == "true",
        body: String::from_utf8(wire[4 + len..].to_vec()).unwrap(),
    }
}

/// `vespera_dispatch` (buffered).
fn call(path: &str) -> Response {
    let req = request(path);
    let mut out = std::ptr::null_mut();
    let mut out_len = 0usize;
    // SAFETY: live request and out-pointers; the response is freed once.
    let wire = unsafe {
        assert_eq!(
            vespera_dispatch(req.as_ptr(), req.len(), &raw mut out, &raw mut out_len),
            VESPERA_OK
        );
        let wire = std::slice::from_raw_parts(out, out_len).to_vec();
        vespera_free(out, out_len);
        wire
    };
    parse(&wire)
}

/// `vespera_dispatch_into` (direct write).
fn call_into(path: &str) -> Response {
    let req = request(path);
    let mut buf = vec![0u8; 4096];
    let mut written = 0usize;
    // SAFETY: live, disjoint buffers.
    let code = unsafe {
        vespera_dispatch_into(
            req.as_ptr(),
            req.len(),
            buf.as_mut_ptr(),
            buf.len(),
            &raw mut written,
        )
    };
    assert_eq!(code, VESPERA_OK);
    parse(&buf[..written])
}

unsafe extern "C" fn on_response(user_data: *mut c_void, response: *mut u8, len: usize) {
    // SAFETY: boxed sender leaked by `call_async`; the response is freed once.
    unsafe {
        let sender = Box::from_raw(user_data.cast::<mpsc::Sender<Vec<u8>>>());
        sender
            .send(std::slice::from_raw_parts(response, len).to_vec())
            .unwrap();
        vespera_free(response, len);
    }
}

/// `vespera_dispatch_async`.
fn call_async(path: &str) -> Response {
    let req = request(path);
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let user_data = Box::into_raw(Box::new(tx)).cast::<c_void>();
    // SAFETY: live request; the boxed sender is reclaimed by the callback.
    let code =
        unsafe { vespera_dispatch_async(req.as_ptr(), req.len(), Some(on_response), user_data) };
    assert_eq!(code, VESPERA_OK);
    parse(&rx.recv_timeout(Duration::from_secs(30)).unwrap())
}

#[test]
fn an_entered_host_thread_under_foreign_runtimes_and_after_shutdown() {
    assert_eq!(vespera_init(), VESPERA_OK);
    let shared = runtime().expect("runtime").handle().id();

    // Everything below runs on ONE host thread: the state under test is its.
    assert_eq!(call("/ok").status, 200);
    let entered = Handle::try_current().expect("the thread stays entered");
    assert_eq!(entered.id(), shared);
    assert!(is_shared_runtime(&entered));
    assert!(!runtime_shut_down());

    // A dispatch from inside another MULTI-THREAD runtime's `block_on` is
    // polled under that runtime (the documented limitation) and completes:
    // its workers run what the handler spawns and fire its timers.
    let multi = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    assert!(!is_shared_runtime(multi.handle()));
    let foreign_id = multi.handle().id().to_string();
    multi.block_on(async {
        assert_eq!(call("/ctx").body, foreign_id);
        assert_eq!(call("/spawn").body, "spawned");
        assert_eq!(call_into("/sleep").body, "slept");
        // The async entry spawns on the shared runtime whatever the context.
        assert_eq!(call_async("/ctx").body, shared.to_string());
    });
    assert_eq!(Handle::current().id(), shared, "the shared context is back");

    // Inside another CURRENT-THREAD runtime's `block_on` a dispatch that
    // never waits still completes…
    let single = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    single.block_on(async {
        assert_eq!(call("/ctx").body, single.handle().id().to_string());
    });
    // …and one that waits on that runtime (a task spawned on it can only run
    // inside the `block_on` the dispatch is blocking) is refused with the
    // panic wire once it has waited the patience, instead of hanging.
    let started = Instant::now();
    let refused = single.block_on(async { call("/spawn") });
    assert!(started.elapsed() >= FOREIGN_CONTEXT_PATIENCE);
    assert_eq!((refused.status, refused.panicked), (500, true));
    // The refused drive left the thread as a plain entered host thread.
    assert_eq!(call("/spawn").body, "spawned");
    assert_eq!(Handle::current().id(), shared);

    // A current-thread runtime this thread merely ENTERED (a guard, no
    // `block_on`) is not blocked by the dispatch: another thread drives it,
    // so a handler slower than the patience completes — its timer fires on
    // that runtime — instead of being refused.
    let driven = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(|| driven.block_on(stop_rx).unwrap());
        {
            let _guard = driven.enter();
            let slow = call("/slow");
            assert_eq!(
                (slow.status, slow.panicked, slow.body.as_str()),
                (200, false, "slow")
            );
        }
        stop_tx.send(()).unwrap();
    });
    assert_eq!(Handle::current().id(), shared);

    // Another thread shuts the runtime down while this one sits entered.
    let stopper = std::thread::spawn(|| vespera_shutdown(5_000));
    assert_eq!(stopper.join().unwrap(), VESPERA_OK);
    assert!(runtime_shut_down());

    // Every entry point answers the `503` wire from the entered thread: none
    // of them reaches the stopped runtime through the thread's context.
    for response in [call("/ok"), call_into("/ok"), call_async("/ok")] {
        assert_eq!(
            (response.status, response.body.as_str(), response.panicked),
            (503, RUNTIME_SHUT_DOWN_MSG, false)
        );
    }
    assert!(runtime().is_none());
    assert!(block_on_shared_runtime(async {}).is_none());
    assert_eq!(vespera_init(), VESPERA_ERR_RUNTIME);

    // The thread's context still names the stopped runtime.  Plain Tokio
    // code on the thread does not panic: what it spawns is cancelled.
    let stale = Handle::try_current().expect("still entered");
    assert!(is_shared_runtime(&stale));
    let task = tokio::spawn(async { 1 });
    let blocking = tokio::task::spawn_blocking(|| 1);
    // Another runtime still stacks on top of the stale context.
    let (task, blocking) = single.block_on(async { (task.await, blocking.await) });
    assert!(task.unwrap_err().is_cancelled());
    assert!(blocking.unwrap_err().is_cancelled());
    assert!(is_shared_runtime(&Handle::current()));
}
