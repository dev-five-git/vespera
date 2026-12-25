//! A WebSocket route: behind Spring it is what it is on the standalone server.

use vespera::axum::{
    extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    response::Response,
};

/// Send every message back until the client leaves.
///
/// Asked for it by the text `bye`, the server leaves first; the text `panic` makes the handler panic.
#[vespera::route(get, path = "/echo", tags = ["ws"])]
pub async fn echo(ws: WebSocketUpgrade) -> Response {
    ws.protocols(["echo"]).on_upgrade(echo_all)
}

async fn echo_all(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        let answer = match message {
            Message::Text(text) if text == "bye" => Message::Close(Some(CloseFrame {
                code: 4000,
                reason: "as you wish".into(),
            })),
            Message::Text(text) if text == "panic" => panic!("asked to"),
            Message::Text(_) | Message::Binary(_) => message,
            // A ping and a goodbye of the client are answered already.
            _ => continue,
        };
        if socket.send(answer).await.is_err() {
            break;
        }
    }
}
