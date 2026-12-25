use axum::{
    body::to_bytes,
    extract::{Path, RawQuery},
    http::{HeaderName, HeaderValue},
    middleware::{Next, from_fn},
};
use insta::assert_snapshot;
use rstest::rstest;
use tower::ServiceExt as _;

use super::*;
use crate::__router::routes;

/// The table of an app with the tools `get_user` and `echo`.
fn table() -> String {
    json!({
        "name": "Shop", "version": "2.1.0", "instructions": "Orders of a shop.",
        "tools": [
            {
                "method": "GET", "path": "/users/{id}", "query": ["fields"], "body": null,
                "tool": {
                    "name": "get_user", "description": "Get a user",
                    "inputSchema": { "type": "object", "required": ["id"] },
                },
            },
            {
                "method": "POST", "path": "/echo", "query": [], "body": "application/json",
                "tool": {
                    "name": "echo", "description": "Echo",
                    "inputSchema": { "type": "object", "required": ["body"] },
                },
            },
        ],
    })
    .to_string()
}

/// What a handler `vespera!` mounts returns.
type Reply = std::pin::Pin<Box<dyn Future<Output = Response> + Send>>;

fn get_user(Path(id): Path<String>, RawQuery(query): RawQuery) -> Response {
    match &*id {
        "locked" => StatusCode::UNAUTHORIZED.into_response(),
        "admin" => StatusCode::FORBIDDEN.into_response(),
        "scoped" => {
            let challenge = [(header::WWW_AUTHENTICATE, "Bearer scope=\"admin\"")];
            (StatusCode::FORBIDDEN, challenge).into_response()
        }
        id => format!("user {id} {}", query.unwrap_or_default()).into_response(),
    }
}

/// What the handler gets of the client.
async fn echo(request: Request) -> String {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let mut headers: Vec<String> = parts
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()))
        .collect();
    headers.sort();
    let mark = parts.extensions.get::<Mark>().map(|mark| mark.0);
    format!(
        "{}\n{mark:?}\n{}",
        headers.join("\n"),
        String::from_utf8_lossy(&body)
    )
}

#[derive(Clone)]
struct Mark(u8);

fn router() -> Router {
    let ready = |response| -> Reply { Box::pin(std::future::ready(response)) };
    routes()
        .get("/users/{id}", move |path, query| {
            ready(get_user(path, query))
        })
        .get("/users/me", move || ready("not a tool".into_response()))
        .post("/echo", |request| -> Reply {
            Box::pin(async { echo(request).await.into_response() })
        })
        .mcp(&[&table()])
        .into_router()
}

fn message(headers: &[(&str, &str)], body: &str) -> Request {
    let mut request = Request::post("/mcp")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let json = [("content-type", "application/json")];
    for (name, value) in json.iter().chain(headers) {
        let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
        request
            .headers_mut()
            .insert(name, HeaderValue::from_str(value).unwrap());
    }
    request
}

/// `status`, the headers a client acts on, and the body.
async fn answer(app: Router, request: Request) -> String {
    let response = app.oneshot(request).await.unwrap();
    let mut told = response.status().to_string();
    for name in ["content-type", "www-authenticate", "allow"] {
        if let Some(value) = response.headers().get(name) {
            told = format!("{told}\n{name}: {}", value.to_str().unwrap());
        }
    }
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    format!("{told}\n{}", String::from_utf8_lossy(&body))
        .trim_end()
        .to_owned()
}

/// A request of the handshake revisions.
fn legacy(method: &str, params: &Value) -> Request {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    message(&[], &body.to_string())
}

/// A request of the current revision, with the headers it needs.
fn modern(method: &str, mut params: Value) -> Request {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let name = params["name"].as_str().unwrap_or_default().to_owned();
    let body = json!({ "jsonrpc": "2.0", "id": "a", "method": method, "params": params });
    let mut headers = vec![("mcp-protocol-version", MODERN), ("mcp-method", method)];
    if !name.is_empty() {
        headers.push(("mcp-name", &name));
    }
    message(&headers, &body.to_string())
}

fn call(id: &str) -> Request {
    legacy(
        "tools/call",
        &json!({ "name": "get_user", "arguments": { "id": id } }),
    )
}

