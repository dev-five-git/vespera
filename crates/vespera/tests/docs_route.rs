//! `vespera::__docs::CachedDocument`, the runtime of the `docs_url` /
//! `redoc_url` / `spec_url` routes `vespera!` emits: `Accept-Encoding`
//! negotiated gzip, a strong `ETag` per representation, `304` on a matching
//! `If-None-Match`, and no more allocations per request than the plain
//! `(headers, &'static str)` handler it replaced.
//!
//! The routes below have the shape `router_codegen/docs.rs` emits (the
//! macro's own output is covered by `axum-example`'s `integration/docs.rs`);
//! the runtime-built one also awaits `CachedDocument::prepare` first, which
//! moves its one-time build to the blocking pool.

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use std::sync::LazyLock;

use rstest::rstest;
use tower::ServiceExt;
use vespera::__docs::{CachedDocument, Gzip, gzip};
use vespera::axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{
        HeaderName, HeaderValue, Method, StatusCode,
        header::{
            ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
            VARY,
        },
    },
    response::{Html, Response},
    routing::get,
};

thread_local! {
    /// Allocations (and reallocations) made by the current thread. Per thread,
    /// not process-wide: libtest runs this file's other tests in parallel,
    /// and a global counter picked up their allocations (CI's Linux runner
    /// counted one more for whichever handler it happened to be measuring).
    /// Const-initialised and without a destructor, so the allocator can bump
    /// it without allocating or registering anything.
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

/// Count one allocation on this thread (a no-op while it is being torn down).
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
fn bump() {
    let _ = ALLOCS.try_with(|count| count.set(count.get() + 1));
}

// `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
// global allocator; the counters then stay at zero.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
struct Counting;

// SAFETY: every method delegates to `System` with the same arguments; the
// thread-local counter bump cannot affect allocation correctness.
#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[cfg(not(all(feature = "jni", feature = "mimalloc")))]
#[global_allocator]
static GLOBAL: Counting = Counting;

const SPEC: &str = r#"{"openapi":"3.1.0","info":{"title":"x","version":"1"}}"#;

/// The spec compressed "at compile time" (what a `Precompressed` slot holds).
static SPEC_GZ: LazyLock<&'static [u8]> = LazyLock::new(|| gzip(SPEC.as_bytes()).leak());

/// The spec route with a compile-time gzip member (`Gzip::Static`), the page
/// route compressed on its first gzip request (`Gzip::Lazy`, a merged spec).
fn app() -> Router {
    Router::new()
        .route(
            "/openapi.json",
            get(|request: Request| async move {
                static DOCUMENT: CachedDocument = CachedDocument::new();
                DOCUMENT.respond(
                    &request,
                    "application/json",
                    || SPEC.into(),
                    Gzip::Static(*SPEC_GZ),
                )
            }),
        )
        .route(
            "/docs",
            get(|request: Request| async move {
                static DOCUMENT: CachedDocument = CachedDocument::new();
                // A runtime-built document: built on the blocking pool by
                // `prepare`, which costs a warm request nothing (the
                // allocation test below counts this route too).
                DOCUMENT
                    .prepare(
                        &request,
                        || vespera::docs::swagger_ui_html(SPEC).into(),
                        Gzip::Lazy(gzip),
                    )
                    .await;
                DOCUMENT.respond(
                    &request,
                    "text/html; charset=utf-8",
                    || vespera::docs::swagger_ui_html(SPEC).into(),
                    Gzip::Lazy(gzip),
                )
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
    let headers: Vec<_> = if_none_match.iter().map(|v| (IF_NONE_MATCH, *v)).collect();
    call_with(app, method, path, &headers).await
}

async fn call_with(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(HeaderName, &str)],
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(name, *value);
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
    let response = DOCUMENT.respond(&request, "text/plain", || "hi".into(), Gzip::Lazy(gzip));
    assert_eq!(response.status(), StatusCode::OK);
}

/// Inflate a gzip member (header and trailer checked by length only; the
/// byte-level format is `vespera_core::gzip`'s own test).
fn gunzip(member: &[u8]) -> Vec<u8> {
    assert_eq!(member[..3], [0x1f, 0x8b, 8]);
    miniz_oxide::inflate::decompress_to_vec(&member[10..member.len() - 8]).unwrap()
}

fn header<'a>(response: &'a Response, name: &HeaderName) -> Option<&'a str> {
    response
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap())
}

