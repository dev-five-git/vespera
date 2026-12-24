//! When the temp file of a `NamedTempFile` part exists on disk.
//!
//! The file is created by the first batch write, so a part that is refused
//! before (too large within its first batch, the usual over-limit upload of a
//! small limit) never touches the disk; a refused or finished upload leaves no
//! file behind; and a directory that takes no file is the server's failure, the
//! generic `500`.
//!
//! ONE test on purpose: the temp directory is overridden process-wide, and its
//! files are counted.

#![cfg(feature = "multipart")]

use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, to_bytes},
    extract::DefaultBodyLimit,
    http::Request,
    routing::post,
};
use vespera::multipart::TypedMultipart;
use vespera::tempfile::{self, NamedTempFile};

static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[derive(Multipart)]
struct Small {
    #[form_data(limit = "4KiB")]
    file: NamedTempFile,
}

#[derive(Multipart)]
struct Large {
    #[form_data(limit = "1MiB")]
    file: NamedTempFile,
}

fn files_in(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("the temp directory").count()
}

/// The content length, read from the handle as it was handed over, and how
/// many files the upload keeps.
fn answer(mut file: &std::fs::File) -> String {
    let read = std::io::copy(&mut file, &mut std::io::sink()).expect("read back");
    format!("{read} bytes, {} file", files_in(DIR.get().unwrap()))
}

async fn small(TypedMultipart(form): TypedMultipart<Small>) -> String {
    answer(form.file.as_file())
}

async fn large(TypedMultipart(form): TypedMultipart<Large>) -> String {
    answer(form.file.as_file())
}

async fn upload(path: &str, len: usize) -> (u16, String) {
    let app = Router::new()
        .route("/small", post(small))
        .route("/large", post(large))
        .layer(DefaultBodyLimit::disable());
    let body = format!(
        "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f\"\r\n\r\n{}\r\n--B--\r\n",
        "z".repeat(len)
    );
    let request = Request::post(path)
        .header("content-type", "multipart/form-data; boundary=B")
        .body(Body::from(body))
        .expect("request");
    let response = app.oneshot(request).await.expect("infallible");
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8(body.to_vec()).expect("utf-8"))
}

#[tokio::test]
async fn a_temp_file_exists_only_while_its_upload_does() {
    let parent = tempfile::tempdir().expect("a directory of our own");
    let dir = parent.path().join("uploads");
    std::fs::create_dir(&dir).expect("the temp directory");
    tempfile::env::override_temp_dir(&dir).expect("not overridden before");
    DIR.set(dir.clone()).expect("set once");

    for len in [0, 1, 4096] {
        let taken = (200, format!("{len} bytes, 1 file"));
        assert_eq!(upload("/small", len).await, taken);
        assert_eq!(files_in(&dir), 0, "a finished upload of {len} B");
    }
    assert_eq!(
        upload("/large", 1024 * 1024).await,
        (200, "1048576 bytes, 1 file".to_owned())
    );
    assert_eq!(files_in(&dir), 0);

    // Refused after some batches were written: the write in flight finishes
    // on the blocking pool and removes the file.
    assert_eq!(upload("/large", 1024 * 1024 + 1).await.0, 413);
    let deadline = Instant::now() + Duration::from_secs(10);
    while files_in(&dir) > 0 {
        assert!(Instant::now() < deadline, "a refused upload left its file");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Without the directory no file can be created. A part over its limit is
    // still the client's error: it never asked for one.
    std::fs::remove_dir(&dir).expect("empty");
    assert_eq!(upload("/small", 4097).await.0, 413);
    assert_eq!(
        upload("/small", 4096).await,
        (
            500,
            r#"{"errors":[{"message":"internal error while processing multipart request","path":""}]}"#
                .to_owned()
        )
    );
}
