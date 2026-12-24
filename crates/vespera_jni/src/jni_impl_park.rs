//! Poll-first dispatch: for **parked virtual threads**, and for **event
//! loops** (at the end of this page).
//!
//! A virtual thread blocked in a native frame pins its carrier, so the Java
//! bridge (`ParkingDispatch`) never calls the blocking `dispatchBytes` from a
//! virtual thread.  It used to go through `dispatchAsync` + `join()` for every
//! request, paying two cross-thread wake-ups (Java → Tokio worker → Java
//! carrier) even for a handler that finishes without ever waiting — measured
//! at ~11x the p50 latency and ~1/5 the throughput of a pinned call
//! (`libs/vespera-bridge/docs/virtual-thread-park.md`).
//!
//! `AsyncDispatch.dispatchPollFirst0` polls the dispatch future **once** on
//! the calling thread (inside the shared runtime's context, like
//! `dispatchBytes`).  A handler that completes in that poll returns its wire
//! straight away — the carrier was busy only for CPU work, as with any Java
//! code on a virtual thread.  A handler that has to wait (I/O, timers, locks)
//! returns `Pending`: the half-polled future moves to a Tokio worker, which
//! completes the Java `CompletableFuture`, and the virtual thread parks on it
//! — the carrier is never held across a wait (one exception: when the JVM
//! handle or the global ref to the future cannot be obtained, e.g. on OOM,
//! the dispatch finishes on the caller under `block_on`, pinned but correct).
//!
//! # Task context of the first poll
//!
//! The first poll runs on the Java caller thread with the shared runtime's
//! context entered (`RuntimeLease::poll_host`, a no-op waker), **outside any Tokio
//! task and outside `block_on`**; only a `Pending` remainder becomes a task.
//! So, in this mode only, one request can observe two task contexts:
//!
//! - `tokio::task::try_id()` is `None` (and `tokio::task::id()` panics) until
//!   the handler's first wait, then returns the spawned task's id; the
//!   `block_on` modes (`dispatchBytes`, `dispatchDirect0`) never have an id,
//!   `dispatchAsync` always has the same one.
//! - The handler may resume on a different OS thread than its first poll, so
//!   `thread_local!` state does not carry across the first `.await`.
//! - The first poll runs without a coop budget, and
//!   `tokio::task::block_in_place` (or a nested `Handle::block_on`) there
//!   just blocks the calling thread — pinning the virtual thread's carrier.
//!
//! `task_local!` values installed with `LocalKey::scope` live in the future
//! itself and behave the same in every mode; `Handle::current()` and
//! `tokio::spawn` work in the first poll.  Handlers that depend on a stable
//! task identity opt out with `-Dvespera.virtualThread.pollFirst=false`
//! (every request runs as one `dispatchAsync` task).  Wrapping the first
//! poll in a task would cost the cross-thread hand-off this mode removes.
//!
//! # Event loops
//!
//! `AsyncDispatch.dispatchOnEventLoop0` does the same on the event loop of the
//! WebFlux proxy (`vespera.bridge.reactive-poll-first`, off by default), for a
//! caller that goes on with other connections instead of parking: everything
//! above holds, except that it never blocks and that a pending dispatch can be
//! cancelled like one of `dispatchAsync`.  What a handler does before its first
//! wait, computing or blocking, is time every connection of that loop waits.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::ptr;
use std::task::{Context, Poll, Waker};

use futures_util::FutureExt;
use jni::EnvUnowned;
use jni::objects::{JByteArray, JClass, JObject};
use jni::sys::jbyteArray;
use vespera_inprocess::runtime::{AsyncPermit, RuntimeLease};

use super::async_dispatch::{SpawnScope, cancellable_wire, deliver};
use super::{
    AsyncCompletion, WireResponse, async_overloaded_wire, caught_panic_wire, dispatch_for_array,
    guard_byte_array_symbol, pieces_byte_array, read_request_byte_array, runtime,
    runtime_unavailable_wire, try_acquire_async_permit, wire_byte_array,
};
use crate::daemon_env::GlobalRef;
use crate::raw_jni::LocalEnv;

