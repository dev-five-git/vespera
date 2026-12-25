//! Asynchronous `CompletableFuture` dispatch.
//!
//! The `AsyncDispatch.{dispatch0,cancel0}` JNI symbols (behind the public
//! `VesperaBridge.dispatchAsync`) and the exactly-once [`AsyncCompletion`]
//! they share with the poll-first `jni_impl_park.rs`, split out of
//! `jni_impl.rs` to keep that file within the project's 1000-line source
//! cap.  Semantics are unchanged.

use std::cell::Cell;
use std::pin::Pin;
use std::time::Duration;

use futures_util::FutureExt;
use jni::EnvUnowned;
use jni::objects::{JByteArray, JClass, JObject};
use jni::sys::{jboolean, jlong};

use super::{
    RUNTIME_SHUT_DOWN_MSG, WireResponse, async_overloaded_wire, caught_panic_wire,
    dispatch_for_array, guard_void_symbol, panic_wire, read_request_byte_array, runtime,
    runtime_unavailable_wire, try_acquire_async_permit,
};
use crate::daemon_env::{GlobalRef, with_cached_daemon_raw_env};
use crate::raw_jni::LocalEnv;
use crate::streaming_closures::{CompleteAttempt, complete_future};

thread_local! {
    /// Whether this thread is inside a `Handle::spawn` call (see [`SpawnScope`]).
    static IN_SPAWN: Cell<bool> = const { Cell::new(false) };
}

/// Marks the spawn window on this thread (the cancel registration and the
/// `Handle::spawn` call): a panic unwinding out of it drops the task or the
/// not-yet-spawned [`AsyncCompletion`] before the caller can answer, so that
/// drop must stay silent (see `AsyncCompletion::drop`).
pub(super) struct SpawnScope;

impl SpawnScope {
    pub(super) fn enter() -> Self {
        IN_SPAWN.set(true);
        Self
    }
}

impl Drop for SpawnScope {
    fn drop(&mut self) {
        IN_SPAWN.set(false);
    }
}

/// Whether dropping an [`AsyncCompletion`] leaves the completion to the
/// caller: a panic is unwinding out of the spawn window on this thread, and
/// the caller then answers the panic wire through its local future ref.  Any
/// other drop (the runtime dropping a spawned task, even a spawn that drops
/// it without a panic) still completes the future with `503`.
fn leaves_completion_to_caller(in_spawn: bool, panicking: bool) -> bool {
    in_spawn && panicking
}

/// The wire completing a dispatch that was not spawned: the runtime-unavailable
/// wire when there is no runtime (`Ok(false)`: `503` after `shutdown_runtime`,
/// `500` when the runtime could not be built), and the panic `500`
/// (`"panicked":"true"`) when scheduling itself panicked, so the host counts
/// it as a panic like every other Rust panic on this path.
fn unscheduled_wire(outcome: &std::thread::Result<bool>) -> Vec<u8> {
    match outcome {
        Ok(_) => runtime_unavailable_wire(),
        Err(_) => panic_wire(),
    }
}

/// Body of the `500` wire of a dispatch that could not keep a Java object it needs.
pub(super) const JNI_GLOBAL_REF_FAILED_MSG: &str = "JNI global ref failed";

/// Body of the tiny `500` wire a completion falls back to when the payload it
/// meant to deliver could not be allocated.
const ASYNC_COMPLETION_FAILED_MSG: &str = "async completion failed";

fn completion_failed_wire() -> Vec<u8> {
    vespera_inprocess::error_wire(500, ASYNC_COMPLETION_FAILED_MSG)
}

/// The retry policy of every on-thread completion: `complete` runs once with
/// `wire`, and only when it never reached Java (`NotReached`) once more with
/// the tiny `500` wire. An invoked `complete()` is never repeated (it would
/// complete the same future twice).
fn complete_with_fallback(
    mut complete: impl FnMut(&[u8]) -> CompleteAttempt,
    wire: &[u8],
) -> CompleteAttempt {
    match complete(wire) {
        CompleteAttempt::Invoked => CompleteAttempt::Invoked,
        CompleteAttempt::NotReached => complete(&completion_failed_wire()),
    }
}

