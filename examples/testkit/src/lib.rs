//! In-process HTTP client for the examples' integration tests.
//!
//! Drives an [`axum::Router`](vespera::axum::Router) through
//! `tower::ServiceExt::oneshot` - no socket, no extra crates beyond the ones
//! axum already depends on. It covers exactly the request/response surface the
//! examples' tests use.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use serde::{Serialize, de::DeserializeOwned};
use tower::ServiceExt;
use vespera::axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header::CONTENT_TYPE},
};

const MULTIPART_BOUNDARY: &str = "----testkit-boundary";

/// A router wrapped for issuing requests against it.
pub struct TestServer {
    router: Router,
}

impl TestServer {
    #[must_use]
    pub const fn new(router: Router) -> Self {
        Self { router }
    }

    #[must_use]
    pub fn get(&self, path: &str) -> TestRequest {
        self.request(Method::GET, path)
    }

    #[must_use]
    pub fn post(&self, path: &str) -> TestRequest {
        self.request(Method::POST, path)
    }

    #[must_use]
    pub fn put(&self, path: &str) -> TestRequest {
        self.request(Method::PUT, path)
    }

    #[must_use]
    pub fn patch(&self, path: &str) -> TestRequest {
        self.request(Method::PATCH, path)
    }

    fn request(&self, method: Method, path: &str) -> TestRequest {
        TestRequest {
            router: self.router.clone(),
            method,
            uri: path.to_owned(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
        }
    }
}

/// A pending request; `.await` sends it and yields the [`TestResponse`].
pub struct TestRequest {
    router: Router,
    method: Method,
    uri: String,
    headers: HeaderMap,
    body: Bytes,
}

impl TestRequest {
    #[must_use]
    pub fn json<T: Serialize>(self, value: &T) -> Self {
        let body = serde_json::to_vec(value).expect("request body serializes to JSON");
        self.content_type("application/json").bytes(body.into())
    }

    #[must_use]
    pub fn multipart(self, form: MultipartForm) -> Self {
        self.content_type(&format!(
            "multipart/form-data; boundary={MULTIPART_BOUNDARY}"
        ))
        .bytes(form.encode().into())
    }

    #[must_use]
    pub fn content_type(mut self, content_type: &str) -> Self {
        // Single-valued: a later body (`json` / `multipart`) replaces it.
        self.headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(content_type).expect("valid header value"),
        );
        self
    }

    #[must_use]
    pub fn bytes(mut self, body: Bytes) -> Self {
        self.body = body;
        self
    }

    /// Add a header value; a repeated name sends every value (`Accept`,
    /// `Cookie`, ...), it never replaces the earlier one.
    #[must_use]
    pub fn add_header(mut self, name: HeaderName, value: &str) -> Self {
        self.headers.append(
            name,
            HeaderValue::from_str(value).expect("valid header value"),
        );
        self
    }
}

impl IntoFuture for TestRequest {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = Request::builder()
                .method(self.method)
                .uri(self.uri)
                .body(Body::from(self.body))
                .expect("valid request");
            *request.headers_mut() = self.headers;
            let Ok(response) = self.router.oneshot(request).await;
            let (parts, body) = response.into_parts();
            TestResponse {
                status: parts.status,
                headers: parts.headers,
                body: to_bytes(body, usize::MAX)
                    .await
                    .expect("response body is readable"),
            }
        })
    }
}

/// A fully buffered response.
pub struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl TestResponse {
    #[must_use]
    pub const fn status_code(&self) -> StatusCode {
        self.status
    }

    #[must_use]
    pub const fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The raw body (a gzip member, an image, ...).
    #[must_use]
    pub const fn bytes(&self) -> &Bytes {
        &self.body
    }

    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    #[must_use]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).expect("response body is the expected JSON")
    }

    pub fn assert_status(&self, expected: StatusCode) {
        assert_eq!(self.status, expected, "response body: {}", self.text());
    }

    pub fn assert_status_ok(&self) {
        self.assert_status(StatusCode::OK);
    }

    pub fn assert_status_not_found(&self) {
        self.assert_status(StatusCode::NOT_FOUND);
    }

    pub fn assert_text(&self, expected: &str) {
        assert_eq!(self.text(), expected);
    }
}

