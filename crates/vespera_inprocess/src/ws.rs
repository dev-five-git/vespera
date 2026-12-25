//! WebSockets of requests that arrive without a connection.
//!
//! axum's `WebSocketUpgrade` extractor asks a request for its connection: hyper's
//! `OnUpgrade`, which only hyper makes, and only for a request it read from a connection
//! itself. So [`dispatch_websocket`] lets hyper serve one in memory (`AppSide`), from
//! which it reads a request that is a constant of this file. The `OnUpgrade` of that one
//! goes into the request of the host. When the app answers `101`, so does hyper, and the
//! app has the connection.
//!
//! Two conversations in the protocol of RFC 6455 meet here: that of the client and the
//! host, whose server speaks it, and that of the app and this module. What goes from one
//! to the other are messages, so a host needs only what its server offers anyway.

mod frames;

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::io;
use std::mem::{replace, take};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use axum::body::Body;
use http::header::{
    CONNECTION, CONTENT_LENGTH, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_EXTENSIONS, UPGRADE,
};
use http::{HeaderValue, Response, StatusCode};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::{server::conn::http1, service::service_fn, upgrade::OnUpgrade};
use tokio::sync::Notify;

use crate::bounded::{Deadline, timeout_wire};
use crate::buffered::finish_buffered_wire;
use crate::dispatch::route_owned_request_with;
use crate::wire::error_wire;

/// Bytes of the client that may wait for the app before the host is asked to wait.
const RECEIVE_BUFFER_BYTES: usize = 64 * 1024;

/// The longest frame the app reads. A message of the host can be longer than an app allows a
/// frame to be: axum takes one of 16 MiB, and a message of 64.
const FRAME_BYTES: usize = 64 * 1024;

/// The request hyper reads: all it has to say is that the connection may be upgraded.
const ASK: &[u8] = b"GET / HTTP/1.1\r\nconnection: upgrade\r\nupgrade: x\r\n\r\n";

/// Ends the head of hyper's answer to [`ASK`], which is not for the client.
const HEAD_END: &[u8; 4] = b"\r\n\r\n";

/// What a message is. The numbers are the opcodes of RFC 6455 (5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// UTF-8.
    Text = 1,
    /// Any bytes.
    Binary = 2,
    /// Empty, or a status code (two bytes, big-endian) and a reason (UTF-8).
    Close = 8,
    /// Asks for a [`Self::Pong`] with the same payload.
    Ping = 9,
    /// Answers a [`Self::Ping`].
    Pong = 10,
}

impl Kind {
    /// The kind with this number.
    #[must_use]
    pub const fn from_opcode(opcode: u8) -> Option<Self> {
        match opcode {
            1 => Some(Self::Text),
            2 => Some(Self::Binary),
            8 => Some(Self::Close),
            9 => Some(Self::Ping),
            10 => Some(Self::Pong),
            _ => None,
        }
    }
}

/// Whether the side that was given a message takes another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// At once.
    Continue,
    /// After [`Connection::resume`] (the host said this) or [`WebSocketHost::drained`]
    /// (the app). This one was taken.
    Wait,
    /// Nobody is there any more, and the message is lost.
    Gone,
}

/// What a host does with a WebSocket. Called on the threads that run the app, one call at
/// a time, and must not block them.
pub trait WebSocketHost: Send + Sync + 'static {
    /// The app sent a message.
    fn message(&self, kind: Kind, payload: &[u8]) -> Flow;

    /// The app has read all it was given: after a [`Flow::Wait`] of
    /// [`Connection::message`], more may follow.
    fn drained(&self);

    /// The app is done. Nothing follows, the connection to the client can be closed.
    fn closed(&self);
}

/// The host's end of a WebSocket, for what comes from the client. Each call answers at
/// once.
#[derive(Debug)]
pub struct Connection(Mutex<State>);

#[derive(Debug)]
struct State {
    /// What the client sent as frames, up to `read` read by the app.
    received: Vec<u8>,
    read: usize,
    /// The last part of a message has not come yet.
    in_message: bool,
    /// The host was told to wait until the app has read all of `received`.
    host_waits: bool,
    /// The app waits for something to read.
    reader: Option<Waker>,
    /// The app waits for `client` to be ready.
    writer: Option<Waker>,
    client: Client,
}

/// Whether the client can be sent something.
#[derive(Debug, PartialEq, Eq)]
enum Client {
    Ready,
    /// Not before the host resumes.
    Busy,
    /// The client is gone, or the app is.
    Gone,
}