/// Completes `future` from the JNI entry thread (the local ref is still valid)
/// through [`complete_with_fallback`], so no on-thread path can leave the Java
/// future pending because its first payload failed to allocate.  With no heap
/// left for the fallback either, the native method throws: its caller must not
/// wait for a future nobody completes.
fn complete_on_thread(env: LocalEnv<'_>, future: &JObject<'_>, wire: &[u8]) {
    env.clear_exception();
    // SAFETY: this native method's own env, clean (scrubbed above, and by each
    // attempt); `future` is the caller's non-null local ref.
    let complete = |bytes: &[u8]| unsafe { complete_future(env, future.as_raw(), [bytes, &[]]) };
    if complete_with_fallback(complete, wire) == CompleteAttempt::NotReached {
        env.throw_new(
            jni::jni_str!("java/lang/OutOfMemoryError"),
            jni::jni_str!("no memory to complete the dispatchAsync future"),
        );
    }
}

/// `com.devfive.vespera.bridge.AsyncDispatch.dispatch0(CompletableFuture<byte[]>, byte[]) -> long`
/// (behind the public `VesperaBridge.dispatchAsync`)
///
/// **Asynchronous** binary wire-format JNI entry point.  Returns
/// immediately after spawning the dispatch on the shared Tokio
/// runtime.  Completes the supplied `CompletableFuture<byte[]>`
/// from a runtime worker thread once the response is ready.
///
/// Returns the dispatch's **cancellation token** (non-zero) when a task was
/// spawned, or `0` when the future was already completed on the calling
/// thread (overloaded, invalid input, scheduling failure) — nothing to cancel.
///
/// Contract (always-complete):
/// - **success** → `future.complete(responseBytes)`
/// - **JNI conversion failure** → `future.complete(error_wire(400, ...))`
/// - **Rust panic / handler crash** (in the handler or in this symbol's own
///   setup) → `future.complete(panic_wire())` (`500`, `"panicked":"true"`)
///   The future is always completed with a valid wire response —
///   it is never left dangling, even on internal errors.
///
/// The async in-flight permit is released before every completion, also
/// the on-thread ones (overloaded / invalid input / setup failure): a
/// non-async continuation that dispatches again never sees this call's
/// slot still taken.
///
/// # Threading contract (IMPORTANT)
///
/// The future is completed **on a Tokio runtime worker thread**, so any
/// *non-async* `CompletableFuture` continuation (`thenApply`, `thenAccept`,
/// `whenComplete`, …) runs **inline on that worker**.  Callers MUST therefore:
/// - attach heavy / blocking continuations with the `*Async` variants
///   (`thenApplyAsync`, `whenCompleteAsync`, …) on their own executor, and
/// - never re-enter a blocking vespera dispatch from an inline continuation —
///   that nests a `block_on` inside the runtime and degrades to a caught-panic
///   `500`. This applies to EVERY blocking JNI entry point, not just
///   `dispatchBytes` / `dispatchDirect`: the streaming symbols
///   (`dispatchStreaming`, `dispatchFullStreaming`, and their `*WithHeader`
///   variants) also `block_on_shared_runtime(...)` and are *more* damaging to
///   re-enter because they hold a worker across the entire response/request
///   stream.
///
/// Completing the future off the worker (via `spawn_blocking`) was measured at
/// ~16x the per-dispatch cost (`vespera_inprocess` `benches/dispatch.rs`,
/// group `async_completion_ab`: ~1.5 µs inline vs ~24.5 µs hand-off), so the
/// worker-thread completion is kept and this contract is documented instead —
/// matching how Netty / async HTTP clients complete futures from their I/O
/// threads.  Java callers that reach this symbol: the WebFlux proxy
/// (`VesperaReactiveProxyHandler`, every buffered request), `VesperaClient`'s
/// `sendAsync()`, SYNC on a virtual thread with
/// `-Dvespera.virtualThread.pollFirst=false` (`ParkingDispatch`), a servlet
/// proxy whose resolver picks `ASYNC`, and callers doing their own
/// `CompletableFuture` composition (the servlet proxy's default
/// `SmartDispatchModeResolver` never selects `ASYNC`).
///
/// Cancellation: the spawned dispatch is registered with
/// [`vespera_inprocess::cancellable`] under the returned token.  The Java
/// side (`AsyncDispatch`) calls [`Java_com_devfive_vespera_bridge_AsyncDispatch_cancel0`]
/// when the future completes exceptionally (`cancel(..)`, `orTimeout`, an
/// external `completeExceptionally`): the handler future is dropped at its
/// next poll, the task completes the (already cancelled) future with a
/// no-op `503` wire, and the in-flight permit and runtime lease are released
/// with the task.  A cancel that races the normal completion is harmless —
/// the token is deregistered before the future is completed, so a late
/// `cancel0` finds nothing.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_AsyncDispatch_dispatch0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    future_obj: JObject<'local>,
    request_bytes: JByteArray<'local>,
) -> jlong {
    let env = LocalEnv::of(&unowned_env);
    dispatch_to_future(env, &future_obj, &request_bytes, |input| {
        Ok(dispatch_for_array(input))
    })
}