#[rstest]
#[case("initialize", legacy("initialize", &json!({ "protocolVersion": "2025-06-18" })))]
#[case("initialize_unknown", legacy("initialize", &json!({ "protocolVersion": "2024-11-05" })))]
#[case("ping", legacy("ping", &json!({})))]
#[case("list", legacy("tools/list", &json!({})))]
#[case("call", call("7"))]
#[case("call_with_no_arguments", legacy("tools/call", &json!({ "name": "get_user" })))]
#[case("call_of_an_unknown_tool", legacy("tools/call", &json!({ "name": "get" })))]
#[case("call_without_a_name", legacy("tools/call", &json!({})))]
#[case("call_with_a_list", legacy("tools/call", &json!({ "name": "get_user", "arguments": [] })))]
#[case("unknown_method", legacy("server/discover", &json!({})))]
#[case("modern_discover", modern("server/discover", json!({})))]
#[case("modern_list", modern("tools/list", json!({})))]
#[case("modern_call", modern("tools/call", json!({ "name": "get_user", "arguments": { "id": 7 } })))]
#[case("modern_unknown_method", modern("ping", json!({})))]
#[tokio::test]
async fn a_method_is_answered_by_the_rules_of_its_revision(
    #[case] name: &str,
    #[case] request: Request,
) {
    let answer = answer(mcp(router(), "/mcp"), request).await;
    assert_snapshot!(format!("answer_{name}"), answer);
}

/// The value of another route's literal segment is a value all the same: only the flagged
/// route is a tool.
#[tokio::test]
async fn a_call_reaches_its_own_route() {
    let answer = answer(mcp(router(), "/mcp"), call("me")).await;
    assert!(answer.contains("user me"), "{answer}");
}

