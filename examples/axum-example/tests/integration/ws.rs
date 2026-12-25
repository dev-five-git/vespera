//! WebSockets (`routes/ws.rs`), over a real connection and through the whole app.

use std::{net::SocketAddr, time::Duration};

use axum_example::create_app;
use futures_util::{SinkExt, StreamExt};
use rstest::rstest;
use serde_json::{Value, json};
use testkit::TestServer;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, protocol::CloseFrame, protocol::frame::coding::CloseCode},
};
use vespera::{Serve, axum::http::StatusCode};

async fn open(address: SocketAddr) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let (socket, response) = connect_async(format!("ws://{address}/ws")).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    socket
}

async fn received(socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) -> Message {
    let next = tokio::time::timeout(Duration::from_secs(10), socket.next());
    next.await.unwrap().unwrap().unwrap()
}

/// Text comes back in upper case, a ping is answered by axum, and a close by the
/// close the client sent. The server goes on serving.
#[tokio::test]
async fn a_websocket_talks_until_the_client_closes_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(create_app().await.serve_listener(listener));

    let mut socket = open(address).await;
    for (sent, answer) in [
        (Message::text("hello"), Message::text("HELLO")),
        (
            Message::Ping("are you there".into()),
            Message::Pong("are you there".into()),
        ),
        (Message::text("grüße"), Message::text("GRÜSSE")),
    ] {
        socket.send(sent).await.unwrap();
        assert_eq!(received(&mut socket).await, answer);
    }
    let goodbye = Message::Close(Some(CloseFrame {
        code: CloseCode::Normal,
        reason: "done".into(),
    }));
    socket.send(goodbye.clone()).await.unwrap();
    assert_eq!(received(&mut socket).await, goodbye);
    assert!(socket.next().await.is_none());

    let mut second = open(address).await;
    second.send(Message::text("again")).await.unwrap();
    assert_eq!(received(&mut second).await, Message::text("AGAIN"));
    server.abort();
}

/// An open WebSocket is no request in progress: a graceful shutdown does not wait for
/// it, and the task of the handler goes on until the runtime ends.
#[tokio::test]
async fn an_open_websocket_does_not_hold_up_a_shutdown() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let stopped = async {
        let _ = stopped.await;
    };
    let app = create_app().await;
    let server = tokio::spawn(app.serve_listener_with_graceful_shutdown(listener, stopped));

    let mut socket = open(address).await;
    stop.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), server).await;
    ended.unwrap().unwrap().unwrap();
    socket.send(Message::text("still here")).await.unwrap();
    assert_eq!(received(&mut socket).await, Message::text("STILL HERE"));
}

/// What is no handshake is refused by the extractor, and so is one that comes without
/// a connection: an in-process request has none.
#[rstest]
#[case::plain_request(&[], StatusCode::BAD_REQUEST)]
#[case::without_a_connection(
    &[
        ("connection", "upgrade"),
        ("upgrade", "websocket"),
        ("sec-websocket-version", "13"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ],
    StatusCode::UPGRADE_REQUIRED,
)]
#[tokio::test]
async fn other_requests_are_refused(#[case] headers: &[(&str, &str)], #[case] status: StatusCode) {
    let server = TestServer::new(create_app().await);
    let mut request = server.get("/ws");
    for (name, value) in headers {
        request = request.add_header(name.parse().unwrap(), value);
    }
    request.await.assert_status(status);
}

#[tokio::test]
async fn a_websocket_is_documented_as_switching_protocols() {
    let server = TestServer::new(create_app().await);
    let spec: Value = server.get("/openapi.json").await.json();
    assert_eq!(
        spec["paths"]["/ws"],
        json!({ "get": {
            "operationId": "echo",
            "summary": "Echo every text message in upper case until the client closes the connection.",
            "tags": ["events"],
            "responses": { "101": {
                "description": "Switching Protocols: the connection is a WebSocket from now on",
            } },
        } })
    );
}