/// `com.devfive.vespera.bridge.AsyncDispatch.dispatchPollFirst0(CompletableFuture<byte[]>, byte[]) -> byte[]`
///
/// Returns the wire response when the dispatch finished on the calling
/// thread (including every on-thread error: in-flight cap `503`, invalid
/// input `400`/`413`, runtime unavailable, panic `500`) and leaves `future`
/// untouched; returns `null` when the dispatch is still pending and was
/// handed to the shared runtime, which then completes `future` exactly once
/// (always with a wire, `503` if the runtime drops the task).
///
/// The in-flight cap (`vespera.async.maxInFlight`) and the runtime lease
/// cover the whole dispatch, inline or spawned, exactly as `dispatchAsync`.
/// The spawned task is not registered for cancellation: its only caller
/// parks on a future nobody else can cancel.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_AsyncDispatch_dispatchPollFirst0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    future_obj: JObject<'local>,
    request_bytes: JByteArray<'local>,
) -> jbyteArray {
    poll_first_symbol(&unowned_env, &future_obj, |env| {
        let (dispatch, permit, runtime) = match first_poll(env, &request_bytes, Caller::Parks) {
            Ok(waits) => waits,
            Err(done) => return pieces_byte_array(env, done.pieces()),
        };
        let Some(future) = promoted(env, &future_obj) else {
            // Cannot complete the Java future from a worker: finish here instead
            // (pinned, but correct) rather than failing the request.
            let done = runtime.block_on(dispatch);
            return pieces_byte_array(env, finished_wire(done).pieces());
        };
        // Completes the future exactly once: with the response, or with a `503`
        // if the runtime drops the task first. A panic out of `spawn` leaves the
        // completion to the caller, which answers the panic wire through its
        // return value (see `AsyncCompletion::drop`).
        let completion = AsyncCompletion(Some(future));
        let handle = runtime.handle();
        let _spawning = SpawnScope::enter();
        handle.spawn(deliver(
            dispatch,
            finished_wire,
            permit,
            runtime,
            completion,
        ));
        ptr::null_mut()
    })
}

/// Body of the `500` wire of a dispatch that waits when nothing could be kept
/// to tell Java about its end.
const NOT_HANDED_OVER_MSG: &str = "no memory to hand the waiting dispatch to a worker";

/// `com.devfive.vespera.bridge.AsyncDispatch.dispatchOnEventLoop0(CompletableFuture<byte[]>, byte[]) -> byte[]`
///
/// [`Java_com_devfive_vespera_bridge_AsyncDispatch_dispatchPollFirst0`] for an
/// event loop, a thread that is never held up (the WebFlux proxy with
/// `vespera.bridge.reactive-poll-first`):
///
/// - a pending dispatch is registered for cancellation like one of `dispatch0`,
///   and its token (8 bytes, big-endian: shorter than any wire) is returned
///   instead of `null`;
/// - within another dispatch of this thread nothing is polled
///   ([`RuntimeLease::poll_idle_host`]): that dispatch is pending at once;
/// - a dispatch that waits and cannot be handed over is dropped and answered
///   `500`, flagged `handler_ran`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_AsyncDispatch_dispatchOnEventLoop0<
    'local,
