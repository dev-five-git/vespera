//! A `NamedTempFile` upload that arrives in one-byte frames stays small in
//! memory and lands byte-exact in the temp file.
//!
//! The temp-file writer batches chunks by reference before each blocking-pool
//! write. Bounded by bytes alone (256 KiB), a client dribbling one-byte frames
//! grew every batch to 262,144 `Bytes` handles: an 8 MiB vector, with a second
//! one alive while the first was being written, for 512 KiB of data. The batch
//! is now also bounded by its chunk count.
//!
//! This file holds ONE test on purpose: the allocator counters are
//! process-wide (a batch is allocated on the request task's thread and freed
//! on a blocking-pool thread, so a per-thread counter cannot follow it), and
//! with a single test no other test's allocations are counted.

#![cfg(feature = "multipart")]

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
use std::alloc::{GlobalAlloc, Layout, System};
use std::convert::Infallible;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::StreamExt;
use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::DefaultBodyLimit,
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::tempfile::NamedTempFile;

/// Live heap bytes and their high-water mark.
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
// global allocator; the counters then stay at zero and only the byte-exact
// half of the test runs.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
struct Tracking;

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
fn grow(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every method delegates to `System` with the same arguments; the
// counters only observe sizes.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Counted as the new block appearing before the old one goes, which
        // is what a moving `realloc` holds at its peak.
        grow(new_size);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
#[global_allocator]
static GLOBAL: Tracking = Tracking;

#[derive(Multipart)]
struct Upload {
    #[form_data(limit = "unlimited")]
    file: FieldData<NamedTempFile>,
}

/// Answers whether the temp file holds exactly [`payload`], compared in
/// fixed slices so the check itself adds nothing to the measured heap.
async fn upload(TypedMultipart(upload): TypedMultipart<Upload>) -> String {
    let mut file = upload.file.contents.reopen().expect("reopen");
    file.seek(SeekFrom::Start(0)).expect("rewind");
    let mut expected = payload();
    let (mut len, mut same) = (0, true);
    let mut buf = [0u8; 4096];
    loop {
        let n = file.read(&mut buf).expect("read back");
        if n == 0 {
            break;
        }
        len += n;
        same &= buf[..n].iter().all(|&byte| Some(byte) == expected.next());
    }
    (same && len == PAYLOAD_BYTES).to_string()
}

const BOUNDARY: &str = "----VesperaDribbleBoundary";
const PAYLOAD_BYTES: usize = 512 * 1024;

/// A non-periodic payload (xorshift), so a dropped, repeated or reordered
/// chunk cannot go unnoticed.
fn payload() -> impl Iterator<Item = u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..PAYLOAD_BYTES).map(move |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_be_bytes()[0]
    })
}

#[tokio::test]
async fn one_byte_frames_reach_the_temp_file_within_a_small_heap() {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend(payload());
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    // One shared allocation; every frame is a one-byte view of it, made when
    // the stream is polled (no vector of frames, which would itself be 16 MiB).
    let body = Bytes::from(body);
    let frames = body.len();
    // One frame per poll, like a slow socket: an always-ready stream would let
    // multer pull the whole body into its parse buffer at once.
    let stream = futures_util::stream::iter(0..frames).then(move |at| {
        let frame = body.slice(at..=at);
        async move {
            tokio::task::yield_now().await;
            Ok::<_, Infallible>(frame)
        }
    });
    let app = Router::new()
        .route("/upload", post(upload))
        .layer(DefaultBodyLimit::disable());
    let request = Request::post("/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from_stream(stream))
        .expect("request");

    let start = LIVE.load(Ordering::Relaxed);
    PEAK.store(start, Ordering::Relaxed);
    let future = app.oneshot(request);
    let response = future.await.expect("infallible");
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(start);

    assert_eq!(response.status(), StatusCode::OK);
    let answer = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(&answer[..], b"true", "the temp file is byte-exact");
    // Bounded batches keep the upload within a few hundred KiB; batches
    // bounded by bytes alone put two 8 MiB vectors on top.
    eprintln!("one-byte-frame upload: peak heap above start {peak} B");
    #[cfg(not(all(feature = "jni", feature = "mimalloc")))]
    assert!(peak < 1024 * 1024, "peak heap above start is {peak} bytes");
}