/// The body of `dispatch0`, and of every other symbol that answers through a future
/// with the same contract: `dispatch` makes the dispatch of the request it is given, on
/// this thread, or says why it cannot be made with a wire response.
pub(super) fn dispatch_to_future<D>(
    env: LocalEnv<'_>,
    future_obj: &JObject<'_>,
    request_bytes: &JByteArray<'_>,
    dispatch: impl FnOnce(Vec<u8>) -> Result<D, Vec<u8>>,
) -> jlong
where
    D: Future<Output = WireResponse> + Send + 'static,
{
    // Cancellation token of the spawned task; stays 0 on every on-thread path.
    let mut token: u64 = 0;
    // Whether the body completed the future (or threw instead of completing
    // a null one); read after the guard to decide on the panic fallback.  A
    // plain local like `token`: it never leaves this thread, and the
    // closure's `&mut` borrow ends when the guard returns.
    let mut future_notified = false;
    // JNI-03: the entire body runs under `guard_void_symbol` so a panic
    // in the setup that precedes the inner dispatch guard cannot unwind
    // across this `extern "system"` boundary — and is REPORTED, so the
    // fallback below completes the future.
    //
    // Every on-thread completion releases the async in-flight permit FIRST:
    // `complete` runs the future's non-async continuations inline, and one
    // that dispatches again must not find its own slot still taken (the same
    // order as the spawned path and the C ABI's `vespera_dispatch_async`).
    let panicked = guard_void_symbol(|| {
        if future_obj.is_null() {
            env.throw_new(
                jni::jni_str!("java/lang/IllegalArgumentException"),
                jni::jni_str!("future must not be null"),
            );
            future_notified = true;
            return;
        }
        super::streaming_buffer::drain_graveyard();
        // On-thread cold paths (oversized, JNI conversion failure, ref
        // promotion / scheduling failure) complete the future via the
        // still-valid LOCAL `future_obj` ref, so only the spawned task
        // needs a global ref (created just before the spawn below) —
        // instead of a second one held solely for these paths.
        // Admission control BEFORE reading the request: a saturated
        // in-flight cap answers a retryable 503 immediately instead of
        // queueing unbounded tasks (and their request buffers).
        let Some(permit) = try_acquire_async_permit() else {
            complete_on_thread(env, future_obj, &async_overloaded_wire());
            future_notified = true;
            return;
        };
        let dispatch = match read_request_byte_array(env, request_bytes).and_then(dispatch) {
            Ok(dispatch) => dispatch,
            Err(err) => {
                drop(permit);
                complete_on_thread(env, future_obj, &err);
                future_notified = true;
                return;
            }
        };

        // The single owning global ref, created only now and moved into
        // the spawned task (which completes the future from a worker
        // thread).  Every on-thread path uses the local `future_obj`
        // instead, so this is the only global ref created per call.
        // SAFETY: this native method's own env, left clean by every step
        // above; `future_obj` is non-null (checked first).
        let promoted = unsafe { GlobalRef::new(env, future_obj.as_raw()) };
        let Some(future_for_task) = promoted else {
            drop(permit);
            complete_on_thread(
                env,
                future_obj,
                &vespera_inprocess::error_wire(500, JNI_GLOBAL_REF_FAILED_MSG),
            );
            future_notified = true;
            return;
        };

        // A panic in the dispatch future is caught **in place** with
        // `FutureExt::catch_unwind` instead of isolating it in a second
        // `tokio::spawn` task — same panic → 500 wire fallback (preserving
        // always-complete semantics for the Java future), but one fewer
        // task allocation + scheduler hop per async dispatch.  The inner
        // spawn never bought parallelism here (the outer task awaited it
        // immediately), so it was pure overhead.  `AssertUnwindSafe` is
        // sound: a panic drops the half-run dispatch and we return a fresh
        // `error_wire`; the registered `Router` is `Arc`-shared and is not
        // left observably inconsistent.  The outer `catch_unwind` still
        // guards the `runtime.handle().spawn` call itself so a scheduling failure completes
        // the future (with a 500) instead of leaving the Java caller
        // hanging; no runtime (shut down) answers the same `503` as every
        // other dispatch mode.
        // The closure captures the permit by value (it moves on into the
        // task), so a failed schedule (no runtime, or a panic) has
        // already released it when the future is completed below.
        let scheduled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(runtime) = runtime() else {
                return false;
            };
            // Completes the future exactly once: with the response, or
            // with a `503` if the runtime drops this task first.
            // The scope opens before `completion` exists, so a panic anywhere
            // from here to the spawn (including `cancellable`) leaves the
            // completion to the caller's panic wire instead of a `503`.
            let _spawning = SpawnScope::enter();
            let completion = AsyncCompletion(Some(future_for_task));
            // Registered BEFORE the spawn, so a cancel can never miss it.
            let (cancel_token, dispatch) = vespera_inprocess::cancellable(
                std::panic::AssertUnwindSafe(dispatch).catch_unwind(),
            );
            let handle = runtime.handle();
            handle.spawn(deliver(
                dispatch,
                cancellable_wire,
                permit,
                runtime,
                completion,
            ));
            token = cancel_token;
            true
        }));
        if !matches!(scheduled, Ok(true)) {
            let wire = unscheduled_wire(&scheduled);
            complete_on_thread(env, future_obj, &wire);
        }
        future_notified = true;
    });
    if panicked && !future_notified && !future_obj.is_null() {
        guard_void_symbol(|| complete_on_thread(env, future_obj, &panic_wire()));
    }
    // Tokens are sequential from 1, far below `i64::MAX`.
    jlong::try_from(token).unwrap_or(0)
}