>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    future_obj: JObject<'local>,
    request_bytes: JByteArray<'local>,
) -> jbyteArray {
    poll_first_symbol(&unowned_env, &future_obj, |env| {
        let (dispatch, permit, runtime) = match first_poll(env, &request_bytes, Caller::EventLoop) {
            Ok(waits) => waits,
            Err(done) => return pieces_byte_array(env, done.pieces()),
        };
        // Registered BEFORE the spawn, so a cancel can never miss it.
        let (token, dispatch) = vespera_inprocess::cancellable(dispatch);
        // Everything Java needs is made before the spawn as well: a worker never
        // runs what nobody can cancel.
        let answer = wire_byte_array(env, &token.to_be_bytes());
        if answer.is_null() {
            // The `OutOfMemoryError` is pending.
            return answer;
        }
        let Some(future) = promoted(env, &future_obj) else {
            let wire = vespera_inprocess::handler_ran_error_wire(500, NOT_HANDED_OVER_MSG);
            return wire_byte_array(env, &wire);
        };
        let completion = AsyncCompletion(Some(future));
        let handle = runtime.handle();
        let _spawning = SpawnScope::enter();
        let task = deliver(dispatch, cancellable_wire, permit, runtime, completion);
        handle.spawn(task);
        answer
    })
}

/// The frame of both symbols. Same contract as `dispatch0`: a null future is
/// rejected before any permit or dispatch, so a spawned remainder never holds
/// a null ref.
fn poll_first_symbol<'local>(
    unowned_env: &EnvUnowned<'local>,
    future_obj: &JObject<'local>,
    dispatch: impl FnOnce(LocalEnv<'local>) -> jbyteArray,
) -> jbyteArray {
    guard_byte_array_symbol(unowned_env, |env, _| {
        if future_obj.is_null() {
            env.throw_new(
                jni::jni_str!("java/lang/IllegalArgumentException"),
                jni::jni_str!("future must not be null"),
            );
            return ptr::null_mut();
        }
        super::streaming_buffer::drain_graveyard();
        dispatch(env)
    })
}

/// Whose thread the first poll runs on.
#[derive(Clone, Copy)]
enum Caller {
    /// A virtual thread, which waits for the rest.
    Parks,
    /// An event loop, which goes on with other connections.
    EventLoop,
}

/// Start the dispatch of `request_bytes` and poll it once here. `Ok`: it waits,
/// and a worker has to take it over with its in-flight permit and lease. `Err`:
/// the wire of one that finished, or never started.
#[allow(
    clippy::type_complexity,
    reason = "the parts of a task, taken apart at once by both callers"
)]
fn first_poll(
    env: LocalEnv<'_>,
    request_bytes: &JByteArray<'_>,
    caller: Caller,
) -> Result<
    (
        Pin<Box<impl Future<Output = std::thread::Result<WireResponse>> + Send + use<>>>,
        AsyncPermit,
        RuntimeLease,
    ),
    WireResponse,
> {
    let Some(permit) = try_acquire_async_permit() else {
        return Err(async_overloaded_wire().into());
    };
    let input = read_request_byte_array(env, request_bytes)?;
    let Some(runtime) = runtime() else {
        return Err(runtime_unavailable_wire().into());
    };
    let mut dispatch = Box::pin(AssertUnwindSafe(dispatch_for_array(input)).catch_unwind());
    // The no-op waker is never relied on: a `Pending` future is spawned, and
    // the task's first poll re-registers every wake-up with the real waker.
    let cx = &mut Context::from_waker(Waker::noop());
    let first = match caller {
        Caller::Parks => runtime.poll_host(dispatch.as_mut(), cx),
        Caller::EventLoop => runtime.poll_idle_host(dispatch.as_mut(), cx),
    };
    match first {
        Poll::Ready(done) => Err(finished_wire(done)),
        Poll::Pending => Ok((dispatch, permit, runtime)),
    }
}

/// The global ref a worker completes the future through; `None` without memory
/// for it.
fn promoted(env: LocalEnv<'_>, future_obj: &JObject<'_>) -> Option<GlobalRef> {
    // SAFETY: this native method's own env, left clean by the request
    // read; `future_obj` is non-null (checked by the symbol).
    unsafe { GlobalRef::new(env, future_obj.as_raw()) }
}

fn finished_wire(done: std::thread::Result<WireResponse>) -> WireResponse {
    done.unwrap_or_else(|payload| caught_panic_wire(payload).into())
}
