//! WebSockets of the Spring proxies: the natives of `WebSocketTunnel` (feature `ws`).
//!
//! `open0` dispatches the handshake. When the app answers `101`, the messages of the
//! client come in through `message0`, and those of the app go out through the methods of
//! the `WebSocketTunnel`, which are called on the thread that runs the app
//! ([`vespera_inprocess::ws`]). Java names each WebSocket by a number it never uses twice.
//! The number is known here from `open0` until the app has let go of the WebSocket (or
//! refused it), so a call that comes too late finds nothing.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use jni::EnvUnowned;
use jni::ids::JMethodID;
use jni::objects::{JByteArray, JClass, JObject};
use jni::sys::{jboolean, jint, jlong, jobject};
use jni::{jni_sig, jni_str};
use vespera_inprocess::ws::{Connection, Flow, Kind, WebSocketHost, dispatch_websocket};

use super::async_dispatch::{JNI_GLOBAL_REF_FAILED_MSG, dispatch_to_future};
use super::guard_void_symbol;
use crate::daemon_env::{GlobalRef, with_cached_daemon_raw_env};
use crate::raw_jni::{self, LocalEnv, Thrown, int_arg, obj_arg};

type Connections = HashMap<jlong, Arc<Connection>>;

static CONNECTIONS: LazyLock<RwLock<Connections>> = LazyLock::new(RwLock::default);

fn connection(id: jlong) -> Option<Arc<Connection>> {
    let connections = CONNECTIONS.read().unwrap_or_else(PoisonError::into_inner);
    connections.get(&id).cloned()
}

/// The `WebSocketTunnel` a WebSocket ends in.
struct Tunnel {
    id: jlong,
    /// Also keeps the class loaded that the methods are of.
    object: GlobalRef,
    message: JMethodID,
    drained: JMethodID,
    closed: JMethodID,
}

impl Tunnel {
    /// Registers a new WebSocket under `id`. `None` (cleared) without memory.
    ///
    /// # Safety
    ///
    /// `env` is that of the running native method, clean; `tunnel` is a non-null
    /// `WebSocketTunnel`, a reference of the same method.
    unsafe fn register(
        env: LocalEnv<'_>,
        tunnel: &JObject<'_>,
        id: jlong,
    ) -> Option<(Self, Arc<Connection>)> {
        let tunnel = tunnel.as_raw();
        // SAFETY: forwarded; each lookup leaves `env` clean.
        let (object, message, drained, closed) = unsafe {
            let method = |id| JMethodID::from_raw(id);
            (
                GlobalRef::new(env, tunnel)?,
                env.call_method(tunnel, jni_str!("message"), jni_sig!("(I[B)Z"), method)?,
                env.call_method(tunnel, jni_str!("drained"), jni_sig!("()V"), method)?,
                env.call_method(tunnel, jni_str!("closed"), jni_sig!("()V"), method)?,
            )
        };
        let connection = Arc::new(Connection::default());
        let mut connections = CONNECTIONS.write().unwrap_or_else(PoisonError::into_inner);
        connections.insert(id, Arc::clone(&connection));
        drop(connections);
        let registered = Self {
            id,
            object,
            message,
            drained,
            closed,
        };
        Some((registered, connection))
    }

    /// Runs `call` with the env of this thread. `None` when Java threw, or cannot be
    /// reached.
    fn call<T>(&self, call: impl FnOnce(LocalEnv<'_>, jobject) -> Result<T, Thrown>) -> Option<T> {
        let tunnel = self.object.as_raw();
        with_cached_daemon_raw_env(self.object.vm(), |env| call(env, tunnel))
            .ok()?
            .ok()
    }

    /// Calls a method without arguments. What it throws is lost.
    fn tell(&self, method: JMethodID) {
        // SAFETY: this thread's env, clean; `method` is a `()V` of the class of `tunnel`,
        // a live global reference.
        self.call(|env, tunnel| unsafe {
            raw_jni::call_void_method(env.raw(), tunnel, method.into_raw(), &[])
        });
    }
}

impl WebSocketHost for Tunnel {
    fn message(&self, kind: Kind, payload: &[u8]) -> Flow {
        let goes_on = self.call(|env, tunnel| {
            // SAFETY: this thread's env, clean, also after the failed allocation;
            // `message` is `(I[B)Z` of the class of `tunnel`, a live global reference;
            // `array` is a local reference that is only used here.
            unsafe {
                let array = raw_jni::byte_array_from_pieces(env.raw(), [payload, &[]]);
                let array = array.map_err(|_| {
                    env.clear_exception();
                    Thrown
                })?;
                let args = [int_arg(kind as jint), obj_arg(array)];
                let message = self.message.into_raw();
                let goes_on = raw_jni::call_boolean_method(env.raw(), tunnel, message, &args);
                raw_jni::delete_local_ref(env.raw(), array);
                goes_on
            }
        });
        match goes_on {
            Some(true) => Flow::Continue,
            Some(false) => Flow::Wait,
            None => Flow::Gone,
        }
    }