/// Body of the `503` wire a cancelled `dispatchAsync` task completes its
/// (already cancelled, so unaffected) future with.
pub const ASYNC_CANCELLED_MSG: &str = "dispatch cancelled by the caller";

/// The wire a [`vespera_inprocess::cancellable`] dispatch ends with.
pub(super) fn cancellable_wire(
    dispatched: Option<std::thread::Result<WireResponse>>,
) -> WireResponse {
    dispatched.map_or_else(
        // Cancelled: the handler was dropped; the Java future is already
        // done, so this completion is a no-op that only keeps the
        // always-complete contract.
        || vespera_inprocess::error_wire(503, ASYNC_CANCELLED_MSG).into(),
        |response| response.unwrap_or_else(|panic| caught_panic_wire(panic).into()),
    )
}

/// `com.devfive.vespera.bridge.AsyncDispatch.cancel0(long) -> boolean`
///
/// Cancel the `dispatchAsync` task registered under `token` (returned by
/// [`Java_com_devfive_vespera_bridge_AsyncDispatch_dispatch0`]): its handler
/// future is dropped at the next poll and its in-flight slot is released.
/// `true` when a live dispatch was found; `false` for `0`, a negative or
/// unknown token, or one that already finished — cancelling late is
/// harmless.  Needs no runtime and makes no JNI call back into Java.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_AsyncDispatch_cancel0<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    token: jlong,
) -> jboolean {
    std::panic::catch_unwind(|| u64::try_from(token).is_ok_and(vespera_inprocess::cancel))
        .unwrap_or_else(|payload| {
            super::discard_panic_payload(payload);
            false
        })
}

