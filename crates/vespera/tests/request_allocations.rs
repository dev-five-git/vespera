//! What one request costs on the heap, extractor by extractor: the same
//! request to the plain axum extractor and to the vespera one, counted.
//!
//! `Validated` adds nothing to a request it passes, not one byte, and its `422`
//! takes no more allocations than axum's own plain-text rejection of the same
//! input. A typed multipart upload allocates what the multipart parser and the
//! values themselves need. A number that goes down is tightened here; one that
//! goes up is a regression to explain.

#![cfg(all(
    feature = "validation",
    feature = "multipart",
    // `jni` + `mimalloc` (an `--all-features` build) installs mimalloc as the
    // global allocator: nothing to count with.
    not(all(feature = "jni", feature = "mimalloc"))
))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use axum::{
    Form, Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, Request},
    http::{HeaderValue, Method, header},
    routing::{get, post},
};
use rstest::rstest;
use serde::Deserialize;
use tower::ServiceExt;
use vespera::multipart::{FieldData, TypedMultipart};
use vespera::tempfile::NamedTempFile;
use vespera::{Multipart, Schema, Validated};

thread_local! {
    /// Allocations (and reallocations) of this thread and their bytes. Per
    /// thread, so tests running next to each other and the blocking pool do
    /// not count.
    static SPENT: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

struct Counting;

fn count(size: usize) {
    let _ = SPENT.try_with(|spent| {
        let (allocations, bytes) = spent.get();
        spent.set((allocations + 1, bytes + size));
    });
}

// SAFETY: every method delegates to `System` with the same arguments; the
// counter is a const-initialised thread-local without a destructor.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[derive(Deserialize, Schema)]
#[allow(dead_code)]
struct User {
    #[schema(min_length = 3, max_length = 32)]
    username: String,
    #[schema(format = "email")]
    email: String,
    #[schema(minimum = 18, maximum = 120)]
    age: u8,
    #[schema(pattern = "^[a-z]+$")]
    tag: String,
    #[schema(min_items = 1, max_items = 5)]
    list: Vec<String>,
}

#[derive(Deserialize, Schema)]
#[allow(dead_code)]
struct Flat {
    #[schema(min_length = 3, max_length = 32)]
    name: String,
    #[schema(minimum = 1, maximum = 120)]
    n: u32,
}

#[derive(Multipart)]
#[allow(dead_code)]
struct Scalars {
    n: u32,
    on: bool,
    f: f64,
    c: char,
}

#[derive(Multipart)]
#[allow(dead_code)]
struct Upload {
    file: FieldData<NamedTempFile>,
}

async fn json(_: Json<User>) {}
async fn json_validated(_: Validated<Json<User>>) {}
async fn form(_: Form<Flat>) {}
async fn form_validated(_: Validated<Form<Flat>>) {}
async fn query(_: Query<Flat>) {}
async fn query_validated(_: Validated<Query<Flat>>) {}
async fn path(_: Path<Flat>) {}
async fn path_validated(_: Validated<Path<Flat>>) {}
async fn scalars(_: TypedMultipart<Scalars>) {}
async fn upload(_: TypedMultipart<Upload>) {}

fn app() -> Router {
    Router::new()
        .route("/plain/json", post(json))
        .route("/validated/json", post(json_validated))
        .route("/plain/form", post(form))
        .route("/validated/form", post(form_validated))
        .route("/plain/query", get(query))
        .route("/validated/query", get(query_validated))
        .route("/plain/path/{name}/{n}", get(path))
        .route("/validated/path/{name}/{n}", get(path_validated))
        .route("/scalars", post(scalars))
        .route("/upload", post(upload))
}

/// Status, allocations and their bytes of one request to [`app`].
async fn cost(uri: &str, content: &'static str, body: &Bytes) -> (u16, usize, usize) {
    cost_to(&app(), uri, content, body).await
}

/// [`cost`] of a request to `app`: the cheapest of a few. The first one fills
/// what is built once (compiled patterns, thread-locals), and any may find no
/// idle thread in the blocking pool and start one.
async fn cost_to(
    app: &Router,
    uri: &str,
    content: &'static str,
    body: &Bytes,
) -> (u16, usize, usize) {
    let request = || {
        let mut request = Request::new(Body::from(body.clone()));
        *request.uri_mut() = uri.parse().expect("uri");
        if !content.is_empty() {
            *request.method_mut() = Method::POST;
            request
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content));
        }
        request
    };
    let mut least = (u16::MAX, usize::MAX, usize::MAX);
    for _ in 0..5 {
        let (service, request) = (app.clone(), request());
        let before = SPENT.with(Cell::get);
        let response = service.oneshot(request).await.expect("infallible");
        let after = SPENT.with(Cell::get);
        let status = response.status().as_u16();
        least = least.min((status, after.0 - before.0, after.1 - before.1));
    }
    least
}

const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";

