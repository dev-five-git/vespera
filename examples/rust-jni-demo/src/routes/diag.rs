//! Diagnostic routes for the JNI E2E suite: a response of a chosen size (the
//! buffered-response cap), a deliberately slow handler (the Spring async
//! timeout / async cancellation) and a long trickling stream (streaming
//! client disconnect; bounded at [`MAX_DRIP_CHUNKS`] chunks). Each records
//! under a caller-chosen key how often it finished — and, when dropped before
//! finishing, `"<key>:dropped"` — so a test can prove the handler ran exactly
//! once, or was cancelled. Sizes and delays are clamped, and at most
//! [`MAX_TRACKED_KEYS`] distinct keys of at most [`MAX_KEY_BYTES`] bytes each
//! (suffix included) are recorded, so the map's memory stays bounded on the
//! standalone server.
//!
//! These routes are test helpers for the JNI E2E suite, not an API meant for
//! exposure. The standalone binary binds them to loopback only
//! (`127.0.0.1:3000`, see `main.rs`). The Spring demo app proxies `/**`
//! (including `/diag/**`) because its E2E suite calls these routes through
//! the proxy; that exposure exists for the demo's tests only. A real
//! deployment should exclude them (`vespera.bridge.exclude-patterns`).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use futures_util::StreamExt;
use vespera::axum::{
    body::{Body, Bytes},
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

/// Reads a request body to its end WITHOUT keeping it: the bytes are counted
/// and dropped, so a client cannot make the standalone server hold an upload
/// of any size in memory. Returns the number of bytes read.
async fn drain(body: Body) -> usize {
    let mut stream = body.into_data_stream();
    let mut total = 0usize;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => total = total.saturating_add(bytes.len()),
            Err(_) => break,
        }
    }
    total
}

/// Largest body `/diag/blob` produces (16 MiB).
pub const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;
/// Longest delay `/diag/sleep` waits (60 s).
pub const MAX_SLEEP_MILLIS: u64 = 60_000;
/// Most chunks `/diag/drip` emits before ending on its own.
pub const MAX_DRIP_CHUNKS: u64 = 10_000;

/// Most distinct keys `RUNS` holds. The routes are unauthenticated on the
/// standalone server, so a client choosing a new key per request must not
/// grow the map without bound; a key past the cap is simply not counted.
pub const MAX_TRACKED_KEYS: usize = 4096;

/// Longest recorded key, suffix (`:started` / `:dropped`) included. The
/// count cap alone would let a few hundred KiB keys fill the map with
/// gigabytes, so a longer key is not counted either.
pub const MAX_KEY_BYTES: usize = 128;

static RUNS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);

fn record(key: String) {
    let mut runs = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    record_capped(&mut runs, key, MAX_TRACKED_KEYS);
}

/// Counts a run of `key`, unless `key` is longer than [`MAX_KEY_BYTES`], or
/// it is new and `runs` already holds `cap` keys.
fn record_capped(runs: &mut HashMap<String, u64>, key: String, cap: usize) {
    if key.len() > MAX_KEY_BYTES || (!runs.contains_key(&key) && runs.len() >= cap) {
        return;
    }
    *runs.entry(key).or_default() += 1;
}

fn count(key: &str) -> u64 {
    RUNS.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .copied()
        .unwrap_or_default()
}

/// Records `"<key>:dropped"` when dropped while still armed — i.e. the
/// handler (or its body stream) was cancelled before it finished.
struct DropProbe(Option<String>);

impl DropProbe {
    const fn new(key: String) -> Self {
        Self(Some(key))
    }

    /// The work finished: dropping no longer counts as a cancellation.
    fn disarm(&mut self) -> Option<String> {
        self.0.take()
    }
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            record(format!("{key}:dropped"));
        }
    }
}

/// A `400` for a recording route whose caller key holds `:`. The markers
/// `"<key>:started"` / `"<key>:dropped"` share the key space, so a caller key
/// `k:dropped` would make `/diag/runs/k:dropped` report a cancellation that
/// never happened (R83-MR7-L1). The read route `/runs/{key}` takes any key:
/// it only reads, and it is how a test reads the markers.
fn reject_colon_key(key: &str) -> Option<Response> {
    key.contains(':')
        .then(|| (StatusCode::BAD_REQUEST, "the diag key must not contain ':'").into_response())
}

