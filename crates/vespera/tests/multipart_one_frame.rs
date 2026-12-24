//! A large body handed over as ONE frame (a whole-body in-process, C ABI or
//! JVM dispatch) is not in memory twice while its file part is written out.
//!
//! The multipart parser copies every frame that is ready into its own buffer
//! before it parses any of them: a 16 MiB frame used to become a second 16 MiB.
//! The extractor hands it out in slices instead.  A text field needs all of its
//! bytes in memory anyway; it must not cost more than it did.
//!
//! ONE test on purpose: the allocator counters are process-wide (see
//! `multipart_dribble.rs`).

#![cfg(feature = "multipart")]

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};

use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::DefaultBodyLimit,
    http::Request,
    routing::post,
};
use vespera::multipart::TypedMultipart;
use vespera::tempfile::NamedTempFile;

/// Live heap bytes and their high-water mark.
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
// global allocator; only the byte-exact half of the test runs then.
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
        grow(new_size);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
#[global_allocator]
static GLOBAL: Tracking = Tracking;

const MIB: usize = 1024 * 1024;
const PAYLOAD_BYTES: usize = 16 * MIB;

#[derive(Multipart)]
struct File {
    #[form_data(limit = "unlimited")]
    file: NamedTempFile,
    /// Behind the file: the parser resumes in the right place after it.
    after: String,
}

#[derive(Multipart)]
struct Text {
    #[form_data(limit = "unlimited")]
    text: String,
    after: String,
}

/// A non-periodic ASCII payload (xorshift), so a dropped, repeated or
/// reordered slice cannot go unnoticed.
fn payload() -> impl Iterator<Item = u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..PAYLOAD_BYTES).map(move |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        b'a' + state.to_be_bytes()[0] % 26
    })
}

async fn file(TypedMultipart(form): TypedMultipart<File>) -> String {
    let mut file = form.file.reopen().expect("reopen");
    file.seek(SeekFrom::Start(0)).expect("rewind");
    let mut expected = payload();
    let (mut len, mut same) = (0, form.after == "end");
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

async fn text(TypedMultipart(form): TypedMultipart<Text>) -> String {
    (form.after == "end" && form.text.bytes().eq(payload())).to_string()
}

/// The heap an upload adds at its peak to what its body holds already.
async fn peak_of(path: &str, field: &str) -> usize {
    let mut body =
        format!("--B\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"f\"\r\n\r\n")
            .into_bytes();
    body.reserve_exact(PAYLOAD_BYTES + 256);
    body.extend(payload());
    body.extend_from_slice(
        b"\r\n--B\r\nContent-Disposition: form-data; name=\"after\"\r\n\r\nend\r\n--B--\r\n",
    );
    let app = Router::new()
        .route("/file", post(file))
        .route("/text", post(text))
        .layer(DefaultBodyLimit::disable());
    let request = Request::post(path)
        .header("content-type", "multipart/form-data; boundary=B")
        .body(Body::from(Bytes::from(body)))
        .expect("request");

    let start = LIVE.load(Ordering::Relaxed);
    PEAK.store(start, Ordering::Relaxed);
    let response = app.oneshot(request).await.expect("infallible");
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(start);

    assert_eq!(response.status(), 200);
    let answer = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(&answer[..], b"true", "`{field}` arrived byte for byte");
    peak
}

#[tokio::test]
async fn a_large_frame_is_not_in_memory_twice() {
    let file = peak_of("/file", "file").await;
    let text = peak_of("/text", "text").await;
    eprintln!("16 MiB in one frame: file +{file} B, text +{text} B");
    #[cfg(not(all(feature = "jni", feature = "mimalloc")))]
    {
        assert!(file < 4 * MIB, "a file part added {file} bytes");
        assert!(
            text < PAYLOAD_BYTES + MIB / 4,
            "a text part added {text} bytes"
        );
    }
}