/// The task of one dispatch: once `dispatch` is done, complete the Java
/// future with its `wire`.
///
/// The in-flight `permit` is released with the task on every path (including
/// runtime shutdown and cancellation) and, on the normal path, just BEFORE the
/// future is completed — so a caller that observes the completion also observes
/// its slot as free.  The `lease` is held until the completion so
/// `shutdown_runtime`'s drain waits for it.
///
/// Not an `async` block: that has room for `dispatch` twice, as the variable
/// it captured and as the future it awaits.
pub(super) fn deliver<D: Future>(
    dispatch: D,
    wire: impl FnOnce(D::Output) -> WireResponse,
    permit: impl Sized,
    lease: impl Sized,
    completion: AsyncCompletion,
) -> impl Future<Output = ()> {
    dispatch.then(move |dispatched| {
        let response = wire(dispatched);
        drop(permit);
        let retry = completion.complete(response);
        async move {
            if let Some(retry) = retry {
                retry.await;
            }
            drop(lease);
        }
    })
}

/// Completes a `dispatchAsync` `CompletableFuture` exactly once — with the
/// response via [`AsyncCompletion::complete`], or with a `503` wire
/// ([`RUNTIME_SHUT_DOWN_MSG`]) when the task is dropped before that (the
/// runtime shut down with the dispatch still pending), so a Java caller never
/// waits forever.
pub(super) struct AsyncCompletion(pub(super) Option<GlobalRef>);

impl AsyncCompletion {
    /// Hands `response` to Java.  When Java could not take it, the task goes on
    /// with the returned [`Self::retry`]: boxed, or every dispatch would carry
    /// its timer.
    #[must_use]
    pub(super) fn complete(
        mut self,
        response: WireResponse,
    ) -> Option<Pin<Box<impl Future<Output = ()>>>> {
        let pieces = response.pieces();
        // A response no Java `byte[]` can hold is answered with its `500` wire
        // (the handler ran) instead of the generic completion-failure fallback.
        let oversized = super::oversized_response_wire(pieces[0].len() + pieces[1].len());
        if self.attempt(oversized.as_deref().map_or(pieces, |wire| [wire, &[]])) {
            return None;
        }
        // Freed before the wait for Java's heap.
        drop(response);
        Some(Box::pin(self.retry()))
    }

