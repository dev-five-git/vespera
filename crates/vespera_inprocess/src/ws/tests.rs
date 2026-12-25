use std::sync::mpsc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::get;
use rstest::rstest;

use super::*;

/// Calls of the app, in order.
#[derive(Debug, PartialEq)]
enum Call {
    Message(Kind, Vec<u8>),
    Drained,
    Closed,
}

fn text(message: &str) -> Call {
    Call::Message(Kind::Text, message.as_bytes().to_vec())
}

/// A host that writes down what it is called with.
struct Host {
    calls: mpsc::Sender<Call>,
    answer: Flow,
}

impl WebSocketHost for Host {
    fn message(&self, kind: Kind, payload: &[u8]) -> Flow {
        let call = Call::Message(kind, payload.to_vec());
        self.calls.send(call).unwrap();
        self.answer
    }

    fn drained(&self) {
        self.calls.send(Call::Drained).unwrap();
    }

    fn closed(&self) {
        // The test may be over.
        let _ = self.calls.send(Call::Closed);
    }
}

/// Repeats texts in capitals, answers the length of anything binary, and says goodbye
/// after `bye`.
async fn echo(headers: HeaderMap, ws: WebSocketUpgrade) -> axum::response::Response {
    // Not at once: the client can leave in the meantime.
    tokio::task::yield_now().await;
    if headers.contains_key("x-refuse") {
        return (StatusCode::FORBIDDEN, "not you").into_response();
    }
    assert!(!headers.contains_key("sec-websocket-extensions"));
    let socket = ws.protocols(["chat"]).on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.recv().await {
            let answer = match message {
                Message::Text(text) if text == "bye" => Message::Close(Some(CloseFrame {
                    code: 1000,
                    reason: "see you".into(),
                })),
                Message::Text(text) => text.to_uppercase().into(),
                Message::Binary(bytes) => bytes.len().to_string().into(),
                _ => continue,
            };
            let _ = socket.send(answer).await;
        }
    });
    (AppendHeaders([("x-app", "echo")]), socket).into_response()
}

/// A wire request to an app of the name `app`, which has [`echo`] at `/ws`.
fn wire(app: &str, path: &str, extra: &str) -> Vec<u8> {
    let _ = crate::try_register_app_named(app, || Router::new().route("/ws", get(echo)));
    let header = format!(
        r#"{{"v":1,"method":"GET","path":"{path}","app":"{app}","headers":{{"sec-websocket-version":"13","sec-websocket-key":"dGhlIHNhbXBsZSBub25jZQ=="{extra}}}}}"#
    );
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// Opens a WebSocket to [`echo`] with a host that answers `answer`.
async fn open(answer: Flow) -> (String, Arc<Connection>, mpsc::Receiver<Call>) {
    let (calls, called) = mpsc::channel();
    let connection = Arc::new(Connection::default());
    let host = Host { calls, answer };
    let extra =
        r#","sec-websocket-protocol":"chat","sec-websocket-extensions":"permessage-deflate""#;
    let input = wire("ws-echo", "/ws", extra);
    let response = dispatch_websocket(input, Arc::clone(&connection), host).await;
    let head = String::from_utf8_lossy(&response[4..]).into_owned();
    (head, connection, called)
}

fn next(called: &mpsc::Receiver<Call>) -> Call {
    called.recv_timeout(Duration::from_secs(10)).unwrap()
}

fn nothing_comes(called: &mpsc::Receiver<Call>) {
    let more = called.recv_timeout(Duration::from_millis(50));
    assert_eq!(more, Err(mpsc::RecvTimeoutError::Timeout));
}

/// The response is the one of the app without what the host writes itself. A message is
/// the same one on the other side, whether it comes in parts or not.
#[tokio::test(flavor = "multi_thread")]
async fn the_host_and_the_app_talk() {
    let (head, connection, called) = open(Flow::Continue).await;
    assert_eq!(
        head,
        concat!(
            r#"{"v":1,"status":101,"headers":{"sec-websocket-protocol":"chat","#,
            r#""x-app":"echo"},"metadata":{"version":""#,
            env!("CARGO_PKG_VERSION"),
            r#""}}"#
        )
    );
    connection.resume();
    let hello = connection.message(Kind::Text, true, b"hello");
    assert_eq!(hello, Flow::Continue);
    assert_eq!(next(&called), text("HELLO"));

    connection.message(Kind::Text, false, b"once ");
    connection.message(Kind::Pong, true, b"");
    connection.message(Kind::Text, false, b"mo");
    connection.message(Kind::Text, true, b"re");
    connection.message(Kind::Binary, true, &[0; 1000]);
    assert_eq!(next(&called), text("ONCE MORE"));
    assert_eq!(next(&called), text("1000"));

    connection.message(Kind::Text, true, b"bye");
    let bye = Call::Message(Kind::Close, b"\x03\xe8see you".to_vec());
    assert_eq!(next(&called), bye);
    connection.message(Kind::Close, true, b"\x03\xe8");
    assert_eq!(next(&called), Call::Closed);
    assert_eq!(connection.message(Kind::Text, true, b"late"), Flow::Gone);
}

/// Nothing reaches the host before it resumes, nor after it said wait.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_waits_for_the_host() {
    let (_, connection, called) = open(Flow::Wait).await;
    connection.message(Kind::Text, true, b"one");
    connection.message(Kind::Text, true, b"two");
    nothing_comes(&called);
    connection.resume();
    assert_eq!(next(&called), text("ONE"));
    nothing_comes(&called);
    connection.resume();
    assert_eq!(next(&called), text("TWO"));
}