impl State {
    fn ready(&mut self) {
        if self.client == Client::Busy {
            self.client = Client::Ready;
        }
    }
}

impl Default for Connection {
    /// A connection for [`dispatch_websocket`]. The host is sent nothing until it says
    /// [`resume`](Self::resume): it has to finish the handshake with the client first.
    fn default() -> Self {
        Self(Mutex::new(State {
            received: ASK.to_vec(),
            read: 0,
            in_message: false,
            host_waits: false,
            reader: None,
            writer: None,
            client: Client::Busy,
        }))
    }
}

impl Connection {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.0)
    }

    /// The client sent a message, or a part of a text or binary one: then `last` is
    /// `false` for all but the last part, and the app gets them as one message.
    ///
    /// After a [`Flow::Wait`], nothing should follow before [`WebSocketHost::drained`].
    pub fn message(&self, kind: Kind, last: bool, payload: &[u8]) -> Flow {
        let mut state = self.state();
        if state.client == Client::Gone {
            return Flow::Gone;
        }
        // What was read goes, or a connection that is never idle would keep it. The rest has
        // to move, so not before that is less.
        if state.read > state.received.len() / 2 {
            let read = take(&mut state.read);
            state.received.drain(..read);
        }
        let mut opcode = kind as u8;
        if matches!(kind, Kind::Text | Kind::Binary) && replace(&mut state.in_message, !last) {
            opcode = frames::CONTINUATION;
        }
        let count = 1 + payload.len() / FRAME_BYTES;
        let received = &mut state.received;
        received.reserve(payload.len() + count * frames::HEAD_BYTES);
        let mut rest = payload;
        while rest.len() > FRAME_BYTES {
            let (frame, after) = rest.split_at(FRAME_BYTES);
            frames::write(received, opcode, false, frame);
            opcode = frames::CONTINUATION;
            rest = after;
        }
        frames::write(received, opcode, last, rest);
        // Until all is read: that is when the host is told to go on.
        state.host_waits |= state.received.len() - state.read >= RECEIVE_BUFFER_BYTES;
        let flow = if state.host_waits {
            Flow::Wait
        } else {
            Flow::Continue
        };
        let reader = state.reader.take();
        drop(state);
        wake([reader]);
        flow
    }

    /// The client can be sent something (again).
    pub fn resume(&self) {
        let mut state = self.state();
        state.ready();
        let writer = state.writer.take();
        drop(state);
        wake([writer]);
    }

    /// The client is gone. The app reads what is left, and then the end.
    pub fn hang_up(&self) {
        let mut state = self.state();
        state.client = Client::Gone;
        let waiting = [state.reader.take(), state.writer.take()];
        drop(state);
        wake(waiting);
    }
}

fn wake<const N: usize>(waiting: [Option<Waker>; N]) {
    waiting.into_iter().flatten().for_each(Waker::wake);
}

/// The app's end of a WebSocket: a connection that hyper serves and then gives away.
struct AppSide<H: WebSocketHost> {
    host: H,
    connection: Arc<Connection>,
    /// How much of [`HEAD_END`] was written.
    head_end: usize,
    frames: frames::Reader,
}

impl<H: WebSocketHost> AppSide<H> {
    fn upgraded(&self) -> bool {
        self.head_end == HEAD_END.len()
    }

    /// The number of bytes at the start of `written` that belong to hyper's own answer.
    fn skip_head(&mut self, written: &[u8]) -> usize {
        for (at, byte) in written.iter().enumerate() {
            if self.upgraded() {
                return at;
            }
            self.head_end = if *byte == HEAD_END[self.head_end] {
                self.head_end + 1
            } else {
                usize::from(*byte == HEAD_END[0])
            };
        }
        written.len()
    }
}

impl<H: WebSocketHost + Unpin> Read for AppSide<H> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut into: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        let mut state = self.connection.state();
        if state.received.is_empty() {
            if state.client == Client::Gone {
                return Poll::Ready(Ok(()));
            }
            state.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let unread = &state.received[state.read..];
        let len = unread.len().min(into.remaining());
        into.put_slice(&unread[..len]);
        state.read += len;
        let mut host_waits = false;
        if state.read == state.received.len() {
            // An idle connection keeps no buffer.
            state.received = Vec::new();
            state.read = 0;
            host_waits = take(&mut state.host_waits);
        }
        drop(state);
        if host_waits {
            self.host.drained();
        }
        Poll::Ready(Ok(()))
    }
}

