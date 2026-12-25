//! The natives of `WebSocketTunnel` (a child of `protocol_tests`): what passes through
//! them, the JNI calls of one message, and every one of those that can fail failing.

use std::sync::mpsc;

use axum::extract::ws::{Message, WebSocketUpgrade};

use super::*;

const TALK: &str = "talk";

/// Longer than what waits for an app before the client has to.
const LARGE: usize = 64 * 1024;

/// Greets, and sends everything back.
fn router() -> vespera_inprocess::Router {
    let talk = async |ws: WebSocketUpgrade| {
        ws.on_upgrade(async |mut socket| {
            let mut answer = Some(Message::from("hello"));
            while let Some(message) = answer {
                if socket.send(message).await.is_err() {
                    break;
                }
                answer = socket.recv().await.and_then(Result::ok);
            }
        })
    };
    vespera_inprocess::Router::new().route("/ws", get(talk))
}

fn in_talking_child(test: &str) -> bool {
    let child = in_child(&format!("websockets::{test}"));
    if child {
        vespera_inprocess::register_app_named(TALK, router);
    }
    child
}

/// `WebSocketTunnel`: tells what it is called with.
struct Tunnel {
    calls: mpsc::Sender<String>,
    /// What `message` returns or throws.
    answer: Mutex<Result<jint, &'static str>>,
}

impl JavaObject for Tunnel {
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        let call = match method {
            "message(I[B)Z" => {
                let payload = args.bytes(1);
                let shown = String::from_utf8_lossy(&payload[..payload.len().min(9)]).into_owned();
                format!("{} {shown}", args.int(0))
            }
            "drained()V" | "closed()V" => method.to_owned(),
            other => panic!("unexpected {other}"),
        };
        // A test that failed listens no more.
        let _ = self.calls.send(call);
        *self.answer.lock().unwrap()
    }
}

/// A WebSocket that was asked for.
struct Asked {
    id: jlong,
    tunnel: Arc<Tunnel>,
    called: mpsc::Receiver<String>,
    future: Arc<Sink>,
    /// The IDs of the tunnel and the future.
    objects: [usize; 2],
    thrown: Option<String>,
}

fn ask(id: jlong) -> Asked {
    let native = symbol!(super::super::ws::Java_com_devfive_vespera_bridge_WebSocketTunnel_open0
        as (jobject, jbyteArray, jobject, jlong) -> jlong);
    let headers = r#""sec-websocket-key":"dGhlIHNhbXBsZSBub25jZQ==","sec-websocket-version":"13""#;
    let request = wire_to(TALK, "GET", "/ws", headers);
    let (calls, called) = mpsc::channel();
    let answer = Mutex::new(Ok(1));
    let tunnel = Arc::new(Tunnel { calls, answer });
    let future = Arc::new(Sink::default());
    let (objects, thrown) = jvm::native_call(|env| {
        let array = jvm::local_bytes(env, &request);
        let (this, tunnel_id) = jvm::local(env, &tunnel);
        let (completable, future_id) = jvm::local(env, &future);
        native(env, ptr::null_mut(), completable, array, this, id);
        [tunnel_id, future_id]
    });
    Asked {
        id,
        tunnel,
        called,
        future,
        objects,
        thrown,
    }
}

impl Asked {
    fn status(&self) -> u16 {
        wait_until("an answer", || !self.future.bytes().is_empty());
        decode(&self.future.bytes()).0
    }

    /// The next thing Java is called with.
    fn hears(&self) -> String {
        let call = self.called.recv_timeout(Duration::from_secs(20));
        call.expect("a call")
    }

    /// `message0` with `payload`, of which Java says that `len` bytes count.
    fn message_of(&self, kind: jint, payload: Option<&[u8]>, len: jint) -> jint {
        let native = symbol!(super::super::ws::Java_com_devfive_vespera_bridge_WebSocketTunnel_message0
            as (jlong, jint, jni::sys::jboolean, jbyteArray, jint) -> jint);
        let call = jvm::native_call(|env| {
            let array = payload.map_or(ptr::null_mut(), |bytes| jvm::local_bytes(env, bytes));
            native(env, ptr::null_mut(), self.id, kind, true, array, len)
        });
        assert_eq!(call.1, None);
        call.0
    }