/// A `multipart/form-data` body under construction.
#[derive(Default)]
pub struct MultipartForm {
    parts: Vec<(String, Part)>,
}

impl MultipartForm {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn add_text(self, name: &str, text: impl Into<String>) -> Self {
        self.add_part(name, Part::bytes(text.into().into_bytes()))
    }

    #[must_use]
    pub fn add_part(mut self, name: &str, part: Part) -> Self {
        assert_quotable("field name", name);
        assert!(
            !part
                .bytes
                .windows(MULTIPART_BOUNDARY.len())
                .any(|window| window == MULTIPART_BOUNDARY.as_bytes()),
            "multipart part {name:?} must not contain the boundary {MULTIPART_BOUNDARY:?}",
        );
        self.parts.push((name.to_owned(), part));
        self
    }

    fn encode(self) -> Vec<u8> {
        let mut body = Vec::new();
        for (name, part) in self.parts {
            body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"").as_bytes(),
            );
            if let Some(file_name) = part.file_name {
                body.extend_from_slice(format!("; filename=\"{file_name}\"").as_bytes());
            }
            body.extend_from_slice(b"\r\n\r\n");
            body.extend_from_slice(&part.bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
        body
    }
}

/// One field of a [`MultipartForm`]; a file when it has a file name.
pub struct Part {
    bytes: Vec<u8>,
    file_name: Option<String>,
}

impl Part {
    #[must_use]
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            bytes: bytes.into(),
            file_name: None,
        }
    }

    #[must_use]
    pub fn file_name(mut self, file_name: &str) -> Self {
        assert_quotable("file name", file_name);
        self.file_name = Some(file_name.to_owned());
        self
    }
}

/// Panics when `value` cannot sit inside a quoted `Content-Disposition`
/// parameter. The testkit does not escape, so a quote, backslash or line
/// break would produce a malformed header.
fn assert_quotable(what: &str, value: &str) {
    assert!(
        !value.contains(['"', '\\', '\r', '\n']),
        "multipart {what} {value:?} must not contain a quote, backslash or line break",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_encodes_quoted_names_for_plain_names() {
        let body = MultipartForm::new()
            .add_text("title", "hi")
            .add_part("upload", Part::bytes("data").file_name("a b.txt"))
            .encode();
        let text = String::from_utf8(body).expect("utf-8 body");
        assert!(text.contains("Content-Disposition: form-data; name=\"title\"\r\n\r\nhi"));
        assert!(text.contains("name=\"upload\"; filename=\"a b.txt\"\r\n\r\ndata"));
    }

    #[test]
    #[should_panic(expected = "multipart field name")]
    fn multipart_field_name_with_a_quote_is_rejected() {
        let _ = MultipartForm::new().add_text("a\"b", "x");
    }

    #[test]
    #[should_panic(expected = "multipart field name")]
    fn multipart_field_name_with_a_backslash_is_rejected() {
        let _ = MultipartForm::new().add_text("a\\b", "x");
    }

    #[test]
    #[should_panic(expected = "multipart file name")]
    fn multipart_file_name_with_a_line_break_is_rejected() {
        let _ = Part::bytes("x").file_name("a\r\nb");
    }

    #[test]
    #[should_panic(expected = "must not contain the boundary")]
    fn multipart_part_containing_the_boundary_is_rejected() {
        let payload = format!("x\r\n--{MULTIPART_BOUNDARY}\r\ny");
        let _ = MultipartForm::new().add_part("f", Part::bytes(payload));
    }

    #[test]
    fn add_header_keeps_every_value_and_content_type_replaces() {
        let request = TestServer::new(Router::new())
            .get("/")
            .add_header(vespera::axum::http::header::ACCEPT, "text/html")
            .add_header(vespera::axum::http::header::ACCEPT, "application/json")
            .content_type("text/plain")
            .json(&1);
        let accept: Vec<_> = request.headers.get_all("accept").iter().collect();
        assert_eq!(accept, ["text/html", "application/json"]);
        let content_type: Vec<_> = request.headers.get_all(CONTENT_TYPE).iter().collect();
        assert_eq!(content_type, ["application/json"]);
    }
}