/// The handler reads the client's own headers and extensions, and those of the call.
#[tokio::test]
async fn a_call_is_a_request_of_the_client() {
    let body = json!({ "name": "echo", "arguments": { "body": { "a": 1 } } });
    let mut request = legacy("tools/call", &body);
    for (name, value) in [
        ("accept", "application/json, text/event-stream"),
        ("accept-encoding", "gzip"),
        ("accept-language", "ko"),
        ("authorization", "Bearer x"),
        ("content-length", "999"),
        ("host", "shop.example"),
        ("if-none-match", "\"x\""),
        ("mcp-session-id", "s"),
        ("sec-fetch-site", "none"),
        ("x-forwarded-for", "192.0.2.1"),
    ] {
        request
            .headers_mut()
            .append(name, HeaderValue::from_static(value));
    }
    request
        .headers_mut()
        .append("cookie", HeaderValue::from_static("a=1"));
    request
        .headers_mut()
        .append("cookie", HeaderValue::from_static("b=2"));
    request.extensions_mut().insert(Mark(7));
    let answer = answer(mcp(router(), "/mcp"), request).await;
    let answer: Value = serde_json::from_str(answer.lines().last().unwrap()).unwrap();
    assert_snapshot!(answer["result"]["content"][0]["text"].as_str().unwrap(), @r#"
    accept-language: ko
    accept: application/json, text/plain;q=0.9, */*;q=0.8
    authorization: Bearer x
    content-length: 7
    content-type: application/json
    cookie: a=1
    cookie: b=2
    host: shop.example
    x-forwarded-for: 192.0.2.1
    Some(7)
    {"a":1}
    "#);
}

/// What the HTTP client has to do is its answer; any other refusal is the model's.
#[rstest]
#[case::no_token("locked", "401 Unauthorized")]
#[case::no_scope("scoped", "403 Forbidden\nwww-authenticate: Bearer scope=\"admin\"")]
#[case::not_allowed("admin", concat!(
    "200 OK\ncontent-type: application/json\n",
    r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"HTTP 403 Forbidden"}],"isError":true}}"#
))]
#[tokio::test]
async fn a_client_is_asked_to_sign_in(#[case] id: &str, #[case] expected: &str) {
    assert_eq!(answer(mcp(router(), "/mcp"), call(id)).await, expected);
}

#[rstest]
#[case("no_json", message(&[], "{"))]
#[case("batch", message(&[], "[]"))]
#[case("no_version", message(&[], r#"{"id":1,"method":"ping"}"#))]
#[case("no_method", message(&[], r#"{"jsonrpc":"2.0","id":1,"result":{}}"#))]
#[case("null_id", message(&[], r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#))]
#[case("params_list", message(&[], r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":[]}"#))]
#[case("content_type", message(&[("content-type", "text/plain")], "{}"))]
#[case("origin", message(&[("origin", "https://evil.example")], "{}"))]
#[case("unknown_version", message(
    &[("mcp-protocol-version", "2024-11-05")], r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
))]
#[case("modern_without_meta", message(
    &[("mcp-protocol-version", MODERN)], r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
))]
#[tokio::test]
async fn a_message_nobody_can_answer_is_refused(#[case] name: &str, #[case] request: Request) {
    let answer = answer(mcp(router(), "/mcp"), request).await;
    assert_snapshot!(format!("refused_{name}"), answer);
}

/// The current revision repeats in headers what a proxy may route by.
#[rstest]
#[case("version_missing", "mcp-protocol-version", None)]
#[case("version_differs", "mcp-protocol-version", Some("2025-11-25"))]
#[case("method_missing", "mcp-method", None)]
#[case("method_differs", "mcp-method", Some("tools/list"))]
#[case("name_missing", "mcp-name", None)]
#[case("name_differs", "mcp-name", Some("=?base64?ZWNobw==?="))]
#[tokio::test]
async fn a_header_that_contradicts_the_body_is_refused(
    #[case] name: &str,
    #[case] header: &'static str,
    #[case] value: Option<&'static str>,
) {
    let mut request = modern(
        "tools/call",
        json!({ "name": "get_user", "arguments": { "id": 7 } }),
    );
    request.headers_mut().remove(header);
    if let Some(value) = value {
        request
            .headers_mut()
            .insert(header, HeaderValue::from_static(value));
    }
    let answer = answer(mcp(router(), "/mcp"), request).await;
    assert_snapshot!(format!("header_{name}"), answer);
}

#[tokio::test]
async fn an_encoded_name_is_read() {
    let mut request = modern(
        "tools/call",
        json!({ "name": "get_user", "arguments": { "id": 7 } }),
    );
    let name = HeaderValue::from_static("=?base64?Z2V0X3VzZXI=?=");
    request.headers_mut().insert("mcp-name", name);
    let answer = answer(mcp(router(), "/mcp"), request).await;
    assert!(
        answer.starts_with("200 OK") && answer.contains("user 7"),
        "{answer}"
    );
}

#[rstest]
#[case("version", json!({ "io.modelcontextprotocol/protocolVersion": "2027-01-01" }))]
#[case("capabilities", json!({ "io.modelcontextprotocol/protocolVersion": MODERN }))]
#[tokio::test]
async fn a_current_request_describes_itself(#[case] name: &str, #[case] meta: Value) {
    let version = meta["io.modelcontextprotocol/protocolVersion"]
        .as_str()
        .unwrap();
    let headers = [
        ("mcp-protocol-version", version),
        ("mcp-method", "tools/list"),
    ];
    let params = json!({ "_meta": meta });
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": params });
    let answer = answer(mcp(router(), "/mcp"), message(&headers, &body.to_string())).await;
    assert_snapshot!(format!("meta_{name}"), answer);
}

#[tokio::test]
async fn a_notification_gets_no_answer() {
    let body = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let request = message(&[("mcp-protocol-version", "2025-11-25")], body);
    assert_eq!(answer(mcp(router(), "/mcp"), request).await, "202 Accepted");
}

#[tokio::test]
async fn only_post_is_served() {
    let request = Request::get("/mcp").body(Body::empty()).unwrap();
    let answer = answer(mcp(router(), String::from("/mcp")), request).await;
    assert_eq!(answer, "405 Method Not Allowed\nallow: POST");
}

#[tokio::test]
async fn an_allowed_page_may_use_the_endpoint() {
    let config = McpConfig::new("/mcp").allow_origin("https://app.example");
    let mut request = call("7");
    let origin = HeaderValue::from_static("https://app.example");
    request.headers_mut().insert(header::ORIGIN, origin);
    let answer = answer(mcp(router(), config), request).await;
    assert!(answer.contains("user 7"), "{answer}");
}

/// The layers of the app decide who learns of its tools, and for which client.
#[tokio::test]
async fn a_layer_guards_the_tools() {
    async fn auth(request: Request, next: Next) -> Response {
        if request
            .headers()
            .get("authorization")
            .is_some_and(|token| token == "Bearer x")
        {
            return next.run(request).await;
        }
        let challenge = [(header::WWW_AUTHENTICATE, "Bearer")];
        (StatusCode::UNAUTHORIZED, challenge, "sign in").into_response()
    }
    let app = mcp(router().layer(from_fn(auth)), "/mcp");
    let refused = answer(app.clone(), legacy("tools/list", &json!({}))).await;
    assert_eq!(
        refused,
        "401 Unauthorized\ncontent-type: text/plain; charset=utf-8\nwww-authenticate: Bearer\nsign in"
    );
    let mut request = call("7");
    let token = HeaderValue::from_static("Bearer x");
    request.headers_mut().insert(header::AUTHORIZATION, token);
    let answered = answer(app, request).await;
    assert!(answered.contains("user 7"), "{answered}");
}

/// A layer that fails after the route has answered is what the client hears.
#[tokio::test]
async fn a_late_failure_of_a_layer_is_the_answer() {
    async fn late(request: Request, next: Next) -> StatusCode {
        next.run(request).await;
        StatusCode::SERVICE_UNAVAILABLE
    }
    let app = mcp(router().layer(from_fn(late)), "/mcp");
    let answer = answer(app, legacy("tools/list", &json!({}))).await;
    assert_eq!(answer, "503 Service Unavailable");
}

/// The endpoint inside another router: its app is not nested, and says so.
#[tokio::test]
async fn an_endpoint_can_be_nested() {
    let app = Router::new().nest("/v1", mcp(router(), "/mcp"));
    let mut request = call("7");
    *request.uri_mut() = Uri::from_static("/v1/mcp");
    let answer = answer(app, request).await;
    assert!(answer.contains("user 7"), "{answer}");
}

/// axum would take the path of the endpoint for one the app is nested under.
#[cfg(all(feature = "matched-path", feature = "original-uri"))]
#[tokio::test]
async fn a_call_is_routed_from_the_start() {
    use axum::extract::{MatchedPath, OriginalUri};

    async fn paths(
        path: MatchedPath,
        OriginalUri(uri): OriginalUri,
        request: Request,
        next: Next,
    ) -> Response {
        if path.as_str() == TOOLS_PATH {
            return next.run(request).await;
        }
        format!("{} {uri}", path.as_str()).into_response()
    }
    let app = mcp(router().layer(from_fn(paths)), "/mcp");
    for (path, app) in [
        ("/mcp", app.clone()),
        ("/v1/mcp", Router::new().nest("/v1", app)),
    ] {
        let mut request = call("7");
        *request.uri_mut() = Uri::from_static(path);
        let answer = answer(app, request).await;
        assert!(
            answer.contains(r#""text":"/users/{id} /users/%37""#),
            "{answer}"
        );
    }
}

#[rstest]
#[case::not_found(Router::new())]
#[case::a_page_for_every_path(Router::new().fallback(|| async { "<html>" }))]
#[case::other_methods(Router::new().route(TOOLS_PATH, post(|| async {})))]
#[tokio::test]
async fn an_app_without_tools_is_told(#[case] app: Router) {
    let answer = answer(mcp(app, "/mcp"), legacy("tools/list", &json!({}))).await;
    assert!(
        answer.starts_with("500 Internal Server Error")
            && answer.contains(r#""code":-32603,"message":"this app has no MCP tools"#),
        "{answer}"
    );
}

#[tokio::test]
async fn nobody_else_gets_the_tools() {
    let request = Request::get(TOOLS_PATH).body(Body::empty()).unwrap();
    assert_eq!(answer(router(), request).await, "404 Not Found");
    let request = Request::get(TOOLS_PATH).body(Body::empty()).unwrap();
    let untooled: Router = routes().mcp(&[""]).into_router();
    assert_eq!(answer(untooled, request).await, "404 Not Found");
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let request = message(&[], &" ".repeat(2 * 1024 * 1024 + 1));
    let answer = answer(mcp(router(), "/mcp"), request).await;
    assert!(answer.starts_with("413 Payload Too Large"), "{answer}");
}

#[test]
#[should_panic(expected = "the path of an MCP endpoint has no parameters: `/{tenant}/mcp`")]
fn a_path_with_a_parameter_is_refused() {
    let _ = mcp(Router::new(), "/{tenant}/mcp");
}