/// The host is told to wait when much is unread, and told when it is read.
#[tokio::test(flavor = "multi_thread")]
async fn the_host_waits_for_the_app() {
    let (_, connection, called) = open(Flow::Continue).await;
    connection.resume();
    let part = vec![0; RECEIVE_BUFFER_BYTES];
    for last in [false, false, true] {
        assert_eq!(connection.message(Kind::Binary, last, &part), Flow::Wait);
        assert_eq!(next(&called), Call::Drained);
    }
    let len = (3 * RECEIVE_BUFFER_BYTES).to_string();
    assert_eq!(next(&called), text(&len));
}

/// axum takes messages of 64 MiB, but no frame longer than 16. A host may have put this one
/// together from many.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_message_is_not_a_long_frame() {
    let (_, connection, called) = open(Flow::Continue).await;
    connection.resume();
    let long = vec![0; (16 << 20) + 1];
    assert_eq!(connection.message(Kind::Binary, true, &long), Flow::Wait);
    assert_eq!(next(&called), Call::Drained);
    assert_eq!(next(&called), text(&long.len().to_string()));
}

/// The app is told that the client is gone, whoever notices it: the host at any time, or
/// with a message it could not deliver.
#[rstest]
#[case::between_messages(Flow::Continue)]
#[case::with_a_message(Flow::Gone)]
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_client_ends_the_websocket(#[case] answer: Flow) {
    let (_, connection, called) = open(answer).await;
    connection.resume();
    connection.message(Kind::Text, true, b"hello");
    assert_eq!(next(&called), text("HELLO"));
    if answer != Flow::Gone {
        nothing_comes(&called);
        connection.hang_up();
    }
    assert_eq!(next(&called), Call::Closed);
}

/// The app cannot write to a client that is gone, not even when it waited for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_waits_hears_of_a_lost_client() {
    let (_, connection, called) = open(Flow::Continue).await;
    connection.message(Kind::Text, true, b"hello");
    nothing_comes(&called);
    connection.hang_up();
    assert_eq!(next(&called), Call::Closed);
}

/// The app reads in parts, and the client may be ahead of it: a host that was told to wait
/// is told once when to go on, whatever it sent meanwhile.
#[test]
fn a_host_that_waits_is_told_when_to_go_on() {
    let (calls, called) = mpsc::channel();
    let connection = Arc::new(Connection::default());
    let answer = Flow::Continue;
    let mut app = AppSide {
        host: Host { calls, answer },
        connection: Arc::clone(&connection),
        head_end: HEAD_END.len(),
        frames: frames::Reader::new(),
    };
    let mut read = |len: usize| {
        let mut bytes = vec![0; len];
        let mut into = hyper::rt::ReadBuf::new(&mut bytes);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            Pin::new(&mut app)
                .poll_read(&mut cx, into.unfilled())
                .is_ready()
        );
        into.filled().to_vec()
    };
    assert_eq!(read(1000), ASK);
    let large = vec![b'x'; RECEIVE_BUFFER_BYTES];
    assert_eq!(connection.message(Kind::Text, true, &large), Flow::Wait);
    assert_eq!(read(large.len()).len(), large.len());
    assert_eq!(connection.message(Kind::Text, true, b"one"), Flow::Wait);
    assert!(read(8).starts_with(b"x"));
    assert_eq!(connection.message(Kind::Text, true, b"two"), Flow::Wait);
    assert!(called.try_recv().is_err());
    let rest = String::from_utf8_lossy(&read(1000)).into_owned();
    assert!(rest.contains("one") && rest.ends_with("two"), "{rest:?}");
    assert_eq!(called.try_recv(), Ok(Call::Drained));
    assert_eq!(connection.message(Kind::Text, true, b""), Flow::Continue);
    assert!(called.try_recv().is_err());
}

/// What an app reads until the end, and whether it could answer.
fn last_words(ws: WebSocketUpgrade, ends: mpsc::Sender<String>) -> Response {
    ws.on_upgrade(|mut socket| async move {
        while let Some(message) = socket.recv().await {
            let answered = socket.send("still there?".into()).await.is_ok();
            let message = message.map_err(|error| error.to_string());
            ends.send(format!("{message:?} {answered}")).unwrap();
        }
        ends.send("end".to_owned()).unwrap();
    })
}

