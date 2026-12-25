//! The routes flagged `mcp` as the tools of the MCP server at `/mcp`: those of the app
//! and of the app merged into it, called through their own extractors.

use axum_example::create_app;
use rstest::rstest;
use serde_json::{Value, json};
use testkit::TestServer;

/// The result of an MCP request, which must have one.
async fn mcp(method: &str, params: Value) -> Value {
    let server = TestServer::new(create_app().await);
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let response = server.post("/mcp").json(&message).await;
    response.assert_status_ok();
    response.json::<Value>()["result"].take()
}

/// The text a tool answers with, and whether the call failed.
async fn call(name: &str, arguments: Value) -> (String, bool) {
    let result = mcp(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
    .await;
    let text = result["content"][0]["text"].as_str().unwrap().to_owned();
    (text, result["isError"].as_bool().unwrap())
}

#[tokio::test]
async fn the_flagged_routes_are_the_tools() {
    let tools = mcp("tools/list", json!({})).await;
    insta::assert_snapshot!("mcp_tools", format!("{tools:#}"));
}

#[tokio::test]
async fn the_app_introduces_itself() {
    let welcome = mcp("initialize", json!({ "protocolVersion": "2025-11-25" })).await;
    // The title of the document, which this app leaves at its default.
    assert_eq!(welcome["serverInfo"]["name"], "API");
    assert_eq!(welcome["instructions"], "Vespera axum example API");
}

#[tokio::test]
async fn a_call_answers_what_the_route_answers() {
    let (user, failed) = call("get_user", json!({ "id": 7 })).await;
    assert!(!failed);
    let server = TestServer::new(create_app().await);
    let user: Value = user.parse().unwrap();
    assert_eq!(user, server.get("/users/7").await.json::<Value>());
}

/// The rules of the types are kept by the extractors, and the model learns which.
#[tokio::test]
async fn a_call_is_validated_like_a_request() {
    let mut body = json!({
        "username": "alice_1", "email": "alice@example.com", "age": 30, "tags": ["a"],
    });
    let (user, failed) = call("create_user", json!({ "body": body })).await;
    assert_eq!(
        (user.parse::<Value>().unwrap(), failed),
        (body.clone(), false)
    );
    body["username"] = json!("x");
    let (errors, failed) = call("create_user", json!({ "body": body })).await;
    assert!(failed);
    let (status, errors) = errors.split_once('\n').unwrap();
    assert_eq!(status, "HTTP 422 Unprocessable Entity");
    assert_eq!(
        errors.parse::<Value>().unwrap()["errors"][0]["path"],
        "username"
    );
}

#[rstest]
#[case::every_parameter(
    json!({ "name": "a b&c", "age": 3, "optional_age": 4 }),
    ("third app map query endpoint", false)
)]
#[case::not_a_number(
    json!({ "name": "a", "age": "x" }),
    ("HTTP 400 Bad Request\nFailed to deserialize query string: age: invalid digit found in string", true)
)]
#[case::missing(json!({ "name": "a" }), ("the argument `age` is missing", true))]
#[tokio::test]
async fn a_tool_of_a_merged_app_is_called(
    #[case] arguments: Value,
    #[case] expected: (&str, bool),
) {
    let (text, failed) = call("third_map_query", arguments).await;
    assert_eq!((&*text, failed), expected);
}