/// `bytes` bytes of `x` (at most [`MAX_BLOB_BYTES`]); counts a run of `key`.
#[allow(clippy::unused_async)]
#[vespera::route(get, path = "/blob/{key}/{bytes}", tags = ["diag"])]
pub async fn blob(Path((key, bytes)): Path<(String, usize)>) -> Response {
    if let Some(rejected) = reject_colon_key(&key) {
        return rejected;
    }
    record(key);
    vec![b'x'; bytes.min(MAX_BLOB_BYTES)].into_response()
}

/// POST counterpart of [`blob`] for the "unsafe methods run once" E2E tests:
/// reads the request body to its end, counts a run of `key`, and answers
/// `bytes` bytes (at most [`MAX_BLOB_BYTES`]) of the pattern `byte[i] = i % 251`
/// plus the request body length as `x-request-bytes` — as
/// `text/event-stream` when `kind` is `sse`, else
/// `application/octet-stream`.
#[vespera::route(post, path = "/count/{key}/{kind}/{bytes}", tags = ["diag"])]
pub async fn count_post(
    Path((key, kind, bytes)): Path<(String, String, usize)>,
    body: Body,
) -> Response {
    if let Some(rejected) = reject_colon_key(&key) {
        return rejected;
    }
    let received = drain(body).await;
    record(key);
    let content_type = if kind == "sse" {
        "text/event-stream"
    } else {
        "application/octet-stream"
    };
    let payload: Vec<u8> = (0..bytes.min(MAX_BLOB_BYTES))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (
                header::HeaderName::from_static("x-request-bytes"),
                received.to_string(),
            ),
        ],
        payload,
    )
        .into_response()
}

/// [`count_post`] for `PUT`.
#[vespera::route(put, path = "/count/{key}/{kind}/{bytes}", tags = ["diag"])]
pub async fn count_put(path: Path<(String, String, usize)>, body: Body) -> Response {
    count_post(path, body).await
}

/// [`count_post`] for `PATCH`.
#[vespera::route(patch, path = "/count/{key}/{kind}/{bytes}", tags = ["diag"])]
pub async fn count_patch(path: Path<(String, String, usize)>, body: Body) -> Response {
    count_post(path, body).await
}

/// [`count_post`] for `DELETE`.
#[vespera::route(delete, path = "/count/{key}/{kind}/{bytes}", tags = ["diag"])]
pub async fn count_delete(path: Path<(String, String, usize)>, body: Body) -> Response {
    count_post(path, body).await
}

/// Answers `slept` after `ms` milliseconds (at most [`MAX_SLEEP_MILLIS`]);
/// records `"<key>:started"` as soon as the handler body runs, then counts a
/// run of `key` once the delay is over, or `"<key>:dropped"` when the handler
/// is cancelled while sleeping.
///
/// The `:started` marker lets a test cancel only once the handler really
/// runs: a `dispatchAsync` holds its in-flight slot from admission, before a
/// Tokio worker first polls the task, and a cancel landing in that window
/// drops the request before the handler (and its drop probe) ever existed.
#[vespera::route(get, path = "/sleep/{key}/{ms}", tags = ["diag"])]
pub async fn sleep(Path((key, ms)): Path<(String, u64)>) -> Response {
    if let Some(rejected) = reject_colon_key(&key) {
        return rejected;
    }
    record(format!("{key}:started"));
    let mut probe = DropProbe::new(key);
    tokio::time::sleep(Duration::from_millis(ms.min(MAX_SLEEP_MILLIS))).await;
    if let Some(key) = probe.disarm() {
        record(key);
    }
    "slept".into_response()
}

