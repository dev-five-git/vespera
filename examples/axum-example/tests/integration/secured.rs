//! Security schemes + operation metadata (`routes/secured.rs`), server-sent
//! events (`routes/events.rs`) and `Serve::serve_listener_with_graceful_shutdown`.

use std::io::{Read, Write};

use axum_example::create_app;
use rstest::rstest;
use serde_json::{Value, json};
use testkit::TestServer;
use vespera::{
    Serve,
    axum::http::{
        HeaderName, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
};

async fn spec() -> Value {
    TestServer::new(create_app().await)
        .get("/openapi.json")
        .await
        .json()
}

#[rstest]
#[case::valid("Bearer demo-token", StatusCode::OK)]
#[case::wrong_token("Bearer nope", StatusCode::UNAUTHORIZED)]
#[case::not_bearer("Basic demo-token", StatusCode::UNAUTHORIZED)]
// The auth-scheme name is case-insensitive (RFC 9110 section 11.1).
#[case::lowercase_scheme("bearer demo-token", StatusCode::OK)]
#[case::uppercase_scheme("BEARER demo-token", StatusCode::OK)]
// The separator is one or more SP (RFC 9110 section 11.2).
#[case::two_spaces("Bearer  demo-token", StatusCode::OK)]
#[case::three_spaces_wrong_token("Bearer   nope", StatusCode::UNAUTHORIZED)]
#[tokio::test]
async fn bearer_route_checks_the_token(#[case] authorization: &str, #[case] status: StatusCode) {
    let server = TestServer::new(create_app().await);
    let response = server
        .get("/secured/me")
        .add_header(AUTHORIZATION, authorization)
        .await;
    response.assert_status(status);
    if status == StatusCode::OK {
        assert_eq!(response.json::<Value>(), json!({"id": 1, "name": "demo"}));
    } else {
        // RFC 9110 15.5.2: a 401 MUST carry a challenge.
        assert_eq!(response.headers()[WWW_AUTHENTICATE], "Bearer");
    }
}

#[rstest]
#[case::scoped(Some("Bearer read-users-token"), StatusCode::OK, None)]
#[case::missing_scope(
    Some("Bearer demo-token"),
    StatusCode::FORBIDDEN,
    Some(r#"Bearer error="insufficient_scope", scope="read:users""#)
)]
#[case::anonymous(None, StatusCode::UNAUTHORIZED, Some("Bearer"))]
#[tokio::test]
async fn scoped_route_checks_the_scope(
    #[case] authorization: Option<&str>,
    #[case] status: StatusCode,
    #[case] challenge: Option<&str>,
) {
    let server = TestServer::new(create_app().await);
    let mut request = server.get("/secured/directory");
    if let Some(authorization) = authorization {
        request = request.add_header(AUTHORIZATION, authorization);
    }
    let response = request.await;
    response.assert_status(status);
    assert_eq!(
        response
            .headers()
            .get(WWW_AUTHENTICATE)
            .map(|value| value.to_str().unwrap()),
        challenge
    );
    if status == StatusCode::OK {
        assert_eq!(response.json::<Value>(), json!(["alice", "bob"]));
    }
}

#[tokio::test]
async fn api_key_route_checks_the_header() {
    let server = TestServer::new(create_app().await);
    let anonymous = server.get("/secured/reports").await;
    anonymous.assert_status(StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.headers()[WWW_AUTHENTICATE], "ApiKey");
    let response = server
        .get("/secured/reports")
        .add_header(HeaderName::from_static("x-api-key"), "demo-key")
        .await;
    response.assert_status_ok();
    assert_eq!(response.json::<Value>(), json!(["2026-q1", "2026-q2"]));
    server.get("/secured/public").await.assert_text("public");
}

#[tokio::test]
async fn spec_documents_security_and_operation_metadata() {
    let spec = spec().await;
    assert_eq!(
        spec["components"]["securitySchemes"],
        json!({
            "apiKey": {"type": "apiKey", "name": "X-API-Key", "in": "header"},
            "bearerAuth": {"type": "http", "scheme": "bearer", "bearerFormat": "JWT"},
            "oauth2": {
                "type": "oauth2",
                "description": "Demo authorization server",
                "flows": {
                    "clientCredentials": {
                        "tokenUrl": "https://auth.example.com/token",
                        "scopes": {"read:users": "Read the user directory"}
                    },
                    "authorizationCode": {
                        "authorizationUrl": "https://auth.example.com/authorize",
                        "tokenUrl": "https://auth.example.com/token",
                        "scopes": {
                            "read:users": "Read the user directory",
                            "write:users": "Modify users"
                        }
                    }
                }
            },
            "oidc": {
                "type": "openIdConnect",
                "openIdConnectUrl": "https://auth.example.com/.well-known/openid-configuration"
            }
        })
    );

    // Scoped requirements: one alternative per tuple, scopes kept in order.
    assert_eq!(
        spec["paths"]["/secured/directory"]["get"]["security"],
        json!([{"oauth2": ["read:users"]}, {"oidc": ["openid", "read:users"]}])
    );

    let me = &spec["paths"]["/secured/me"]["get"];
    assert_eq!(me["security"], json!([{"bearerAuth": []}]));
    assert_eq!(me["operationId"], "getCurrentUser");
    assert_eq!(me["summary"], "Current user");
    assert_eq!(
        me["responses"]["200"]["content"]["application/json"]["example"],
        json!({"id": 1, "name": "demo"})
    );
    assert!(me["responses"]["401"].is_object());

    let reports = &spec["paths"]["/secured/reports"]["get"];
    assert_eq!(reports["security"], json!([{"apiKey": []}]));
    assert_eq!(reports["deprecated"], true);

    // `security = []` is kept as an explicit empty requirement list.
    assert_eq!(
        spec["paths"]["/secured/public"]["get"]["security"],
        json!([])
    );

    let tags = spec["tags"].as_array().unwrap();
    assert!(
        tags.contains(&json!({"name": "secured", "description": "Security-scheme demo routes"}))
    );
}

#[tokio::test]
async fn sse_route_streams_events() {
    let server = TestServer::new(create_app().await);
    let response = server.get("/events").await;
    response.assert_status_ok();
    assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");
    assert_eq!(
        response.text(),
        "event: tick\ndata: tick-0\n\nevent: tick\ndata: tick-1\n\nevent: tick\ndata: tick-2\n\n"
    );

    let spec = spec().await;
    assert_eq!(
        spec["paths"]["/events"]["get"]["responses"]["200"]["content"],
        json!({"text/event-stream": {"schema": {"type": "string"}}})
    );
}

/// `serve_listener_with_graceful_shutdown` keeps serving until the signal
/// resolves, then returns `Ok`. The server is proven to be serving (one real
/// request answered `200`, and still running) before the stop is sent, so an
/// early return cannot pass (R52-MR7-L1). The `addr` variant is covered by
/// `crates/vespera/tests/serve_extension.rs`.
#[tokio::test]
async fn serve_with_graceful_shutdown_stops_on_signal() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(create_app().await.serve_listener_with_graceful_shutdown(
        listener,
        async {
            let _ = stopped.await;
        },
    ));
    let response = tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .write_all(
                b"GET /openapi.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    })
    .await
    .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        !server.is_finished(),
        "the server stopped before the signal"
    );

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}
