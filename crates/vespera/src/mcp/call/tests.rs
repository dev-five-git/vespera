use axum::response::IntoResponse;
use rstest::rstest;
use serde_json::json;

use super::*;
use crate::mcp::tools::Tools;

/// The tool of `method path` with the query parameters `q` and `tags`, and `body`.
fn tools(method: &str, path: &str, body: Option<&str>, required: &[&str]) -> Tools {
    let table = json!({
        "name": "A", "version": "1", "instructions": null,
        "tools": [{
            "method": method, "path": path, "query": ["q", "tags"], "body": body,
            "tool": { "name": "t", "inputSchema": { "required": required } },
        }],
    });
    Tools::read(&[&table.to_string()]).unwrap()
}

fn client() -> Client {
    let request = Request::builder().header("authorization", "Bearer x");
    Client::new(&request.body(()).unwrap().into_parts().0)
}

fn request(tools: &Tools, arguments: Value) -> Result<Request, String> {
    let Value::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    tools.get("t").unwrap().request(&client(), arguments)
}

/// A value is the text the handler reads back, and never that of another route.
#[rstest]
#[case::number("/users/{id}", json!({ "id": 42 }), "/users/%342")]
#[case::word("/users/{id}", json!({ "id": "me" }), "/users/%6De")]
#[case::boolean("/x/{on}/y", json!({ "on": true }), "/x/%74rue/y")]
#[case::escaped("/users/{id}", json!({ "id": "a b/../c?d#é" }), "/users/%61%20b%2F..%2Fc%3Fd%23%C3%A9")]
#[case::prefix("/file-{name}", json!({ "name": "a.b" }), "/file-%61.b")]
#[case::rest("/files/{*path}", json!({ "path": "a b/c//d" }), "/files/%61%20b/%63//%64")]
#[case::query("/x", json!({ "q": "a&b=c", "tags": ["x", 1, null, "y z"] }), "/x?q=a%26b%3Dc&tags=x&tags=1&tags=y%20z")]
#[case::exploded("/x", json!({ "q": { "page": 2, "sort": ["a", "b"], "none": null } }), "/x?page=2&sort=a&sort=b")]
#[case::null("/x", json!({ "q": null }), "/x")]
fn arguments_make_the_url(#[case] path: &str, #[case] arguments: Value, #[case] expected: &str) {
    let request = request(&tools("GET", path, None, &[]), arguments).unwrap();
    assert_eq!(request.uri(), expected);
    assert_eq!(request.method(), "GET");
    assert_eq!(request.headers()["authorization"], "Bearer x");
    assert!(!request.headers().contains_key(header::CONTENT_TYPE));
}

#[rstest]
#[case::json("application/json", json!({ "b": [1, "x"], "a": null }), r#"{"a":null,"b":[1,"x"]}"#)]
#[case::json_text("application/json", json!("x"), "\"x\"")]
#[case::json_null("application/json", Value::Null, "null")]
#[case::form("application/x-www-form-urlencoded", json!({ "a b": "c&d", "n": [1, 2] }), "a%20b=c%26d&n=1&n=2")]
#[case::raw_form("application/x-www-form-urlencoded", json!("a=1&b=2"), "a=1&b=2")]
#[case::text("text/plain", json!("hi \"there\""), "hi \"there\"")]
#[case::number("text/plain", json!(12), "12")]
#[tokio::test]
async fn the_body_is_sent_as_its_media_type(
    #[case] media_type: &str,
    #[case] body: Value,
    #[case] expected: &str,
) {
    let tools = tools("POST", "/x", Some(media_type), &["body"]);
    let request = request(&tools, json!({ "body": body })).unwrap();
    assert_eq!(request.method(), "POST");
    assert_eq!(request.headers()[header::CONTENT_TYPE], media_type);
    let length = expected.len().to_string();
    assert_eq!(request.headers()[header::CONTENT_LENGTH], *length);
    let sent = to_bytes(request.into_body(), LIMIT).await.unwrap();
    assert_eq!(sent, expected);
}

#[test]
fn an_optional_body_may_be_left_out() {
    let tools = tools("POST", "/x", Some("application/json"), &[]);
    let request = request(&tools, json!({})).unwrap();
    assert!(!request.headers().contains_key(header::CONTENT_LENGTH));
}

