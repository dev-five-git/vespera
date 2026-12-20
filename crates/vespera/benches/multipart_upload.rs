//! `NamedTempFile` multipart upload: time and peak heap of one request.
//!
//! Two shapes: a 16 MiB file streamed in 8 KiB request frames (many chunks,
//! many temp-file writes) and a 1 KiB file (one chunk: the per-upload fixed
//! cost, which bounds how many concurrent small uploads fit in memory).
//! Before the timing runs, each shape is uploaded once under a counting
//! allocator and its peak live heap above the starting point is printed, so
//! the write path's buffers show up directly. Every upload is checked
//! byte-exact against the payload, so the bench cannot measure a broken
//! write path.

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
use std::alloc::{GlobalAlloc, Layout, System};
use std::convert::Infallible;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, Bytes},
    extract::DefaultBodyLimit,
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::tempfile::NamedTempFile;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
// global allocator; the counters then stay at zero.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
struct Tracking;

// SAFETY: every method delegates to `System` with the same arguments; the
// counters only observe sizes.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let live = LIVE.fetch_add(new_size - layout.size(), Ordering::Relaxed)
                + (new_size - layout.size());
            PEAK.fetch_max(live, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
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

async fn upload(TypedMultipart(upload): TypedMultipart<Upload>) -> String {
    let mut file = upload.file.contents.reopen().expect("reopen");
    file.seek(SeekFrom::Start(0)).expect("rewind");
    // Hashed in fixed slices, so reading the file back adds a constant
    // 16 KiB to the peak instead of the file size.
    let (mut len, mut hash) = (0, FNV_OFFSET);
    let mut buf = vec![0; 16 * 1024];
    loop {
        let n = file.read(&mut buf).expect("read back");
        if n == 0 {
            break;
        }
        len += n;
        hash = fnv1a_from(hash, &buf[..n]);
    }
    format!("{len}:{hash:016x}")
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv1a_from(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_from(FNV_OFFSET, bytes)
}

const BOUNDARY: &str = "----VesperaBenchBoundary";

/// The request body of a one-file upload, cut into `frame`-byte frames.
fn frames(payload: &[u8], frame: usize) -> Vec<Bytes> {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(payload);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body.chunks(frame).map(Bytes::copy_from_slice).collect()
}

fn payload(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_be_bytes()[0]
        })
        .collect()
}

async fn send(app: &Router, frames: &[Bytes]) -> String {
    use futures_util::StreamExt;
    use tower::ServiceExt;
    // One frame per poll, like a socket: an always-ready stream would let
    // multer pull (and copy) the whole body into its parse buffer at once.
    // Owned: `Body::from_stream` needs a `'static` stream.
    let owned: Vec<Bytes> = frames.to_vec();
    let stream =
        futures_util::stream::iter(owned.into_iter().enumerate()).then(|(i, frame)| async move {
            if i > 0 {
                tokio::task::yield_now().await;
            }
            Ok::<_, Infallible>(frame)
        });
    let request = Request::post("/upload")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from_stream(stream))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let body = vespera::axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body = String::from_utf8(body.to_vec()).expect("utf-8");
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn bench_upload(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let app = Router::new()
        .route("/upload", post(upload))
        .layer(DefaultBodyLimit::disable());
    let mut group = c.benchmark_group("multipart_upload");
    for (name, len, frame) in [
        ("16MiB_8KiB_frames", 16 << 20, 8 << 10),
        ("1KiB", 1 << 10, 8 << 10),
    ] {
        let payload = payload(len);
        let expected = format!("{}:{:016x}", payload.len(), fnv1a(&payload));
        let frames = frames(&payload, frame);
        let start = LIVE.load(Ordering::Relaxed);
        PEAK.store(start, Ordering::Relaxed);
        let got = runtime.block_on(send(&app, &frames));
        let peak = PEAK.load(Ordering::Relaxed) - start;
        assert_eq!(got, expected, "{name}: byte-exact upload");
        eprintln!("multipart_upload/{name}: peak heap above start {peak} B");
        group.throughput(Throughput::Bytes(len as u64));
        group.bench_with_input(BenchmarkId::from_parameter(name), &frames, |b, frames| {
            b.iter(|| assert_eq!(runtime.block_on(send(&app, frames)), expected));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_upload);
criterion_main!(benches);