/// The identity document of `path` and its tag (no `Accept-Encoding`: the
/// shape of an in-process JNI / FFI fetch).
async fn identity(app: &Router, path: &str) -> (Vec<u8>, String) {
    let response = call_with(app, Method::GET, path, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, &CONTENT_ENCODING), None);
    assert_eq!(header(&response, &VARY), Some("accept-encoding"));
    let tag = header(&response, &ETAG).unwrap().to_owned();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (body.to_vec(), tag)
}

/// A gzip-accepting request gets the compressed document — byte-exact after
/// inflating — with its own strong tag, `Vary` and the compressed length; a
/// request without `Accept-Encoding` still gets identity.
#[rstest]
#[case::static_member("/openapi.json")]
#[case::lazy_member("/docs")]
#[tokio::test]
async fn gzip_is_served_when_accepted(#[case] path: &str) {
    let app = app();
    let (plain, plain_tag) = identity(&app, path).await;
    let accept = [(ACCEPT_ENCODING, "gzip, deflate, br")];
    let response = call_with(&app, Method::GET, path, &accept).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, &CONTENT_ENCODING), Some("gzip"));
    assert_eq!(header(&response, &VARY), Some("accept-encoding"));
    let tag = header(&response, &ETAG).unwrap().to_owned();
    assert!(tag.starts_with('"') && tag.ends_with("-gzip\""), "{tag}");
    assert_ne!(tag, plain_tag);
    let length: usize = header(&response, &CONTENT_LENGTH).unwrap().parse().unwrap();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(length, body.len());
    assert_eq!(gunzip(&body), plain);
    // Served from the same cached member every time.
    let again = call_with(&app, Method::GET, path, &accept).await;
    assert_eq!(header(&again, &ETAG), Some(tag.as_str()));
    assert_eq!(identity(&app, path).await, (plain, plain_tag));
}

#[rstest]
#[case::refused(&[(ACCEPT_ENCODING, "gzip;q=0, *")])]
#[case::identity_preferred(&[(ACCEPT_ENCODING, "gzip;q=0.5, identity")])]
#[case::other_coding(&[(ACCEPT_ENCODING, "br")])]
#[tokio::test]
async fn gzip_is_not_served_when_not_preferred(#[case] headers: &[(HeaderName, &str)]) {
    let app = app();
    let response = call_with(&app, Method::GET, "/openapi.json", headers).await;
    assert_eq!(header(&response, &CONTENT_ENCODING), None);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body, SPEC.as_bytes());
}