#[rstest]
#[case::missing(json!({}), "the argument `id` is missing")]
#[case::empty(json!({ "id": "" }), "the argument `id` must be a number or a text that is not empty")]
#[case::list(json!({ "id": [1] }), "the argument `id` must be a number or a text that is not empty")]
#[case::null(json!({ "id": null }), "the argument `id` must be a number or a text that is not empty")]
#[case::unknown(json!({ "id": 1, "uid": 2 }), "there is no argument `uid`")]
#[case::no_body(json!({ "id": 1, "body": {} }), "there is no argument `body`")]
fn what_makes_no_request_is_explained(#[case] arguments: Value, #[case] expected: &str) {
    for path in ["/users/{id}", "/users/{*id}"] {
        let tools = tools("GET", path, None, &["id"]);
        let error = request(&tools, arguments.clone()).unwrap_err();
        assert_eq!(error, expected);
    }
}

#[test]
fn a_url_no_server_takes_is_explained() {
    let long = "x".repeat(70_000);
    let error = request(&tools("GET", "/x", None, &[]), json!({ "q": long })).unwrap_err();
    assert_eq!(error, "the arguments make no URL: uri too long");
}

async fn result(response: impl IntoResponse) -> Value {
    serde_json::to_value(CallResult::of(response.into_response()).await).unwrap()
}

/// `(status, content type, body)` as the text the model reads, and whether it failed.
#[rstest]
#[case::json(200, "application/json", "{\"id\":1}", "{\"id\":1}", false)]
#[case::text(201, "text/plain; charset=utf-8", "é", "é", false)]
#[case::empty(204, "", "", "HTTP 204 No Content", false)]
#[case::client_error(404, "text/plain", "no user 7", "HTTP 404 Not Found\nno user 7", true)]
#[case::server_error(500, "", "", "HTTP 500 Internal Server Error", true)]
#[case::failed_image(502, "image/png", "x", "HTTP 502 Bad Gateway\nx", true)]
#[case::binary(200, "application/pdf", "\u{ff}", "2 bytes of application/pdf", false)]
#[case::stream(
    200,
    "text/event-stream",
    "data: 1\n\n",
    "HTTP 200 OK\nan event stream, which no tool call returns",
    true
)]
#[tokio::test]
async fn a_response_is_told_as_text(
    #[case] status: u16,
    #[case] media_type: &'static str,
    #[case] body: &'static str,
    #[case] text: &str,
    #[case] is_error: bool,
) {
    // Latin-1 stands for a body that is not UTF-8.
    let body = if media_type == "application/pdf" {
        b"\xff\xfe".as_slice()
    } else {
        body.as_bytes()
    };
    let status = StatusCode::from_u16(status).unwrap();
    let result = result((status, [(header::CONTENT_TYPE, media_type)], body)).await;
    let expected = json!({ "content": [{ "type": "text", "text": text }], "isError": is_error });
    assert_eq!(result, expected);
}

#[rstest]
#[case::image("image/png", "image")]
#[case::audio("audio/mpeg", "audio")]
#[tokio::test]
async fn a_medium_is_shown_as_it_is(#[case] media_type: &'static str, #[case] kind: &str) {
    let response = ([(header::CONTENT_TYPE, media_type)], b"\x89PNG".as_slice());
    let content = json!([{ "type": kind, "data": "iVBORw==", "mimeType": media_type }]);
    assert_eq!(
        result(response).await,
        json!({ "content": content, "isError": false })
    );
}

#[tokio::test]
async fn a_redirect_says_where_to() {
    let response = (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, "/orders/7")],
        "moved",
    );
    let text = "HTTP 303 See Other\n/orders/7";
    let expected = json!({ "content": [{ "type": "text", "text": text }], "isError": false });
    assert_eq!(result(response).await, expected);
}

#[tokio::test]
async fn a_response_that_breaks_off_is_a_failure() {
    let broken = futures_util::stream::iter([Ok("{\"id\":"), Err(std::io::Error::other("gone"))]);
    let result = result(Body::from_stream(broken)).await;
    let text = "HTTP 200 OK\nthe response broke off, or is over 16 MiB";
    let expected = json!({ "content": [{ "type": "text", "text": text }], "isError": true });
    assert_eq!(result, expected);
}