/// A `text/plain; charset=utf-8` stream of `chunks` 1 KiB chunks (at most
/// [`MAX_DRIP_CHUNKS`]), one every `ms` milliseconds (at most 1 s).  Counts a
/// run of `key` when the last chunk was produced (an empty drip, `chunks = 0`,
/// is a finished run: it is counted when its stream ends, with no chunk), or
/// `"<key>:dropped"` when the body is dropped before — the client went away
/// and the proxy's write failed.
#[allow(clippy::unused_async)]
#[vespera::route(get, path = "/drip/{key}/{chunks}/{ms}", tags = ["diag"])]
pub async fn drip(Path((key, chunks, ms)): Path<(String, u64, u64)>) -> Response {
    if let Some(rejected) = reject_colon_key(&key) {
        return rejected;
    }
    let chunks = chunks.min(MAX_DRIP_CHUNKS);
    let every = Duration::from_millis(ms.min(1_000));
    let stream = futures_util::stream::unfold(
        (DropProbe::new(key), 0u64),
        move |(mut probe, n)| async move {
            if n >= chunks {
                if let Some(key) = probe.disarm() {
                    record(key);
                }
                return None;
            }
            if n > 0 {
                tokio::time::sleep(every).await;
            }
            // The run is finished with its last chunk: count it now. A
            // consumer that knows the length stops there and never polls
            // the stream again, so the end-of-stream poll is not a signal.
            if n + 1 == chunks
                && let Some(key) = probe.disarm()
            {
                record(key);
            }
            let chunk = Bytes::from(vec![b'd'; 1024]);
            Some((Ok::<_, std::convert::Infallible>(chunk), (probe, n + 1)))
        },
    );
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        Body::from_stream(stream),
    )
        .into_response()
}

/// How many runs of `key` finished (`"<key>:dropped"` counts cancellations).
#[allow(clippy::unused_async)]
#[vespera::route(get, path = "/runs/{key}", tags = ["diag"])]
pub async fn runs(Path(key): Path<String>) -> String {
    count(&key).to_string()
}

/// Async dispatches holding an in-flight slot: JNI `dispatchAsync` and the C
/// ABI `vespera_dispatch_async` share one counter (`0` in the standalone
/// server, which has neither).
#[allow(clippy::unused_async)]
#[vespera::route(get, path = "/async-in-flight", tags = ["diag"])]
pub async fn async_in_flight() -> String {
    vespera::jni::async_in_flight().to_string()
}

/// Whose thread runs the handler: `worker` for one of the shared Tokio
/// runtime, `host` for one of the JVM (Rust knows no name of those), as with
/// the proxies' synchronous modes and `vespera.bridge.reactive-poll-first`.
#[allow(clippy::unused_async)]
#[vespera::route(get, path = "/thread", tags = ["diag"])]
pub async fn thread() -> &'static str {
    std::thread::current().name().map_or("host", |_| "worker")
}

/// Reads the whole request body, then panics — BEFORE any response header
/// exists.  Paired with a large `POST` the Spring proxy's smart resolver
/// routes it through bidirectional streaming (`dispatchFullStreamingWithHeader`),
/// where the request producer has already been started: the proxy must
/// answer `500` (panicked), never a `200`.
#[allow(clippy::panic)]
#[vespera::route(post, path = "/panic-after-read", tags = ["diag"])]
pub async fn panic_after_read(body: Body) -> String {
    let read = drain(body).await;
    panic!("intentional panic after reading {read} request bytes");
}