    /// While Java cannot take even the tiny fallback `500` (its heap is
    /// exhausted, or the JVM refused to attach this thread) that one is offered
    /// again and again: nobody else would ever complete the future.
    async fn retry(mut self) {
        let fallback = completion_failed_wire();
        let mut pause = Duration::from_millis(1);
        while !self.attempt([&fallback, &[]]) {
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }

    /// One `complete(wire)` on the (daemon-attached) current thread, the wire
    /// being the two `pieces`; `true` once `complete()` was invoked, by this
    /// attempt or an earlier one.
    ///
    /// `CompletableFuture.complete()` is invoked **at most once**: an attempt
    /// that never reached it (allocating the `byte[]` or attaching the thread
    /// failed) leaves the future for the next one, but an invocation —
    /// including one that THREW — must never be retried: the retry re-enters
    /// the same broken Java method and would complete the same future twice.
    /// An invoked future is released right there, on the env that completed
    /// it (one raw `DeleteGlobalRef`).
    fn attempt(&mut self, pieces: [&[u8]; 2]) -> bool {
        let Some(vm) = self.0.as_ref().map(|future| future.vm().clone()) else {
            return true;
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_cached_daemon_raw_env(&vm, |env: LocalEnv<'_>| {
                let Some(future) = self.0.take() else {
                    return;
                };
                // SAFETY: `env` is this worker's env from the daemon wrapper,
                // clean on entry (`CLEAN`); `future` owns its non-null global
                // ref.
                match unsafe { complete_future(env, future.as_raw(), pieces) } {
                    CompleteAttempt::Invoked => future.delete(env),
                    CompleteAttempt::NotReached => self.0 = Some(future),
                }
            })
        }));
        self.0.is_none()
    }
}

