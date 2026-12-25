//! A bidirectional dispatch must not hang after its response completed just
//! because the request producer is parked in a blocking source read that the
//! close hook cannot interrupt (e.g. a Java `InputStream.close()` issued from
//! another thread that does not unblock a pending `read`).  The producer join
//! is bounded by `REQUEST_PRODUCER_JOIN_GRACE`, after which the producer is
//! detached and the completed response is returned.

use std::ops::ControlFlow;
use std::sync::mpsc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use http_body_util::BodyExt;
use serde_json::json;
use vespera_inprocess::{
    RequestChunk, StreamOutcome, dispatch_bidirectional_streaming_with_header_closing,
    register_app_named,
};

const APP: &str = "producer_join_bounded";

/// Reads exactly one request chunk, then answers without draining the rest.
async fn first_chunk_only(body: Body) -> String {
    let mut body = body;
    let first = body.frame().await;
    format!("got-first={}", first.is_some())
}

fn encode() -> Vec<u8> {
    let header = json!({ "v": 1, "method": "POST", "path": "/first", "app": APP });
    let header_bytes = serde_json::to_vec(&header).unwrap();
    let mut wire = u32::try_from(header_bytes.len())
        .unwrap()
        .to_be_bytes()
        .to_vec();
    wire.extend_from_slice(&header_bytes);
    wire
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_response_is_not_held_hostage_by_a_stuck_producer() {
    register_app_named(APP, || {
        Router::new().route("/first", post(first_chunk_only))
    });

    // The producer hands out one chunk, then parks in a "read" that the close
    // hook below cannot interrupt: it ends when the test drops `release`, by
    // a panic too, so no thread is left behind.
    let (release, parked) = mpsc::channel::<()>();
    let mut calls = 0u32;
    let pull = move || {
        calls += 1;
        if calls == 1 {
            return RequestChunk::Data(b"chunk".to_vec());
        }
        let _ = parked.recv();
        RequestChunk::End
    };

    // Inside a spawned task every pull runs on the `spawn_blocking` producer,
    // which reads ahead and parks in the second pull (a `block_on` caller
    // would pull the first chunk inline and never start the producer).
    let dispatch = tokio::spawn(async move {
        let mut header = Vec::new();
        let mut body = Vec::new();
        let outcome = dispatch_bidirectional_streaming_with_header_closing(
            encode(),
            pull,
            |c: &[u8]| {
                body.extend_from_slice(c);
                ControlFlow::Continue(())
            },
            |h: &[u8]| header.extend_from_slice(h),
            // A close that does NOT unblock the parked read.
            || {},
        )
        .await;
        (outcome, header, body)
    });
    // The producer is still parked: a dispatch that waited for it would never end.
    let (outcome, header, body) = tokio::time::timeout(Duration::from_secs(60), dispatch)
        .await
        .expect("the stuck producer is detached, not awaited")
        .unwrap();
    drop(release);

    assert_eq!(outcome, StreamOutcome::Complete);
    assert!(
        String::from_utf8_lossy(&header).contains(r#""status":200"#),
        "header delivered"
    );
    assert_eq!(body, b"got-first=true");
}
