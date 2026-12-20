//! `vespera::__docs::CachedDocument`, the runtime of the `docs_url` /
//! `redoc_url` / `spec_url` routes `vespera!` emits: strong `ETag`, `304` on a
//! matching `If-None-Match`, and no more allocations per request than the
//! plain `(headers, &'static str)` handler it replaced.
//!
//! The routes below have exactly the shape `router_codegen/docs.rs` emits
//! (the macro's own output is covered by `axum-example`'s
//! `integration_docs.rs`).

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use rstest::rstest;
use tower::ServiceExt;
use vespera::__docs::CachedDocument;
use vespera::axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{
        HeaderValue, Method, StatusCode,
        header::{CONTENT_TYPE, ETAG, IF_NONE_MATCH},
    },
    response::{Html, Response},
    routing::get,
};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
// global allocator; the counters then stay at zero.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
struct Counting;

// SAFETY: every method delegates to `System` with the same arguments; the
// relaxed counter bump cannot affect allocation correctness.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
#[global_allocator]
static GLOBAL: Counting = Counting;

const SPEC: &str = r#"{"openapi":"3.1.0","info":{"title":"x","version":"1"}}"#;

fn app() -> Router {
    Router::new()
        .route(
            "/openapi.json",
            get(|request: Request| async move {
                static DOCUMENT: CachedDocument = CachedDocument::new();
                DOCUMENT.respond(&request, "application/json", || SPEC.into())
            }),
        )
        .route(
            "/docs",
            get(|request: Request| async move {
                static DOCUMENT: CachedDocument = CachedDocument::new();
                DOCUMENT.respond(&request, "text/html; charset=utf-8", || {
                    vespera::docs::swagger_ui_html(SPEC).into()
                })
            }),
        )
}

/// The handlers the routes used before (`OnceLock<String>` + `Html`, and a
/// `(headers, &'static str)` tuple), for the allocation comparison.
fn previous_app() -> Router {
    Router::new()
        .route(
            "/openapi.json",
            get(|| async {
                (
                    [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                    SPEC,
                )
            }),
        )
        .route(
            "/docs",
            get(|| async {
                static HTML: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                let html = HTML.get_or_init(|| vespera::docs::swagger_ui_html(SPEC));
                Html(html.as_str())
            }),
        )
}

async fn call(app: &Router, method: Method, path: &str, if_none_match: &[&str]) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    for value in if_none_match {
        request = request.header(IF_NONE_MATCH, *value);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn etag(app: &Router, path: &str) -> String {
    let response = call(app, Method::GET, path, &[]).await;
    response.headers()[ETAG].to_str().unwrap().to_owned()
}

#[rstest]
#[case::spec("/openapi.json", "application/json", SPEC.to_owned())]
#[case::page(
    "/docs",
    "text/html; charset=utf-8",
    vespera::docs::swagger_ui_html(SPEC)
)]
#[tokio::test]
async fn full_response_carries_a_strong_etag(
    #[case] path: &str,
    #[case] content_type: &str,
    #[case] body: String,
) {
    let app = app();
    let response = call(&app, Method::GET, path, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], content_type);
    let tag = response.headers()[ETAG].to_str().unwrap().to_owned();
    // Strong (no `W/`), quoted, and the same on every response.
    assert!(tag.starts_with('"') && tag.ends_with('"'), "{tag}");
    assert!(tag.ends_with(&format!("-{:x}\"", body.len())), "{tag}");
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes, body.as_bytes());
    assert_eq!(etag(&app, path).await, tag);
}

#[rstest]
#[case::exact(&["{tag}"])]
#[case::weak(&["W/{tag}"])]
#[case::star(&["*"])]
#[case::in_a_list(&["\"other\", {tag}"])]
#[case::second_field(&["\"other\"", "W/{tag}"])]
#[tokio::test]
async fn matching_if_none_match_is_answered_304_without_a_body(#[case] fields: &[&str]) {
    let app = app();
    for path in ["/openapi.json", "/docs"] {
        let tag = etag(&app, path).await;
        let fields: Vec<String> = fields.iter().map(|f| f.replace("{tag}", &tag)).collect();
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        for method in [Method::GET, Method::HEAD] {
            let response = call(&app, method, path, &fields).await;
            assert_eq!(
                response.status(),
                StatusCode::NOT_MODIFIED,
                "{path} {fields:?}"
            );
            assert_eq!(response.headers()[ETAG], tag.as_str());
            assert!(response.headers().get(CONTENT_TYPE).is_none());
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert!(bytes.is_empty());
        }
    }
}

#[rstest]
#[case::other_tag(&["\"0000000000000000-0\""])]
#[case::unquoted(&["{bare}"])]
#[case::empty(&[""])]
#[tokio::test]
async fn non_matching_if_none_match_gets_the_full_document(#[case] fields: &[&str]) {
    let app = app();
    let tag = etag(&app, "/openapi.json").await;
    let bare = tag.trim_matches('"');
    let fields: Vec<String> = fields.iter().map(|f| f.replace("{bare}", bare)).collect();
    let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
    let response = call(&app, Method::GET, "/openapi.json", &fields).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[ETAG], tag.as_str());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes, SPEC.as_bytes());
}

#[test]
fn default_is_an_empty_document() {
    static DOCUMENT: std::sync::LazyLock<CachedDocument> =
        std::sync::LazyLock::new(CachedDocument::default);
    let request = Request::new(Body::empty());
    let response = DOCUMENT.respond(&request, "text/plain", || "hi".into());
    assert_eq!(response.status(), StatusCode::OK);
}

/// Allocations of one request (router clone + dispatch + response), after a
/// warm-up request built every lazily initialised document.
fn allocations_per_request(app: &Router, path: &str, if_none_match: &[&str]) -> usize {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        drop(call(app, Method::GET, path, if_none_match).await);
        let before = ALLOCS.load(Ordering::Relaxed);
        let response = call(app, Method::GET, path, if_none_match).await;
        let after = ALLOCS.load(Ordering::Relaxed);
        drop(response);
        after - before
    })
}

/// The counter is process-global and libtest runs the other tests of this
/// file in parallel, so each count is the minimum of several samples: a
/// concurrent test can only inflate a sample, never lower it.
#[test]
fn etag_adds_no_allocation_per_request() {
    let min = |app: &Router, path: &str, fields: &[&str]| {
        (0..20)
            .map(|_| allocations_per_request(app, path, fields))
            .min()
            .unwrap()
    };
    let (app, previous) = (app(), previous_app());
    // The same request each time (an `If-None-Match` field costs the request
    // its own header-map allocations, whoever answers it).
    for path in ["/openapi.json", "/docs"] {
        for fields in [&[][..], &["*"][..]] {
            let before = min(&previous, path, fields);
            let after = min(&app, path, fields);
            eprintln!("{path} {fields:?}: before {before}, after {after}");
            assert!(after <= before, "{path} {fields:?}: {after} > {before}");
        }
    }
}
