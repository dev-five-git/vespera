//! `Validated<E>` rejects what the bare extractor `E` rejects, and as `E` does.
//!
//! The bare axum extractor is the oracle: every request goes to a handler that
//! takes `E` and to one that takes `Validated<E>`.  A value that does not
//! deserialize becomes the `422` envelope carrying the bare rejection's own
//! message; every other rejection (syntax, content type, size, a body that
//! breaks off) is answered byte for byte as without the wrapper, and so is
//! every request the bare extractor takes.

#![cfg(feature = "validation")]

use rstest::rstest;
use serde::Deserialize;
use tower::ServiceExt;
use vespera::axum::{
    Form, Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path, Query},
    http::{HeaderMap, Method, Request, header::CONTENT_TYPE},
    routing::{any, get},
};
use vespera::{Schema, Validated};

#[derive(Debug, Deserialize, Schema)]
struct Entry {
    #[schema(min_length = 1)]
    name: String,
    #[schema(minimum = 1)]
    n: u32,
}

async fn json(Json(entry): Json<Entry>) -> String {
    format!("{entry:?}")
}
async fn json_validated(Validated(Json(entry)): Validated<Json<Entry>>) -> String {
    format!("{entry:?}")
}
async fn form(Form(entry): Form<Entry>) -> String {
    format!("{entry:?}")
}
async fn form_validated(Validated(Form(entry)): Validated<Form<Entry>>) -> String {
    format!("{entry:?}")
}
async fn query(Query(entry): Query<Entry>) -> String {
    format!("{entry:?}")
}
async fn query_validated(Validated(Query(entry)): Validated<Query<Entry>>) -> String {
    format!("{entry:?}")
}
async fn path(Path(entry): Path<Entry>) -> String {
    format!("{entry:?}")
}
async fn path_validated(Validated(Path(entry)): Validated<Path<Entry>>) -> String {
    format!("{entry:?}")
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Bytes,
}

/// The answer of the bare (`/bare/..`) or wrapped (`/validated/..`) handler.
async fn answer(under: &str, method: &Method, uri: &str, content: &str, body: Body) -> Answer {
    let app = Router::new()
        .route("/bare/json", any(json))
        .route("/validated/json", any(json_validated))
        .route("/bare/form", any(form))
        .route("/validated/form", any(form_validated))
        .route("/bare/query", get(query))
        .route("/validated/query", get(query_validated))
        .route("/bare/path/{name}/{n}", get(path))
        .route("/validated/path/{name}/{n}", get(path_validated))
        .layer(DefaultBodyLimit::max(256));
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/{under}{uri}"));
    if !content.is_empty() {
        request = request.header(CONTENT_TYPE, content);
    }
    let response = app
        .oneshot(request.body(body).expect("request"))
        .await
        .expect("infallible");
    Answer {
        status: response.status().as_u16(),
        headers: response.headers().clone(),
        body: to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body"),
    }
}

/// How the bare extractors start the text of a deserialize error.
const DESERIALIZE_ERRORS: [&str; 5] = [
    "Failed to deserialize the JSON body into the target type: ",
    "Failed to deserialize form body: ",
    "Failed to deserialize form: ",
    "Failed to deserialize query string: ",
    "Invalid URL: ",
];

/// Send one request both ways. `at` is the envelope path expected for a value
/// that does not deserialize, `None` when the answers must be the same.
async fn compare(
    method: Method,
    uri: &str,
    content: &str,
    body: impl Fn() -> Body,
    at: Option<&str>,
) {
    let bare = answer("bare", &method, uri, content, body()).await;
    let validated = answer("validated", &method, uri, content, body()).await;
    let text = String::from_utf8(bare.body.to_vec()).expect("utf-8");
    let refused = DESERIALIZE_ERRORS
        .iter()
        .find_map(|start| text.strip_prefix(start));
    assert_eq!(refused.is_some(), at.is_some(), "bare: {text}");
    if let (Some(reason), Some(at)) = (refused, at) {
        assert_eq!(validated.status, 422, "bare: {text}");
        assert_eq!(validated.headers[CONTENT_TYPE], "application/json");
        let envelope: serde_json::Value =
            serde_json::from_slice(&validated.body).expect("the envelope");
        assert_eq!(envelope["errors"].as_array().map(Vec::len), Some(1));
        let error = &envelope["errors"][0];
        assert_eq!(error["path"], at, "bare: {text}");
        // The bare text is `<serde path>: <message>`, or the message alone.
        let message = error["message"].as_str().expect("a message");
        let before = reason.strip_suffix(message).expect("the bare message");
        assert!(before.is_empty() || before.ends_with(": "), "bare: {text}");
    } else {
        assert_eq!(validated.status, bare.status, "bare: {text}");
        assert_eq!(validated.headers, bare.headers, "bare: {text}");
        assert_eq!(validated.body, bare.body, "bare: {text}");
    }
}

const JSON: &str = "application/json";
const FORM: &str = "application/x-www-form-urlencoded";

