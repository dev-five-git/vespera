//! WebSockets (`axum::extract::ws`, feature `ws`).
//!
//! A handler that takes a `WebSocketUpgrade` is a `GET` route documented with a `101`
//! response: what the two sides say to each other afterwards has no place in OpenAPI.

use vespera::axum::{
    extract::ws::{Message, WebSocketUpgrade},
    response::Response,
};

/// Echo every text message in upper case until the client closes the connection.
#[vespera::route(get, tags = ["events"])]
pub async fn echo(ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            let Message::Text(text) = message else {
                continue;
            };
            if socket.send(text.to_uppercase().into()).await.is_err() {
                break;
            }
        }
    })
}