    fn message(&self, kind: jint, payload: &[u8]) -> jint {
        self.message_of(kind, Some(payload), jint::try_from(payload.len()).unwrap())
    }

    fn resume(&self) {
        let native = symbol!(
            super::super::ws::Java_com_devfive_vespera_bridge_WebSocketTunnel_resume0 as (jlong)
        );
        jvm::native_call(|env| native(env, ptr::null_mut(), self.id));
    }

    fn hang_up(&self) {
        let native = symbol!(
            super::super::ws::Java_com_devfive_vespera_bridge_WebSocketTunnel_hangUp0 as (jlong)
        );
        jvm::native_call(|env| native(env, ptr::null_mut(), self.id));
    }

    /// Rust knows nothing of it any more, and holds nothing of Java's.
    fn is_forgotten(&self) {
        for object in self.objects {
            wait_until("it is released", || jvm::pinned(object) == 0);
        }
        assert_eq!(self.message(1, b""), 2);
        self.resume();
        self.hang_up();
        assert_eq!(self.called.try_recv().ok(), None);
    }
}

#[test]
fn messages_pass_through_the_tunnel() {
    if !in_talking_child("messages_pass_through_the_tunnel") {
        return;
    }
    let ws = ask(7);
    assert_eq!((ws.status(), ws.thrown.as_deref()), (101, None));
    assert_eq!(ws.message(1, b"early"), 0);
    // Not before the client is there.
    assert_eq!(ws.called.try_recv().ok(), None);
    ws.resume();
    assert_eq!(ws.hears(), "1 hello");
    assert_eq!(ws.hears(), "1 early");
    assert_eq!(ws.message_of(2, Some(b"only this"), 4), 0);
    assert_eq!(ws.hears(), "2 only");
    assert_eq!(ws.message_of(1, Some(b"all"), 100), 0);
    assert_eq!(ws.hears(), "1 all");
    assert_eq!(ws.message_of(1, Some(b"none"), -1), 0);
    assert_eq!(ws.hears(), "1 ");
    // Not a message.
    for (kind, payload) in [
        (1, None),
        (0, Some(&b"x"[..])),
        (-1, Some(b"x")),
        (300, Some(b"x")),
    ] {
        assert_eq!(ws.message_of(kind, payload, 1), 2);
    }
    assert_eq!(ws.message(2, &vec![b'x'; LARGE]), 1);
    assert_eq!(ws.hears(), "drained()V");
    assert_eq!(ws.hears(), "2 xxxxxxxxx");
    ws.hang_up();
    assert_eq!(ws.hears(), "closed()V");
    ws.is_forgotten();
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

#[test]
fn a_client_takes_one_message_at_a_time_or_is_gone() {
    if !in_talking_child("a_client_takes_one_message_at_a_time_or_is_gone") {
        return;
    }
    let ws = ask(1);
    assert_eq!(ws.status(), 101);
    *ws.tunnel.answer.lock().unwrap() = Ok(0);
    ws.resume();
    assert_eq!(ws.hears(), "1 hello");
    assert_eq!(ws.message(1, b"next"), 0);
    let early = ws.called.recv_timeout(Duration::from_millis(50));
    assert_eq!(early.ok(), None);
    // What it throws is not the app's error, and nothing is sent after it.
    *ws.tunnel.answer.lock().unwrap() = Err("java/lang/IllegalStateException");
    ws.resume();
    assert_eq!(ws.hears(), "1 next");
    ws.message(1, b"last");
    assert_eq!(ws.hears(), "closed()V");
    ws.is_forgotten();
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// The app of an open WebSocket never ends by itself, so it is not waited for.
#[test]
fn a_shutdown_closes_the_websocket() {
    if !in_talking_child("a_shutdown_closes_the_websocket") {
        return;
    }
    let ws = ask(1);
    ws.resume();
    assert_eq!(ws.hears(), "1 hello");
    let started = Instant::now();
    assert!(races::shutdown(20_000));
    assert_eq!(ws.hears(), "closed()V");
    ws.is_forgotten();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(ask(2).status(), 503);
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// From the request to the last thing Java is told, with a number of messages both ways.
const BUDGETS: [(usize, &str); 2] = [
    (
        0,
        "CallBooleanMethodA*2 CallVoidMethodA*1 DeleteGlobalRef*2 DeleteLocalRef*5 \
         ExceptionCheck*6 GetArrayLength*2 GetByteArrayRegion*1 GetEnv*4 GetMethodID*3 \
         GetObjectClass*3 NewByteArray*2 NewGlobalRef*2 SetByteArrayRegion*2",
    ),
    (
        10,
        "CallBooleanMethodA*12 CallVoidMethodA*1 DeleteGlobalRef*2 DeleteLocalRef*15 \
         ExceptionCheck*26 GetArrayLength*12 GetByteArrayRegion*11 GetEnv*14 GetMethodID*3 \
         GetObjectClass*3 NewByteArray*12 NewGlobalRef*2 SetByteArrayRegion*12",
    ),
];

#[test]
#[cfg_attr(not(debug_assertions), ignore = "BUDGETS are those of a debug build")]
fn a_websocket_makes_exactly_these_jni_calls() {
    if !in_talking_child("a_websocket_makes_exactly_these_jni_calls") {
        return;
    }
    let talk = |messages: usize| {
        let ws = ask(1);
        ws.resume();
        assert_eq!(ws.hears(), "1 hello");
        for _ in 0..messages {
            ws.message(1, b"hi");
            assert_eq!(ws.hears(), "1 hi");
        }
        ws.hang_up();
        assert_eq!(ws.hears(), "closed()V");
        ws.is_forgotten();
    };
    talk(0);
    let budgets = BUDGETS.map(|(messages, _)| {
        let calls = jvm::calls_during(|| talk(messages));
        // How many workers were not attached before is up to Tokio.
        let calls = calls.split(' ').filter(|call| !call.starts_with("Attach"));
        (messages, calls.collect::<Vec<_>>().join(" "))
    });
    assert_eq!(
        budgets.each_ref().map(|(n, calls)| (*n, calls.as_str())),
        BUDGETS
    );
}

/// A JVM without memory: an answer for the client, and nothing that stays.
#[test]
fn every_jni_failure_ends_the_websocket() {
    if !in_talking_child("every_jni_failure_ends_the_websocket") {
        return;
    }
    // The JVM is asked for once. The array is one that this thread has to be attached for.
    let ws = ask(1);
    ws.resume();
    assert_eq!(ws.hears(), "1 hello");
    ws.hang_up();
    assert_eq!(ws.hears(), "closed()V");
    ws.is_forgotten();
    // Before the app is asked. What follows is the way of every answer to a future.
    let failed = [0, 1, 2, 3, 4].map(|n| {
        jvm::fail_nth(n, 0);
        let ws = ask(1);
        let call = jvm::take_fault().expect("a call that failed");
        assert_eq!((ws.status(), ws.thrown.as_deref()), (500, None), "{call}");
        ws.is_forgotten();
        call
    });
    let lookup = "GetMethodID";
    assert_eq!(
        failed,
        ["NewGlobalRef", lookup, lookup, lookup, "NewGlobalRef"]
    );
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// Java has no memory for a message of the app.
#[test]
fn a_message_that_cannot_be_sent_is_the_last_one() {
    if !in_talking_child("a_message_that_cannot_be_sent_is_the_last_one") {
        return;
    }
    // Whether the worker has to be attached first is up to Tokio.
    for call in 0..2 {
        let ws = ask(1);
        assert_eq!(ws.status(), 101);
        wait_until("the future is released", || jvm::pinned(ws.objects[1]) == 0);
        jvm::fail_nth(call, 0);
        ws.resume();
        assert_eq!(ws.hears(), "closed()V");
        assert!(jvm::take_fault().is_some());
        ws.is_forgotten();
    }
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}