#[rstest]
#[case::taken(JSON, br#"{"name":"a","n":3,"else":[]}"#, None)]
#[case::taken_as_a_json_suffix("application/problem+json", br#"{"name":"a","n":3}"#, None)]
#[case::taken_with_parameters("application/json; charset=utf-8", br#"{"name":"a","n":3}"#, None)]
#[case::taken_as_a_sequence(JSON, br#"["a",3]"#, None)]
#[case::no_content_type("", br#"{"name":"a","n":3}"#, None)]
#[case::other_content_type("text/plain", br#"{"name":"a","n":3}"#, None)]
#[case::malformed_content_type("json", br#"{"name":"a","n":3}"#, None)]
#[case::empty(JSON, b"", None)]
#[case::cut_off(JSON, br#"{"name":"a","n":"#, None)]
#[case::trailing_text(JSON, br#"{"name":"a","n":3} x"#, None)]
#[case::bad_literal(JSON, b"nul", None)]
#[case::trailing_comma(JSON, br#"{"name":"a","n":3,}"#, None)]
#[case::not_utf8(JSON, b"{\"name\":\"\xff\",\"n\":3}", None)]
#[case::raw_control_character(JSON, b"{\"name\":\"\n\",\"n\":3}", None)]
#[case::lone_surrogate(JSON, br#"{"name":"\ud800","n":3}"#, None)]
#[case::number_out_of_range(JSON, br#"{"name":"a","n":1e999}"#, None)]
#[case::too_large(JSON, &[b' '; 257], None)]
#[case::null(JSON, b"null", Some(""))]
#[case::empty_sequence(JSON, b"[]", Some(""))]
#[case::wrong_type(JSON, br#"{"name":"a","n":"3"}"#, Some("n"))]
#[case::null_value(JSON, br#"{"name":null,"n":3}"#, Some("name"))]
#[case::negative(JSON, br#"{"name":"a","n":-1}"#, Some("n"))]
#[case::too_large_a_number(JSON, br#"{"name":"a","n":4294967296}"#, Some("n"))]
#[case::fraction(JSON, br#"{"name":"a","n":1.5}"#, Some("n"))]
#[case::missing(JSON, br#"{"name":"a"}"#, Some("n"))]
#[case::repeated(JSON, br#"{"name":"a","n":3,"n":3}"#, Some(""))]
#[tokio::test]
async fn a_json_body_is_judged_as_without_the_wrapper(
    #[case] content: &str,
    #[case] body: &'static [u8],
    #[case] at: Option<&str>,
) {
    compare(Method::POST, "/json", content, || Body::from(body), at).await;
}

#[rstest]
#[case::taken(FORM, b"name=a+b&n=3&else=1", None)]
#[case::taken_with_invalid_utf8(FORM, b"name=%ff%zz&n=3", None)]
#[case::no_content_type("", b"name=a&n=3", None)]
#[case::other_content_type("multipart/form-data; boundary=B", b"name=a&n=3", None)]
#[case::too_large(FORM, &[b'&'; 257], None)]
#[case::empty(FORM, b"", Some("name"))]
#[case::wrong_type(FORM, b"name=a&n=x", Some("n"))]
#[case::empty_number(FORM, b"name=a&n=", Some("n"))]
#[case::missing(FORM, b"n=3", Some("name"))]
#[case::repeated(FORM, b"name=a&n=3&n=4", Some(""))]
#[tokio::test]
async fn a_form_body_is_judged_as_without_the_wrapper(
    #[case] content: &str,
    #[case] body: &'static [u8],
    #[case] at: Option<&str>,
) {
    compare(Method::POST, "/form", content, || Body::from(body), at).await;
}

/// A form read from the query string (`GET`), a query and a path: bare, each
/// answers a value that does not deserialize with `400`.
#[rstest]
#[case::form_taken("/form?name=a&n=3", None)]
#[case::form_wrong_type("/form?name=a&n=x", Some("n"))]
#[case::form_without_a_query("/form", Some("name"))]
#[case::query_taken("/query?name=%EA%B0%80&n=3", None)]
#[case::query_wrong_type("/query?name=a&n=-3", Some("n"))]
#[case::query_missing("/query?name=a", Some("n"))]
#[case::query_repeated("/query?name=a&name=b&n=3", Some(""))]
#[case::query_absent("/query", Some("name"))]
#[case::path_taken("/path/%EA%B0%80/3", None)]
#[case::path_wrong_type("/path/a/x", Some("n"))]
#[case::path_too_large("/path/a/4294967296", Some("n"))]
#[case::path_not_utf8("/path/%ff/3", Some("name"))]
#[tokio::test]
async fn a_url_is_judged_as_without_the_wrapper(#[case] uri: &str, #[case] at: Option<&str>) {
    compare(Method::GET, uri, "", Body::empty, at).await;
}

/// A body that breaks off (the client went away) is the bare extractor's error.
#[rstest]
#[case::json("/json", JSON)]
#[case::form("/form", FORM)]
#[tokio::test]
async fn a_body_that_breaks_off_is_the_bare_error(#[case] uri: &str, #[case] content: &str) {
    let body = || {
        Body::from_stream(futures_util::stream::iter([
            Ok(Bytes::from_static(b"name=")),
            Err(std::io::Error::other("connection reset")),
        ]))
    };
    compare(Method::POST, uri, content, body, None).await;
}
