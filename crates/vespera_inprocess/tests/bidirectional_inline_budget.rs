//! The Content-Length-bounded inline budget of bidirectional streaming
//! (`set_streaming_inline_pulls`, see `streaming/inline_pull.rs`): with a
//! raised cap a request body that declares its length is pulled on the
//! calling thread whole — one pull per chunk plus the end probe — and never
//! starts the request producer; a body that declares none keeps the default
//! three inline pulls.
//!
//! Its own binary: the cap is process-global and fixed by the first
//! bidirectional dispatch.  Every case records which thread each pull ran on.

use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use axum::Router;
use axum::routing::post;
use bytes::Bytes;
use rstest::rstest;
use vespera_inprocess::{
    RequestChunk, dispatch_bidirectional_streaming, register_app_named, set_streaming_chunk_bytes,
    set_streaming_inline_pulls, streaming_inline_pulls,
};

const APP: &str = "bidirectional_inline_budget";
const CHUNK: usize = 4096;
/// The raised cap: bodies of up to 5 chunks (+ the end probe) stay inline.
const CAP: usize = 6;

fn ensure() {
    let _ = set_streaming_chunk_bytes(CHUNK);
    let _ = set_streaming_inline_pulls(CAP);
    register_app_named(APP, || {
        Router::new().route(
            "/len",
            post(|body: Bytes| async move { body.len().to_string() }),
        )
    });
}

fn wire(content_length: Option<usize>) -> Vec<u8> {
    let headers = content_length.map_or_else(String::new, |len| {
        format!(r#","headers":{{"content-length":"{len}"}}"#)
    });
    let header = format!(r#"{{"v":1,"method":"POST","path":"/len","app":"{APP}"{headers}}}"#);
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// Uploads `chunks` full chunks; returns (response body, pulls on the caller
/// thread, pulls in total).
fn upload(content_length: Option<usize>, chunks: usize) -> (String, usize, usize) {
    ensure();
    let threads: Arc<Mutex<Vec<ThreadId>>> = Arc::default();
    let pull = {
        let threads = Arc::clone(&threads);
        let mut left = chunks;
        move || {
            threads.lock().unwrap().push(std::thread::current().id());
            if left == 0 {
                return RequestChunk::End;
            }
            left -= 1;
            RequestChunk::Data(vec![b'x'; CHUNK])
        }
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let mut body = Vec::new();
    let header = runtime.block_on(dispatch_bidirectional_streaming(
        wire(content_length),
        pull,
        |chunk: &[u8]| {
            body.extend_from_slice(chunk);
            ControlFlow::Continue(())
        },
    ));
    assert!(header.len() > 4);
    let caller = std::thread::current().id();
    let threads = threads.lock().unwrap();
    let inline = threads.iter().filter(|t| **t == caller).count();
    (String::from_utf8(body).unwrap(), inline, threads.len())
}

#[test]
fn the_configured_cap_is_the_one_this_binary_set() {
    ensure();
    assert_eq!(streaming_inline_pulls(), CAP);
}

#[rstest]
// A declared length gets one pull per chunk plus the end probe, all inline:
// the producer never starts.
#[case::one_chunk(Some(CHUNK), 1, 2)]
#[case::four_chunks(Some(4 * CHUNK), 4, 5)]
#[case::five_chunks_fill_the_cap(Some(5 * CHUNK), 5, 6)]
// One chunk past the cap: the cap's six pulls inline, the end probe through
// the producer.
#[case::six_chunks_exceed_the_cap(Some(6 * CHUNK), 6, 6)]
// No declared length: the default three, whatever the cap.
#[case::undeclared(None, 5, 3)]
// A body longer than it declared: the declared budget (three at least), then
// the producer — the length sizes the budget, never the body.
#[case::understated(Some(1), 5, 3)]
// An empty declared body: its single end probe runs inline.
#[case::declared_empty(Some(0), 0, 1)]
fn pulls_follow_the_declared_length(
    #[case] content_length: Option<usize>,
    #[case] chunks: usize,
    #[case] inline: usize,
) {
    let (body, on_caller, total) = upload(content_length, chunks);
    assert_eq!(
        body,
        (chunks * CHUNK).to_string(),
        "the whole upload arrived"
    );
    assert_eq!(
        total,
        chunks + 1,
        "every chunk and the end were pulled once"
    );
    assert_eq!(on_caller, inline, "pulls on the calling thread");
}
