//! A required form field that arrives costs a request no more than an optional
//! one: its name becomes an owned `String` only in the `MissingField` error of
//! a request that lacks it.
//!
//! This file holds ONE test on purpose: the allocation counter is
//! process-wide, and with a single test nothing else is counted.

#![cfg(all(
    feature = "multipart",
    // `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
    // global allocator: nothing can be counted.
    not(all(feature = "jni", feature = "mimalloc"))
))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use tower::ServiceExt;
use vespera::Multipart;
use vespera::axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::post,
};
use vespera::multipart::TypedMultipart;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method delegates to `System` with the same arguments; the
// counter observes nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Both forms from one macro: as a `$text:ty` fragment an `Option` is
/// optional all the same (it was refused, E0277).
macro_rules! form {
    ($form:ident, $text:ty, $number:ty) => {
        #[derive(Multipart)]
        struct $form {
            name: $text,
            city: $text,
            age: $number,
        }
    };
}
form!(Required, String, u32);
form!(Optional, Option<String>, Option<u32>);

async fn required(TypedMultipart(form): TypedMultipart<Required>) -> StatusCode {
    assert_eq!((&*form.name, &*form.city, form.age), ("Kim", "Seoul", 30));
    StatusCode::NO_CONTENT
}

async fn optional(TypedMultipart(form): TypedMultipart<Optional>) -> StatusCode {
    let form = (form.name.as_deref(), form.city.as_deref(), form.age);
    assert_eq!(form, (Some("Kim"), Some("Seoul"), Some(30)));
    StatusCode::NO_CONTENT
}

fn request(path: &str, fields: &[(&str, &str)]) -> Request<Body> {
    let mut body = String::new();
    for (name, value) in fields {
        body.push_str("--B\r\nContent-Disposition: form-data; name=\"");
        body.push_str(name);
        body.push_str("\"\r\n\r\n");
        body.push_str(value);
        body.push_str("\r\n");
    }
    body.push_str("--B--\r\n");
    Request::post(path)
        .header("content-type", "multipart/form-data; boundary=B")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn a_present_required_field_allocates_nothing_for_its_name() {
    let app = Router::new()
        .route("/required", post(required))
        .route("/optional", post(optional));
    let fields = [("name", "Kim"), ("city", "Seoul"), ("age", "30")];
    let mut counts = Vec::new();
    // Two rounds: the first one fills what the process keeps.
    for _ in 0..2 {
        for path in ["/required", "/optional"] {
            // Both paths are of one length, so the requests differ in nothing.
            let (app, request) = (app.clone(), request(path, &fields));
            let before = ALLOCATIONS.load(Ordering::Relaxed);
            let response = app.oneshot(request).await.unwrap();
            counts.push(ALLOCATIONS.load(Ordering::Relaxed) - before);
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
    }
    assert_eq!(counts[2], counts[3], "required, optional");

    // The error of a missing field still names it.
    let response = app
        .oneshot(request("/required", &fields[..2]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.contains("Missing field: `age`"), "{body}");
}