impl<H: WebSocketHost + Unpin> Write for AppSide<H> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !this.upgraded() {
            return Poll::Ready(Ok(this.skip_head(bytes)));
        }
        let mut state = this.connection.state();
        let gone = state.client == Client::Gone;
        match state.client {
            // Until the host has said otherwise: its `resume` can come before its answer.
            Client::Ready => state.client = Client::Busy,
            Client::Busy => {
                state.writer = Some(cx.waker().clone());
                return Poll::Pending;
            }
            Client::Gone => {}
        }
        drop(state);
        let (read, flow) = this.frames.read(bytes, |kind, payload| match kind {
            _ if !gone => this.host.message(kind, payload),
            // Answers the `Close` of a client that left in order. To the app, that is not
            // an error.
            Kind::Close => Flow::Wait,
            _ => Flow::Gone,
        });
        match flow {
            Some(Flow::Gone) if gone => return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            None | Some(Flow::Continue) => this.connection.state().ready(),
            Some(Flow::Wait) => {}
            Some(Flow::Gone) => this.connection.hang_up(),
        }
        Poll::Ready(Ok(read))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl<H: WebSocketHost> Drop for AppSide<H> {
    fn drop(&mut self) {
        self.connection.state().client = Client::Gone;
        if self.upgraded() {
            self.host.closed();
        }
    }
}

/// Dispatches the handshake of a WebSocket, a request like any other, and answers the wire
/// response of the app.
///
/// `101` means that `connection` is open: the host finishes the handshake with the client
/// and then says [`Connection::resume`]. The WebSocket ends with
/// [`WebSocketHost::closed`], or with the host's [`Connection::hang_up`]. The response has
/// the headers of the app and the `sec-websocket-protocol` it chose, not those the host
/// has to write itself.
///
/// Any other status is an ordinary response. There is no WebSocket then, and `host` is not
/// called.
///
/// The request needs no `connection` and `upgrade` headers, and its
/// `sec-websocket-extensions` are not shown to the app: they are between the client and
/// the host. Limits and errors are those of
/// [`dispatch_from_bytes_async`](crate::dispatch_from_bytes_async); the dispatch timeout
/// ends with the response.
pub async fn dispatch_websocket(
    input: Vec<u8>,
    connection: Arc<Connection>,
    host: impl WebSocketHost + Unpin,
) -> Vec<u8> {
    let side = AppSide {
        host,
        connection,
        head_end: 0,
        frames: frames::Reader::new(),
    };
    traced!("websocket", {
        Deadline::start()
            .run(pin!(handshake(input, side)))
            .await
            .unwrap_or_else(timeout_wire)
    })
}

async fn handshake<H: WebSocketHost + Unpin>(input: Vec<u8>, side: AppSide<H>) -> Vec<u8> {
    let accepted = Notify::new();
    let on_upgrade = Mutex::new(None::<OnUpgrade>);
    let service = service_fn(|request: http::Request<_>| {
        *lock(&on_upgrade) = Some(hyper::upgrade::on(request));
        let accepted = accepted.notified();
        async move {
            accepted.await;
            let mut answer = Response::new(Body::empty());
            *answer.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            Ok::<_, Infallible>(answer)
        }
    });
    let hyper = http1::Builder::new().serve_connection(side, service);
    let mut hyper = pin!(hyper.with_upgrades());
    // Reads `ASK`, calls the service and waits there.
    poll_fn(|cx| Poll::Ready(hyper.as_mut().poll(cx).is_ready())).await;
    let mut routed = route_owned_request_with(input, |request| {
        let headers = request.headers_mut();
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.remove(SEC_WEBSOCKET_EXTENSIONS);
        if let Some(on_upgrade) = lock(&on_upgrade).take() {
            request.extensions_mut().insert(on_upgrade);
        }
    });
    let (status, mut headers, metadata, body) = match &mut routed {
        Ok(response) => response.await,
        Err(wire) => return take(wire),
    };
    if status == StatusCode::SWITCHING_PROTOCOLS.as_u16() {
        // The last one is axum's, for the empty body.
        for name in [CONNECTION, UPGRADE, SEC_WEBSOCKET_ACCEPT, CONTENT_LENGTH] {
            headers.remove(name);
        }
        accepted.notify_one();
        if let Err(error) = hyper.await {
            return error_wire(500, &format!("the connection was not upgraded: {error}"));
        }
    }
    finish_buffered_wire(status, headers, metadata, body, usize::MAX)
        .await
        .into_vec()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