/// `If-None-Match` is compared with the tag of the representation the
/// request selects: each tag revalidates only its own representation.
#[tokio::test]
async fn etags_revalidate_their_own_representation() {
    let app = app();
    for path in ["/openapi.json", "/docs"] {
        let (plain, plain_tag) = identity(&app, path).await;
        let gzipped = call_with(&app, Method::GET, path, &[(ACCEPT_ENCODING, "gzip")]).await;
        let gzip_tag = header(&gzipped, &ETAG).unwrap().to_owned();
        let gzip_length = header(&gzipped, &CONTENT_LENGTH).unwrap().to_owned();
        for (accept, inm, status) in [
            ("gzip", &gzip_tag, StatusCode::NOT_MODIFIED),
            ("gzip", &plain_tag, StatusCode::OK),
            ("identity", &plain_tag, StatusCode::NOT_MODIFIED),
            ("identity", &gzip_tag, StatusCode::OK),
        ] {
            let headers = [(ACCEPT_ENCODING, accept), (IF_NONE_MATCH, inm.as_str())];
            let response = call_with(&app, Method::GET, path, &headers).await;
            assert_eq!(response.status(), status, "{path} {accept} {inm}");
            let (selected, length) = if accept == "gzip" {
                (&gzip_tag, gzip_length.clone())
            } else {
                (&plain_tag, plain.len().to_string())
            };
            assert_eq!(header(&response, &ETAG), Some(selected.as_str()));
            assert_eq!(header(&response, &VARY), Some("accept-encoding"));
            // A `304` carries the length its `200` would (RFC 9110 §8.6).
            assert_eq!(header(&response, &CONTENT_LENGTH), Some(length.as_str()));
            if status == StatusCode::NOT_MODIFIED {
                assert_eq!(header(&response, &CONTENT_ENCODING), None);
                assert_eq!(header(&response, &CONTENT_TYPE), None);
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                assert!(body.is_empty());
            }
        }
    }
}

/// `HEAD` gets the headers of the `GET` it stands for (the compressed length
/// included) and no body.
#[rstest]
#[case::identity("identity", None)]
#[case::gzip("gzip", Some("gzip"))]
#[tokio::test]
async fn head_reports_the_selected_representation(
    #[case] accept: &str,
    #[case] encoding: Option<&str>,
) {
    let app = app();
    let headers = [(ACCEPT_ENCODING, accept)];
    let get = call_with(&app, Method::GET, "/openapi.json", &headers).await;
    let head = call_with(&app, Method::HEAD, "/openapi.json", &headers).await;
    assert_eq!(head.status(), StatusCode::OK);
    for name in [&CONTENT_LENGTH, &ETAG, &CONTENT_TYPE, &VARY] {
        assert_eq!(header(&head, name), header(&get, name), "{name}");
    }
    assert_eq!(header(&head, &CONTENT_ENCODING), encoding);
    let get_body = to_bytes(get.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        header(&head, &CONTENT_LENGTH),
        Some(get_body.len().to_string().as_str())
    );
    let body = to_bytes(head.into_body(), usize::MAX).await.unwrap();
    assert!(body.is_empty());
}

/// Allocations of one request (router clone + dispatch + response), after a
/// warm-up request built every lazily initialised document. The
/// current-thread runtime polls everything on this thread, so the
/// thread-local count is exact.
fn allocations_per_request(app: &Router, path: &str, if_none_match: &[&str]) -> usize {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        drop(call(app, Method::GET, path, if_none_match).await);
        let before = ALLOCS.with(Cell::get);
        let response = call(app, Method::GET, path, if_none_match).await;
        let after = ALLOCS.with(Cell::get);
        drop(response);
        after - before
    })
}

#[test]
fn docs_routes_allocate_less_than_a_plain_handler() {
    let (app, previous) = (app(), previous_app());
    // The same request each time (an `If-None-Match` field costs the request
    // its own header-map allocations, whoever answers it). `saved`: every
    // header value is shared (the `ETag`, `Vary` and the cached
    // `Content-Length`, which axum would otherwise format per response), so a
    // full response allocates one less than the previous handler; a `304`
    // (the previous handler ignored `If-None-Match`) also skips the body box.
    for path in ["/openapi.json", "/docs"] {
        for (fields, saved) in [(&[][..], 1), (&["*"][..], 2)] {
            let before = allocations_per_request(&previous, path, fields);
            let after = allocations_per_request(&app, path, fields);
            eprintln!("{path} {fields:?}: before {before}, after {after}");
            // Deterministic: the same request allocates the same on every run.
            assert_eq!(after, allocations_per_request(&app, path, fields));
            if cfg!(not(all(feature = "jni", feature = "mimalloc"))) {
                assert_eq!(after + saved, before, "{path} {fields:?}");
            }
        }
    }
}
