//! The event of `src/mcp_events.rs`, from the subscription of a client to its webhook.

use axum_example::create_app;
use serde_json::{Value, json};
use testkit::TestServer;
use tokio::{net::TcpListener, sync::mpsc};
use vespera::axum::{
    Json, Router,
    http::{StatusCode, header::AUTHORIZATION},
    routing::post,
};

fn message(method: &str, params: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

fn wish(url: &str) -> Value {
    json!({
        "name": "user.created",
        "arguments": { "nameStartsWith": "A" },
        "delivery": {
            "mode": "webhook", "url": url, "secret": "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        },
    })
}

#[tokio::test]
async fn the_event_is_listed_with_its_schemas() {
    let server = TestServer::new(create_app().await);
    let list = message("events/list", &json!({}));
    let list = server.post("/mcp").json(&list).await.json::<Value>();
    insta::assert_snapshot!("mcp_events", format!("{:#}", list["result"]));
}

/// The `401` of the app is the answer, so that the client can sign in.
#[tokio::test]
async fn a_subscriber_has_to_sign_in() {
    let server = TestServer::new(create_app().await);
    let subscribe = message("events/subscribe", &wish("https://hooks.example.com/"));
    let response = server.post("/mcp").json(&subscribe).await;
    response.assert_status(StatusCode::UNAUTHORIZED);
}

/// Only a debug build sends webhooks to this machine.
#[cfg(debug_assertions)]
#[tokio::test]
async fn a_client_is_told_of_a_new_user() {
    let (tell, mut got) = mpsc::unbounded_channel();
    let receive = async move |Json(body): Json<Value>| {
        let answer = json!({ "challenge": body["challenge"] });
        tell.send(body).unwrap();
        Json(answer)
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let receiver = Router::new().route("/", post(receive));
    tokio::spawn(async { vespera::axum::serve(listener, receiver).await });

    let server = TestServer::new(create_app().await);
    let granted = server
        .post("/mcp")
        .add_header(AUTHORIZATION, "Bearer demo-token")
        .json(&message("events/subscribe", &wish(&url)))
        .await
        .json::<Value>();
    assert!(granted["result"]["id"].is_string(), "{granted}");
    assert_eq!(got.recv().await.unwrap()["type"], "verification");
    for name in ["Bob", "Alice"] {
        let user = json!({ "name": name, "email": "a@example.com" });
        server.post("/users").json(&user).await.assert_status_ok();
    }
    let told = got.recv().await.unwrap();
    assert_eq!(told["name"], "user.created");
    assert_eq!(told["data"], json!({ "userId": 100, "name": "Alice" }));
}