/// To the app, a client that says goodbye and leaves is not an error, one that just leaves
/// is. Neither can be sent a message.
#[rstest]
#[case::in_order(true, &["Ok(Close(None)) false", "end"])]
#[case::lost(false, &[
    "Err(\"WebSocket protocol error: Connection reset without closing handshake\") false",
    "end",
])]
#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_in_order_is_no_error(#[case] in_order: bool, #[case] read: &[&str]) {
    let (ends, ended) = mpsc::channel();
    let app = if in_order { "ws-left" } else { "ws-lost" };
    let router = Router::new().route("/ws", get(async move |ws| last_words(ws, ends)));
    crate::try_register_app_named(app, move || router.clone()).unwrap();
    let (calls, called) = mpsc::channel();
    let connection = Arc::new(Connection::default());
    let answer = Flow::Continue;
    let input = wire(app, "/ws", "");
    dispatch_websocket(input, Arc::clone(&connection), Host { calls, answer }).await;
    connection.resume();
    if in_order {
        connection.message(Kind::Close, true, b"");
    }
    connection.hang_up();
    assert_eq!(ended.iter().take(read.len()).collect::<Vec<_>>(), read);
    assert_eq!(next(&called), Call::Closed);
}

/// A client that leaves during the handshake never had a WebSocket. One that had left before
/// is like one that leaves right after.
#[rstest]
#[case::before(true, r#""status":101,"#, Some(Call::Closed))]
#[case::during(false, r#""status":500,"#, None)]
#[tokio::test(flavor = "multi_thread")]
async fn the_client_can_leave_early(
    #[case] before: bool,
    #[case] status: &str,
    #[case] call: Option<Call>,
) {
    let (calls, called) = mpsc::channel();
    let connection = Arc::new(Connection::default());
    let host = Host {
        calls,
        answer: Flow::Continue,
    };
    if before {
        connection.hang_up();
    }
    let input = wire("ws-echo", "/ws", "");
    let dispatch = dispatch_websocket(input, Arc::clone(&connection), host);
    let (response, ()) = tokio::join!(dispatch, async { connection.hang_up() });
    let response = String::from_utf8_lossy(&response[4..]).into_owned();
    assert!(response.contains(status), "{response}");
    // Until the app's end is dropped, and the host with it.
    assert_eq!(called.iter().collect::<Vec<_>>(), Vec::from_iter(call));
    assert_eq!(connection.message(Kind::Text, true, b"x"), Flow::Gone);
}

/// What hyper writes before the connection is the app's is not for the client, wherever it
/// is cut. What follows is.
#[rstest]
fn the_head_of_hyper_is_skipped(#[values(1, 2, 7, 28, usize::MAX)] size: usize) {
    let (calls, called) = mpsc::channel();
    let mut side = AppSide {
        host: Host {
            calls,
            answer: Flow::Continue,
        },
        connection: Arc::default(),
        head_end: 0,
        frames: frames::Reader::new(),
    };
    side.connection.resume();
    let mut cx = Context::from_waker(Waker::noop());
    for mut piece in b"HTTP/1.1 101 \r\nx: \r\r\n\r\n\x81\x02hi".chunks(size) {
        while !piece.is_empty() {
            let written = Pin::new(&mut side).poll_write(&mut cx, piece);
            let Poll::Ready(Ok(len @ 1..)) = written else {
                panic!("{written:?}");
            };
            piece = &piece[len..];
        }
    }
    assert!(Pin::new(&mut side).poll_shutdown(&mut cx).is_ready());
    drop(side);
    assert_eq!(
        called.iter().collect::<Vec<_>>(),
        [text("hi"), Call::Closed]
    );
}

/// Any other answer than `101` is an ordinary response, and there is no WebSocket.
#[rstest]
#[case::refused("/ws", r#","x-refuse":"1""#, 403, "not you")]
#[case::unknown_path("/nowhere", "", 404, "")]
#[case::unreadable("/ws", r#"","#, 400, "wire header JSON parse error")]
#[tokio::test]
async fn another_answer_opens_nothing(
    #[case] path: &str,
    #[case] extra: &str,
    #[case] status: u16,
    #[case] body: &str,
) {
    let (calls, called) = mpsc::channel();
    let connection = Arc::new(Connection::default());
    let host = Host {
        calls,
        answer: Flow::Continue,
    };
    let input = wire("ws-refused", path, extra);
    let response = dispatch_websocket(input, Arc::clone(&connection), host).await;
    let response = String::from_utf8_lossy(&response[4..]).into_owned();
    assert!(
        response.contains(&format!(r#""status":{status},"#)),
        "{response}"
    );
    assert!(response.contains(&format!("}}{body}")), "{response}");
    assert_eq!(connection.message(Kind::Text, true, b"x"), Flow::Gone);
    assert!(called.recv().is_err());
}

#[test]
fn only_messages_have_a_kind() {
    let kinds = (0..=16).filter_map(Kind::from_opcode);
    let opcodes: Vec<_> = kinds.map(|kind| kind as u8).collect();
    assert_eq!(opcodes, [1, 2, 8, 9, 10]);
}