impl Drop for AsyncCompletion {
    fn drop(&mut self) {
        // A panic unwinding out of `spawn` drops this completion before the
        // caller returns: the caller then completes the future with the panic
        // wire, so answering `503` here would shadow it.
        if leaves_completion_to_caller(IN_SPAWN.get(), std::thread::panicking()) {
            return;
        }
        if self.0.is_some() {
            let wire = vespera_inprocess::error_wire(503, RUNTIME_SHUT_DOWN_MSG);
            let _ = self.attempt([&wire, &[]]) || self.attempt([&wire, &[]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use rstest::rstest;

    use super::{
        AsyncCompletion, IN_SPAWN, SpawnScope, complete_with_fallback, completion_failed_wire,
        deliver, leaves_completion_to_caller, panic_wire, unscheduled_wire,
    };
    use crate::streaming_closures::CompleteAttempt;

    /// Runs `complete_with_fallback` against scripted `complete()` outcomes
    /// and returns every payload `complete` was called with, and the outcome
    /// reported.
    fn run_fallback(outcomes: &[CompleteAttempt], wire: &[u8]) -> (Vec<Vec<u8>>, CompleteAttempt) {
        let calls = RefCell::new(Vec::new());
        let outcomes = RefCell::new(outcomes.iter());
        let reported = complete_with_fallback(
            |bytes| {
                calls.borrow_mut().push(bytes.to_vec());
                *outcomes.borrow_mut().next().expect("one more outcome")
            },
            wire,
        );
        (calls.into_inner(), reported)
    }

    /// An invoked `complete()` (resolved, already resolved, or threw) is never
    /// repeated: the future must not be completed twice.
    #[test]
    fn an_invoked_completion_is_not_retried() {
        let wire = unscheduled_wire(&Ok(false));
        let (calls, reported) = run_fallback(&[CompleteAttempt::Invoked], &wire);
        assert_eq!(calls, vec![wire]);
        assert_eq!(reported, CompleteAttempt::Invoked);
    }

    /// A payload that could not be allocated never reached Java, so the same
    /// future is completed once more with the tiny `500` wire.
    #[test]
    fn an_unallocated_payload_falls_back_to_the_500_wire() {
        let wire = panic_wire();
        let (calls, reported) = run_fallback(
            &[CompleteAttempt::NotReached, CompleteAttempt::Invoked],
            &wire,
        );
        assert_eq!(calls.len(), 2, "one retry, no more");
        assert_eq!(reported, CompleteAttempt::Invoked);
        assert_eq!(calls[0], wire);
        assert_eq!(calls[1], completion_failed_wire());
    }

    /// The fallback itself is not retried when it cannot be allocated either;
    /// the caller is told.
    #[test]
    fn a_failing_fallback_is_attempted_once() {
        let wire = panic_wire();
        let (calls, reported) = run_fallback(
            &[CompleteAttempt::NotReached, CompleteAttempt::NotReached],
            &wire,
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(reported, CompleteAttempt::NotReached);
    }

    /// A panic while scheduling answers the panic wire (`"panicked":"true"`),
    /// not a plain `500`, so the host classifies it as a panic.
    #[test]
    fn a_panic_while_scheduling_answers_the_panic_wire() {
        let panicked: std::thread::Result<bool> = Err(Box::new("scheduling failed"));
        let wire = unscheduled_wire(&panicked);
        assert_eq!(wire, panic_wire());
        let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        let header = std::str::from_utf8(&wire[4..4 + len]).unwrap();
        assert!(header.contains(r#""panicked":"true""#), "{header}");
    }

    /// An unscheduled `Ok(false)` (no runtime) answers the runtime-unavailable
    /// wire through `unscheduled_wire`, and while the runtime is not shut down
    /// that wire is the literal `500` (the runtime could not be built; the
    /// `503` after a shutdown is pinned by `shutdown_tests`).  This does NOT
    /// exercise the `runtime()`-is-`None` branch inside `dispatch0` itself:
    /// that needs a live JVM and a missing runtime, which no unit test here has.
    ///
    /// Other unit tests of this binary shut the shared runtime down, so this
    /// runs in a child process where nothing has shut it down yet.
    #[test]
    fn an_unscheduled_ok_answers_the_unavailable_wire_while_open() {
        const CHILD_ENV: &str = "VESPERA_JNI_ASYNC_MISSING_RUNTIME_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let output = std::process::Command::new(
                std::env::current_exe().expect("current unit-test executable"),
            )
            .args([
                "--exact",
                "jni_impl::async_dispatch::tests::an_unscheduled_ok_answers_the_unavailable_wire_while_open",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .expect("run isolated missing-runtime child test");
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "isolated missing-runtime test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let wire = unscheduled_wire(&Ok(false));
        let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
        let header = std::str::from_utf8(&wire[4..4 + len]).unwrap();
        assert!(header.contains(r#""status":500"#), "{header}");
        assert!(!header.contains(r#""panicked""#), "{header}");
    }

    /// Every spawned dispatch is one allocation of its task's size.
    #[test]
    fn a_task_stores_the_dispatch_future_once() {
        let dispatch = std::future::ready([0_u8; 4096]);
        let wire = |_| Vec::new().into();
        let task = deliver(dispatch, wire, (), (), AsyncCompletion(None));
        let size = size_of_val(&task);
        assert!(size < 4096 + 128, "{size} bytes");
    }

    /// Only a panic unwinding out of `Handle::spawn` leaves the completion to
    /// the caller; every other drop still completes the future with `503`.
    #[rstest]
    #[case::unwinding_out_of_spawn(true, true, true)]
    #[case::spawn_dropped_it_without_a_panic(true, false, false)]
    #[case::panic_outside_spawn(false, true, false)]
    #[case::ordinary_drop(false, false, false)]
    fn only_a_panic_out_of_spawn_is_left_to_the_caller(
        #[case] in_spawn: bool,
        #[case] panicking: bool,
        #[case] expected: bool,
    ) {
        assert_eq!(leaves_completion_to_caller(in_spawn, panicking), expected);
    }

    /// The scope flag is set for exactly the duration of the spawn call.
    #[test]
    fn spawn_scope_flags_the_thread_only_while_held() {
        assert!(!IN_SPAWN.get());
        let scope = SpawnScope::enter();
        assert!(IN_SPAWN.get());
        drop(scope);
        assert!(!IN_SPAWN.get());
    }
}