    fn drained(&self) {
        self.tell(self.drained);
    }

    fn closed(&self) {
        self.tell(self.closed);
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let mut connections = CONNECTIONS.write().unwrap_or_else(PoisonError::into_inner);
        connections.remove(&self.id);
    }
}

/// `com.devfive.vespera.bridge.WebSocketTunnel.open0(CompletableFuture<byte[]>, byte[], WebSocketTunnel, long) -> long`
///
/// [`dispatch0`](super::async_dispatch) for the handshake of a WebSocket: the same
/// contract for the future, and the same cancellation token as the result. A `101` in the
/// answer opens the WebSocket `id`, whose first message waits for `resume0`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_WebSocketTunnel_open0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    future: JObject<'local>,
    request_bytes: JByteArray<'local>,
    tunnel: JObject<'local>,
    id: jlong,
) -> jlong {
    let env = LocalEnv::of(&unowned_env);
    dispatch_to_future(env, &future, &request_bytes, |input| {
        // SAFETY: the running native method's env, clean after the request was read;
        // `tunnel` is `this` of the only caller.
        let registered = unsafe { Tunnel::register(env, &tunnel, id) };
        let Some((tunnel, connection)) = registered else {
            let wire = vespera_inprocess::error_wire(500, JNI_GLOBAL_REF_FAILED_MSG);
            return Err(wire);
        };
        Ok(async move { dispatch_websocket(input, connection, tunnel).await.into() })
    })
}

/// What `message0` answers when another message can follow at once.
const CONTINUE: jint = 0;
/// Another one can follow after `WebSocketTunnel.drained()`.
const WAIT: jint = 1;
/// The WebSocket is closed.
const GONE: jint = 2;

/// `com.devfive.vespera.bridge.WebSocketTunnel.message0(long, int, boolean, byte[], int) -> int`
///
/// The client sent the message in the first `len` bytes of the array, or a part of it,
/// the last one or not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_WebSocketTunnel_message0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    kind: jint,
    last: jboolean,
    payload: JByteArray<'local>,
    len: jint,
) -> jint {
    let env = LocalEnv::of(&unowned_env).raw();
    let mut answer = GONE;
    guard_void_symbol(|| {
        let kind = u8::try_from(kind).ok().and_then(Kind::from_opcode);
        let (Some(connection), Some(kind), false) = (connection(id), kind, payload.is_null())
        else {
            return;
        };
        // SAFETY: the running native method's env, clean; `payload` is a non-null
        // `byte[]`, and the region is not longer than it.
        let payload = unsafe {
            let len = len.clamp(0, raw_jni::array_length(env, payload.as_raw()));
            let len = usize::try_from(len).unwrap_or(0);
            crate::jni_buf::read_byte_array_in_bounds(env, payload.as_raw(), len)
        };
        answer = match payload.map(|payload| connection.message(kind, last, &payload)) {
            Ok(Flow::Continue) => CONTINUE,
            Ok(Flow::Wait) => WAIT,
            Ok(Flow::Gone) => GONE,
            Err(_) => {
                // No memory: the app must not take the rest for all there was.
                connection.hang_up();
                GONE
            }
        };
    });
    answer
}

/// `com.devfive.vespera.bridge.WebSocketTunnel.resume0(long)`
///
/// The client can be sent a message (again).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_WebSocketTunnel_resume0<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
) {
    guard_void_symbol(|| {
        if let Some(connection) = connection(id) {
            connection.resume();
        }
    });
}

/// `com.devfive.vespera.bridge.WebSocketTunnel.hangUp0(long)`
///
/// The client is gone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_WebSocketTunnel_hangUp0<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
) {
    guard_void_symbol(|| {
        if let Some(connection) = connection(id) {
            connection.hang_up();
        }
    });
}