/// A `200` `application/octet-stream` body of `chunks` 1 KiB chunks (at most
/// [`MAX_DRIP_CHUNKS`]) whose stream then panics — AFTER the response header
/// was produced.  The request body (if any) is drained first, so a large
/// `POST` exercises bidirectional streaming.  A client must never see this
/// as a complete `200`: the proxy answers `500` while the response is still
/// uncommitted, and aborts the connection once bytes reached the client.
#[allow(clippy::panic)]
#[vespera::route(post, path = "/panic-mid-body/{chunks}", tags = ["diag"])]
pub async fn panic_mid_body(Path(chunks): Path<u64>, body: Body) -> Response {
    let _ = drain(body).await;
    let chunks = chunks.min(MAX_DRIP_CHUNKS);
    let stream = futures_util::stream::unfold(0u64, move |n| async move {
        assert!(
            n < chunks,
            "intentional panic after {chunks} response chunks"
        );
        let chunk = Bytes::from(vec![b'p'; 1024]);
        Some((Ok::<_, std::convert::Infallible>(chunk), n + 1))
    });
    (
        [(header::CONTENT_TYPE, "application/octet-stream")],
        Body::from_stream(stream),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses a local map and a small cap: the global `RUNS` is shared by every
    /// test in this binary and must not be filled up here.
    #[test]
    fn keys_past_the_cap_are_not_tracked() {
        let mut runs = HashMap::new();
        for key in ["a", "b", "c", "a"] {
            record_capped(&mut runs, key.to_owned(), 2);
        }
        assert_eq!(runs.get("a"), Some(&2));
        assert_eq!(runs.get("b"), Some(&1));
        assert_eq!(runs.get("c"), None);
        assert_eq!(runs.len(), 2);
    }

    /// A key past [`MAX_KEY_BYTES`] is not counted, while one at the limit is.
    #[test]
    fn keys_past_the_length_limit_are_not_tracked() {
        let mut runs = HashMap::new();
        let longest = "k".repeat(MAX_KEY_BYTES);
        record_capped(&mut runs, longest.clone(), 8);
        record_capped(&mut runs, format!("{longest}x"), 8);
        assert_eq!(runs.get(&longest), Some(&1));
        assert_eq!(runs.len(), 1);
    }

    /// A consumer that takes every chunk of a known length and then drops
    /// the body (never polling the end) has completed the run: it counts as a
    /// finished run, not a cancellation.
    #[tokio::test]
    async fn drip_counts_a_run_once_its_last_chunk_is_read() {
        let key = "unit-drip-last-chunk".to_owned();
        let body = drip(Path((key.clone(), 2, 0))).await.into_body();
        let mut stream = body.into_data_stream();
        assert!(matches!(stream.next().await, Some(Ok(_))));
        assert!(matches!(stream.next().await, Some(Ok(_))));
        drop(stream);

        assert_eq!(count(&key), 1);
        assert_eq!(count(&format!("{key}:dropped")), 0);
    }

    /// Every thread that Rust starts for a runtime or a test has a name.
    #[tokio::test]
    async fn thread_tells_a_named_thread_from_one_of_a_host() {
        assert_eq!(thread().await, "worker");
        let unnamed = std::thread::spawn(|| futures_util::FutureExt::now_or_never(thread()));
        assert_eq!(unnamed.join().unwrap(), Some("host"));
    }

    /// The drip response is declared `text/plain`, as its doc says.
    #[tokio::test]
    async fn drip_declares_a_text_plain_body() {
        let response = drip(Path(("unit-drip-content-type".to_owned(), 1, 0))).await;
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
    }

    /// A drip the consumer abandons before its last chunk is a cancellation.
    #[tokio::test]
    async fn drip_abandoned_mid_stream_counts_as_dropped() {
        let key = "unit-drip-abandoned".to_owned();
        let body = drip(Path((key.clone(), 3, 0))).await.into_body();
        let mut stream = body.into_data_stream();
        assert!(matches!(stream.next().await, Some(Ok(_))));
        drop(stream);

        assert_eq!(count(&key), 0);
        assert_eq!(count(&format!("{key}:dropped")), 1);
    }

    /// A caller key holding `:` is refused by the recording routes (it could
    /// forge a `:dropped` / `:started` marker); a plain key passes.
    #[test]
    fn recording_routes_refuse_a_colon_in_the_caller_key() {
        let refused = reject_colon_key("k:dropped").expect("a colon key is refused");
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(reject_colon_key("plain-key").is_none());
    }

    /// The forged-marker route is refused before anything is counted.
    #[tokio::test]
    async fn blob_with_a_colon_key_is_refused_and_not_counted() {
        let response = blob(Path(("unit-colon:dropped".to_owned(), 4))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(count("unit-colon:dropped"), 0);
    }

    /// The sleep route refuses a colon key before it records its `:started`
    /// marker, so no run, start or cancellation is counted for it.
    #[tokio::test]
    async fn sleep_with_a_colon_key_is_refused_and_not_counted() {
        let key = "unit-sleep-colon:dropped";
        let response = sleep(Path((key.to_owned(), 0))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(count(key), 0);
        assert_eq!(count(&format!("{key}:started")), 0);
        assert_eq!(count(&format!("{key}:dropped")), 0);
    }

    /// The drip route refuses a colon key before it builds its stream, so no
    /// run, start or cancellation is counted for it.
    #[tokio::test]
    async fn drip_with_a_colon_key_is_refused_and_not_counted() {
        let key = "unit-drip-colon:dropped";
        let response = drip(Path((key.to_owned(), 1, 0))).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(count(key), 0);
        assert_eq!(count(&format!("{key}:dropped")), 0);
    }

    #[tokio::test]
    async fn drain_reads_the_whole_body_and_reports_its_length() {
        assert_eq!(drain(Body::from("abcdef")).await, 6);
        assert_eq!(drain(Body::empty()).await, 0);
    }
}