/// A request `Validated` passes costs what the plain extractor costs; one it
/// answers with the `422` envelope at most what axum's rejection costs (a
/// failed rule, which axum has no counterpart for, has its own budget).
#[rstest]
#[case::json(
    "/json",
    JSON,
    r#"{"username":"alice","email":"a@example.com","age":30,"tag":"abc","list":["x"]}"#
)]
#[case::json_wrong_type(
    "/json",
    JSON,
    r#"{"username":"alice","email":"a@example.com","age":"x"}"#
)]
#[case::json_missing("/json", JSON, r#"{"username":"alice"}"#)]
#[case::json_syntax("/json", JSON, r#"{"username":"#)]
#[case::form("/form", FORM, "name=alice&n=3")]
#[case::form_wrong_type("/form", FORM, "name=alice&n=x")]
#[case::query("/query?name=alice&n=3", "", "")]
#[case::query_wrong_type("/query?name=alice&n=x", "", "")]
#[case::path("/path/alice/3", "", "")]
#[case::path_wrong_type("/path/alice/x", "", "")]
#[tokio::test]
async fn validated_allocates_no_more_than_the_plain_extractor(
    #[case] uri: &str,
    #[case] content: &'static str,
    #[case] body: &'static str,
) {
    let body = Bytes::from_static(body.as_bytes());
    let plain = cost(&format!("/plain{uri}"), content, &body).await;
    let validated = cost(&format!("/validated{uri}"), content, &body).await;
    eprintln!("{uri} (status, allocations, bytes): plain {plain:?}, validated {validated:?}");
    if plain.0 == 200 {
        assert_eq!(validated, plain);
    } else {
        assert!(validated.1 <= plain.1, "more allocations than axum");
    }
}

/// The same three routes mounted on axum's router and on the one `vespera!` builds.
fn mounted<S: Clone + Send + Sync + 'static>(state: S) -> [Router; 2] {
    let axum = Router::new()
        .route("/json", post(json))
        .route("/query", get(query))
        .route("/path/{name}/{n}", get(path));
    let vespera = vespera::__router::routes()
        .post("/json", json)
        .get("/query", query)
        .get("/path/{name}/{n}", path)
        .into_router();
    [axum, vespera].map(|router| router.with_state(state.clone()))
}

/// A route of `vespera!` costs a request what axum's own mounting costs. With a state
/// the service axum clones for each request also holds the pointer to the handler. Without
/// one an unoptimised build pays an allocation for that pointer; an optimised one mounts the
/// handler as axum does.
#[rstest]
#[case::json(
    "/json",
    JSON,
    r#"{"username":"alice","email":"a@example.com","age":30,"tag":"abc","list":["x"]}"#
)]
#[case::query("/query?name=alice&n=3", "", "")]
#[case::path("/path/alice/3", "", "")]
#[tokio::test]
async fn a_route_allocates_what_axums_own_does(
    #[case] uri: &str,
    #[case] content: &'static str,
    #[case] body: &'static str,
) {
    let body = Bytes::from_static(body.as_bytes());
    let pointer = size_of::<&dyn Fn()>();
    let [axum, vespera] = mounted(std::sync::Arc::new(7));
    let axum = cost_to(&axum, uri, content, &body).await;
    let vespera = cost_to(&vespera, uri, content, &body).await;
    eprintln!("{uri} with a state: axum {axum:?}, vespera {vespera:?}");
    assert_eq!(vespera, (200, axum.1, axum.2 + pointer));

    let [axum, vespera] = mounted(());
    let axum = cost_to(&axum, uri, content, &body).await;
    let vespera = cost_to(&vespera, uri, content, &body).await;
    eprintln!("{uri} without: axum {axum:?}, vespera {vespera:?}");
    let more = usize::from(cfg!(debug_assertions));
    assert_eq!(vespera, (200, axum.1 + more, axum.2 + more * pointer));
}

fn part(name: &str, value: &str) -> String {
    format!("--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
}

#[rstest]
#[case::one_failed_rule("/validated/form", FORM, "name=alice&n=0".to_owned(), 422, 22)]
#[case::scalars("/scalars", "multipart/form-data; boundary=B", part("n", "42") + &part("on", "true") + &part("f", "1.5") + &part("c", "x") + "--B--\r\n", 200, 55)]
#[case::upload("/upload", "multipart/form-data; boundary=B", part("file", "content") + "--B--\r\n", 200, 32)]
#[tokio::test]
async fn a_request_stays_within_its_budget(
    #[case] uri: &str,
    #[case] content: &'static str,
    #[case] body: String,
    #[case] status: u16,
    #[case] budget: usize,
) {
    let spent = cost(uri, content, &Bytes::from(body)).await;
    eprintln!("{uri}: {spent:?}");
    assert_eq!(spent.0, status);
    assert!(spent.1 <= budget, "{} allocations", spent.1);
}
