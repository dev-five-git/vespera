//! The exported symbols against the strict fake JVM (`crate::fake_jvm`):
//!
//! * the exact JNI calls one dispatch of every mode makes;
//! * a panicking handler answered by every mode, whatever the panic payload;
//! * every fallible JNI call of every mode failing in turn, alone and with
//!   the heap exhausted from there on: no call with an exception pending, no
//!   leaked reference, no truncated `200`, a wire response or a Java
//!   exception, each of the header callback, `InputStream.close()` and
//!   `complete()` at most once, and a next dispatch that notices nothing.
//!
//! The VM and the method cache are process-wide, so every test runs itself in
//! a child process.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::routing::{get, post};
use jni::sys::{JNIEnv, jbyteArray, jclass, jint, jlong, jobject};

use crate::fake_jvm::{self as jvm, Args, JavaObject};
use crate::raw_jni::LocalEnv;

const APP: &str = "protocol";
const ABORTED: &str = "com/devfive/vespera/bridge/VesperaStreamAbortedException";
/// What is thrown when an [`ABORTED`] cannot be created.
const IO: &str = "java/io/IOException";
const OOM: &str = "java/lang/OutOfMemoryError";

/// The symbol `$path` with the raw signature the JVM calls it through.
macro_rules! symbol {
    ($path:path as ($($arg:ty),*) $(-> $ret:ty)?) => {{
        type Native = extern "system" fn(*mut JNIEnv, jclass, $($arg),*) $(-> $ret)?;
        let native = $path as *const c_void;
        // SAFETY: the `jni` argument wrappers are transparent over the raw
        // handles, so this is the ABI the JVM itself assumes.
        unsafe { std::mem::transmute::<*const c_void, Native>(native) }
    }};
}

fn in_child(test: &str) -> bool {
    const CHILD_ENV: &str = "VESPERA_JNI_PROTOCOL_TEST_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        vespera_inprocess::register_app_named(APP, router);
        return true;
    }
    let name = format!("jni_impl::protocol_tests::{test}");
    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run the isolated child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated {name} failed:\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// A panic payload that panics itself when it is dropped.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        // Not while unwinding: a double panic would abort the test.
        assert!(std::thread::panicking(), "payload drop panics");
    }
}

fn explode() -> &'static str {
    std::panic::panic_any(Bomb)
}

/// A library whose app factory panics.
mod failing_library {
    crate::jni_app!(|| std::panic::panic_any(super::Bomb));
}

fn big_body() -> Vec<u8> {
    (0..=u8::MAX).cycle().take(100 * 1024).collect()
}

/// Three 20 KiB frames: more than the initial push array.
fn frames_body() -> Vec<u8> {
    big_body()[..60 * 1024].to_vec()
}

fn router() -> vespera_inprocess::Router {
    vespera_inprocess::Router::new()
        .route("/ok", get(|| async { "ok" }))
        .route("/big", get(|| async { big_body() }))
        .route("/echo", post(|body: axum::body::Bytes| async { body }))
        .route(
            "/later",
            get(|| async {
                tokio::task::yield_now().await;
                "later"
            }),
        )
        .route("/panic", get(|| async { explode() }))
        .route(
            "/panic/later",
            get(|| async {
                tokio::task::yield_now().await;
                explode()
            }),
        )
        .route(
            // The first frame is on its way when the next one panics.
            "/panic/body",
            get(|| async {
                let frames = futures_util::stream::unfold(8 * 1024, |size| async move {
                    if size == 0 {
                        tokio::task::yield_now().await;
                        explode();
                    }
                    Some((Ok::<_, std::convert::Infallible>(vec![0_u8; size]), 0))
                });
                axum::body::Body::from_stream(frames)
            }),
        )
        .route(
            // Every frame is waited for: the header-first modes flush.
            "/frames",
            get(|| async {
                let frames = futures_util::stream::unfold(0, |start| async move {
                    tokio::task::yield_now().await;
                    let body = frames_body();
                    let frame = body.get(start..start + 20 * 1024)?.to_vec();
                    Some((Ok::<_, std::convert::Infallible>(frame), start + 20 * 1024))
                });
                axum::body::Body::from_stream(frames)
            }),
        )
}

fn wire(method: &str, path: &str, headers: &str) -> Vec<u8> {
    wire_to(APP, method, path, headers)
}

fn wire_to(app: &str, method: &str, path: &str, headers: &str) -> Vec<u8> {
    let json = format!(
        r#"{{"v":1,"method":"{method}","path":"{path}","headers":{{{headers}}},"app":"{app}"}}"#
    );
    let mut wire = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(json.as_bytes());
    wire
}

/// The header JSON and the body of a wire response.
fn split(wire: &[u8]) -> (&str, &[u8]) {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&wire[4..4 + len]).expect("a JSON header");
    (json, &wire[4 + len..])
}

/// The status and body of a wire response.
fn decode(wire: &[u8]) -> (u16, &[u8]) {
    let (json, body) = split(wire);
    let at = json.find(r#""status":"#).expect("a status") + 9;
    let status = json[at..at + 3].parse().expect("a status code");
    (status, body)
}

// ── the Java objects ────────────────────────────────────────────────────

/// `OutputStream`, `Consumer<byte[]>` and `CompletableFuture<byte[]>`:
/// records what it was given.
#[derive(Default)]
struct Sink {
    bytes: Mutex<Vec<u8>>,
    /// The class thrown by every call.
    throws: Option<&'static str>,
}

impl Sink {
    fn bytes(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl JavaObject for Sink {
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        if let Some(class) = self.throws {
            return Err(class);
        }
        let data = match method {
            "write([BII)V" => {
                let (off, len) = (args.int(1), args.int(2));
                args.bytes(0)[off..off + len].to_vec()
            }
            "write([B)V" | "accept(Ljava/lang/Object;)V" | "complete(Ljava/lang/Object;)Z" => {
                args.bytes(0)
            }
            "flush()V" => Vec::new(),
            other => panic!("unexpected {other}"),
        };
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(data);
        Ok(1)
    }
}

/// `InputStream`: one entry per `read`, then EOF.
struct Source(Mutex<VecDeque<Vec<u8>>>);

impl Source {
    fn of(reads: usize, size: usize) -> Arc<Self> {
        Arc::new(Self(Mutex::new(vec![vec![b'u'; size]; reads].into())))
    }
}

impl JavaObject for Source {
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        if method == "close()V" {
            return Ok(0);
        }
        assert_eq!(method, "read([B)I");
        let next = self.0.lock().expect("reads").pop_front();
        Ok(next.map_or(-1, |chunk| {
            args.fill(0, &chunk);
            jint::try_from(chunk.len()).expect("a small chunk")
        }))
    }
}

// ── one native call per mode ────────────────────────────────────────────

/// What Java observed of one dispatch.
#[derive(Debug, Default)]
struct Outcome {
    /// The returned `byte[]`, or what the header consumer / future got.
    wire: Option<Vec<u8>>,
    thrown: Option<String>,
    /// What the `OutputStream` got, and how often it was written or flushed.
    body: Vec<u8>,
    writes: usize,
    /// Times the header consumer / `complete()` was called.
    notified: usize,
    closed: usize,
}

impl Outcome {
    fn status(&self) -> Option<u16> {
        self.wire.as_deref().map(|wire| decode(wire).0)
    }

    /// The whole response body: the wire's own plus the streamed one.
    fn whole_body(&self) -> Vec<u8> {
        let mut body = self
            .wire
            .as_deref()
            .map_or_else(Vec::new, |wire| decode(wire).1.to_vec());
        body.extend_from_slice(&self.body);
        body
    }
}

fn sync(request: &[u8]) -> Outcome {
    let native = symbol!(super::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchBytes0
        as (jbyteArray, jint) -> jbyteArray);
    let (wire, thrown) = jvm::native_call(|env| {
        let array = jvm::local_bytes(env, request);
        let len = jint::try_from(request.len()).unwrap();
        jvm::contents(native(env, ptr::null_mut(), array, len))
    });
    Outcome {
        wire,
        thrown,
        ..Outcome::default()
    }
}

/// `dispatchStreaming` / `dispatchStreamingWithHeader`.
fn streaming(request: &[u8], with_header: bool, sink: Sink) -> Outcome {
    let sink = Arc::new(sink);
    let header = Arc::new(Sink::default());
    let (mut consumer_id, mut out_id) = (0, 0);
    let (wire, thrown) = jvm::native_call(|env| {
        let array = jvm::local_bytes(env, request);
        let (out, id) = jvm::local(env, &sink);
        out_id = id;
        if with_header {
            let native = symbol!(crate::jni_impl_streaming_header::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchStreamingWithHeader
                as (jbyteArray, jobject, jobject));
            let (consumer, id) = jvm::local(env, &header);
            consumer_id = id;
            native(env, ptr::null_mut(), array, consumer, out);
            return None;
        }
        let native = symbol!(super::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchStreaming
            as (jbyteArray, jobject) -> jbyteArray);
        jvm::contents(native(env, ptr::null_mut(), array, out))
    });
    let notified = jvm::attempts(consumer_id, "accept(Ljava/lang/Object;)V");
    Outcome {
        wire: wire.or_else(|| Some(header.bytes()).filter(|h| !h.is_empty())),
        thrown,
        body: sink.bytes(),
        writes: jvm::attempts(out_id, "write([BII)V") + jvm::attempts(out_id, "flush()V"),
        notified,
        ..Outcome::default()
    }
}

/// `dispatchFullStreaming` / `dispatchFullStreamingWithHeader`, waiting for
/// the request producer.
fn bidirectional<T: JavaObject + 'static>(
    request: &[u8],
    with_header: bool,
    source: &Arc<T>,
) -> Outcome {
    let (outcome, source_id) = upload(request, with_header, source);
    wait_until("the input stream is released", || {
        jvm::pinned(source_id) == 0
    });
    outcome
}

/// [`bidirectional`] as Java sees it return, and the ID of its input stream.
fn upload<T: JavaObject + 'static>(
    request: &[u8],
    with_header: bool,
    source: &Arc<T>,
) -> (Outcome, usize) {
    let sink = Arc::new(Sink::default());
    let header = Arc::new(Sink::default());
    let (mut consumer_id, mut source_id) = (0, 0);
    let (wire, thrown) = jvm::native_call(|env| {
        let array = jvm::local_bytes(env, request);
        let (out, _) = jvm::local(env, &sink);
        let (input, id) = jvm::local(env, source);
        source_id = id;
        if with_header {
            let native = symbol!(crate::jni_impl_streaming_header::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchFullStreamingWithHeader
                as (jbyteArray, jobject, jobject, jobject));
            let (consumer, id) = jvm::local(env, &header);
            consumer_id = id;
            native(env, ptr::null_mut(), array, consumer, input, out);
            return None;
        }
        let native = symbol!(super::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchFullStreaming
            as (jbyteArray, jobject, jobject) -> jbyteArray);
        jvm::contents(native(env, ptr::null_mut(), array, input, out))
    });
    let outcome = Outcome {
        wire: wire.or_else(|| Some(header.bytes()).filter(|h| !h.is_empty())),
        thrown,
        body: sink.bytes(),
        notified: jvm::attempts(consumer_id, "accept(Ljava/lang/Object;)V"),
        closed: jvm::attempts(source_id, "close()V"),
        ..Outcome::default()
    };
    (outcome, source_id)
}

/// The natives that may complete a `CompletableFuture` later.
#[derive(Clone, Copy)]
enum Entry {
    /// `AsyncDispatch.dispatch0`
    Spawn,
    /// `AsyncDispatch.dispatchPollFirst0`
    PollFirst,
    /// `AsyncDispatch.dispatchOnEventLoop0`
    EventLoop,
}

const ENTRIES: [Entry; 3] = [Entry::Spawn, Entry::PollFirst, Entry::EventLoop];

impl Entry {
    /// The wire returned at once, or the token that cancels the dispatch (`0`:
    /// it has none).
    fn call(
        self,
        env: *mut JNIEnv,
        future: jobject,
        request: jbyteArray,
    ) -> (Option<Vec<u8>>, jlong) {
        let class = ptr::null_mut();
        let answer = match self {
            Self::Spawn => {
                let native = symbol!(super::async_dispatch::Java_com_devfive_vespera_bridge_AsyncDispatch_dispatch0
                    as (jobject, jbyteArray) -> jlong);
                return (None, native(env, class, future, request));
            }
            Self::PollFirst => {
                let native = symbol!(super::park::Java_com_devfive_vespera_bridge_AsyncDispatch_dispatchPollFirst0
                    as (jobject, jbyteArray) -> jbyteArray);
                native(env, class, future, request)
            }
            Self::EventLoop => {
                let native = symbol!(super::park::Java_com_devfive_vespera_bridge_AsyncDispatch_dispatchOnEventLoop0
                    as (jobject, jbyteArray) -> jbyteArray);
                native(env, class, future, request)
            }
        };
        let answer = jvm::contents(answer);
        match answer.as_deref().map(<[u8; 8]>::try_from) {
            Some(Ok(token)) => (None, jlong::from_be_bytes(token)),
            _ => (answer, 0),
        }
    }
}

/// A dispatch through `entry` (`None` = a `null` request), waiting for the
/// worker.
fn future(request: Option<&[u8]>, entry: Entry) -> Outcome {
    let future = Arc::new(Sink::default());
    let mut future_id = 0;
    let (wire, thrown) = jvm::native_call(|env| {
        let array = request.map_or(ptr::null_mut(), |bytes| jvm::local_bytes(env, bytes));
        let (completable, id) = jvm::local(env, &future);
        future_id = id;
        entry.call(env, completable, array).0
    });
    wait_until("the task ends", || {
        let runtime = super::runtime().expect("the shared runtime");
        runtime.handle().metrics().num_alive_tasks() == 0
    });
    assert_eq!(jvm::pinned(future_id), 0, "a leaked future");
    Outcome {
        wire: wire.or_else(|| Some(future.bytes()).filter(|w| !w.is_empty())),
        thrown,
        notified: jvm::attempts(future_id, "complete(Ljava/lang/Object;)Z"),
        ..Outcome::default()
    }
}

fn direct(request: &[u8], capacity: usize) -> Outcome {
    let native = symbol!(super::direct::Java_com_devfive_vespera_bridge_VesperaBridge_dispatchDirect0
        as (jobject, jint, jobject) -> jint);
    let mut input = request.to_vec();
    let mut out = vec![0; capacity];
    let (written, thrown) = jvm::native_call(|env| {
        let len = jint::try_from(input.len()).unwrap();
        let in_buf = jvm::local_direct(env, &mut input);
        let out_buf = jvm::local_direct(env, &mut out);
        native(env, ptr::null_mut(), in_buf, len, out_buf)
    });
    out.truncate(usize::try_from(written).unwrap_or(0));
    Outcome {
        wire: Some(out).filter(|wire| !wire.is_empty()),
        thrown,
        ..Outcome::default()
    }
}

/// The address and length Java passes for a pooled direct buffer.
fn region(buf: &mut [u8]) -> (jlong, jint) {
    let address = buf.as_mut_ptr().expose_provenance();
    (address.try_into().unwrap(), buf.len().try_into().unwrap())
}

/// `DirectStash.dispatchResumableAt0`, then `fetchAt0` for as long as the
/// response asks for a larger buffer.  An overflow may leave the stash's
/// sweeper on the runtime: no [`future`] after it.
fn pooled(request: &[u8], capacity: usize) -> Outcome {
    let dispatch = symbol!(super::direct_stash::Java_com_devfive_vespera_bridge_DirectStash_dispatchResumableAt0
        as (jlong, jint, jlong, jint) -> jint);
    let fetch = symbol!(super::direct_stash::Java_com_devfive_vespera_bridge_DirectStash_fetchAt0
        as (jlong, jlong, jint) -> jint);
    let mut input = request.to_vec();
    let mut out = vec![0; capacity];
    let (written, thrown) = jvm::native_call(|env| {
        let (in_at, in_len) = region(&mut input);
        let (at, len) = region(&mut out);
        let mut written = dispatch(env, ptr::null_mut(), in_at, in_len, at, len);
        let token = jlong::from_be_bytes(out[..8].try_into().unwrap());
        while written < 0 && written != jint::MIN {
            out.resize(usize::try_from(written.unsigned_abs()).unwrap(), 0);
            let (at, len) = region(&mut out);
            written = fetch(env, ptr::null_mut(), token, at, len);
        }
        written
    });
    out.truncate(usize::try_from(written).unwrap_or(0));
    Outcome {
        wire: Some(out).filter(|wire| !wire.is_empty()),
        thrown,
        ..Outcome::default()
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}: never");
        std::thread::yield_now();
    }
}

/// One mode with one request, and its healthy answer.
struct Case<'a> {
    name: &'static str,
    dispatch: Box<dyn Fn() -> Outcome + 'a>,
    status: u16,
    /// `None`: not checked (a synthesized error body).
    body: Option<&'a [u8]>,
}

struct Requests {
    ok: Vec<u8>,
    later: Vec<u8>,
    big: Vec<u8>,
    frames: Vec<u8>,
    /// `/echo` of a declared 64-byte / an undeclared body.
    small: Vec<u8>,
    large: Vec<u8>,
    big_body: Vec<u8>,
    frames_body: Vec<u8>,
    small_body: Vec<u8>,
    large_body: Vec<u8>,
}

impl Requests {
    fn new() -> Self {
        Self {
            ok: wire("GET", "/ok", ""),
            later: wire("GET", "/later", ""),
            big: wire("GET", "/big", ""),
            frames: wire("GET", "/frames", ""),
            small: wire("POST", "/echo", r#""content-length":"64""#),
            large: wire("POST", "/echo", ""),
            big_body: big_body(),
            frames_body: frames_body(),
            small_body: vec![b'u'; 64],
            large_body: vec![b'u'; 6 * 4096],
        }
    }

    fn cases(&self) -> Vec<Case<'_>> {
        fn case<'a>(
            name: &'static str,
            body: &'a [u8],
            dispatch: impl Fn() -> Outcome + 'a,
        ) -> Case<'a> {
            Case {
                name,
                dispatch: Box::new(dispatch),
                status: 200,
                body: Some(body),
            }
        }
        let mut rejected = case("async rejected", b"", || future(None, Entry::Spawn));
        (rejected.status, rejected.body) = (400, None);
        let stream = |request, header| streaming(request, header, Sink::default());
        vec![
            case("sync", b"ok", || sync(&self.ok)),
            case("direct", b"ok", || direct(&self.ok, 4096)),
            case("async", b"ok", || future(Some(&self.ok), Entry::Spawn)),
            rejected,
            // The body goes into the array from where the handler left it.
            case("sync 100 KiB", &self.big_body, || sync(&self.big)),
            case("async 100 KiB", &self.big_body, || {
                future(Some(&self.big), Entry::Spawn)
            }),
            case("poll-first 100 KiB", &self.big_body, || {
                future(Some(&self.big), Entry::PollFirst)
            }),
            case("poll-first ready", b"ok", || {
                future(Some(&self.ok), Entry::PollFirst)
            }),
            case("poll-first pending", b"later", || {
                future(Some(&self.later), Entry::PollFirst)
            }),
            case("event loop ready", b"ok", || {
                future(Some(&self.ok), Entry::EventLoop)
            }),
            case("event loop pending", b"later", || {
                future(Some(&self.later), Entry::EventLoop)
            }),
            case("streaming", b"ok", move || stream(&self.ok, false)),
            case("streaming header", b"ok", move || stream(&self.ok, true)),
            case("streaming 100 KiB", &self.big_body, move || {
                stream(&self.big, true)
            }),
            case("streaming frames", &self.frames_body, move || {
                stream(&self.frames, true)
            }),
            case("bidirectional", &self.small_body, || {
                bidirectional(&self.small, false, &Source::of(1, 64))
            }),
            case("bidirectional header", &self.small_body, || {
                bidirectional(&self.small, true, &Source::of(1, 64))
            }),
            case("bidirectional producer", &self.large_body, || {
                bidirectional(&self.large, true, &Source::of(6, 4096))
            }),
        ]
    }
}

impl Case<'_> {
    /// Whether [`future`] dispatches it, which waits until no task is alive.
    fn waits_for_every_task(&self) -> bool {
        ["async", "poll-first", "event loop"]
            .iter()
            .any(|entry| self.name.starts_with(entry))
    }

    /// What is wrong with the answer of a dispatch nothing failed in.
    fn unhealthy(&self, outcome: &Outcome) -> Option<String> {
        let answered = outcome.status() == Some(self.status) && outcome.thrown.is_none();
        let complete = self.body.is_none_or(|body| outcome.whole_body() == body);
        (!answered || !complete).then(|| {
            format!(
                "status {:?}, thrown {:?}, {} body bytes",
                outcome.status(),
                outcome.thrown,
                outcome.whole_body().len()
            )
        })
    }
}

// ── native threads ──────────────────────────────────────────────────────

/// Run `calls` daemon callbacks on a new native thread and wait for its end.
fn native_thread(calls: usize) -> Vec<Result<(), jni::errors::Error>> {
    std::thread::spawn(move || {
        // SAFETY: the fake VM lives as long as the process.
        let vm = unsafe { jni::JavaVM::from_raw(jvm::vm()) };
        let call = |env: LocalEnv<'_>| assert!(!env.raw().is_null());
        (0..calls)
            .map(|_| crate::daemon_env::with_cached_daemon_raw_env(&vm, call))
            .collect()
    })
    .join()
    .expect("no panic")
}

/// A native thread is attached once, by its first callback, and detached when
/// it exits; a Java thread (attached by the JVM) never is.
#[test]
fn a_native_thread_is_attached_once_and_detached_when_it_exits() {
    if !in_child("a_native_thread_is_attached_once_and_detached_when_it_exits") {
        return;
    }
    let calls = jvm::calls_during(|| assert!(native_thread(3).iter().all(Result::is_ok)));
    let checks = if cfg!(debug_assertions) {
        "ExceptionCheck*3 "
    } else {
        ""
    };
    assert_eq!(
        calls,
        format!("AttachCurrentThreadAsDaemon*1 DetachCurrentThread*1 {checks}GetEnv*3")
    );
    // A refused attach (the JVM is shutting down) is an error, not a stray
    // detach later; the next call tries again.
    jvm::fail_nth(0, 0);
    let results = native_thread(2);
    assert_eq!(jvm::take_fault(), Some("AttachCurrentThreadAsDaemon"));
    assert!(results[0].is_err() && results[1].is_ok(), "{results:?}");
    let ((), thrown) = jvm::native_call(|_| {
        // SAFETY: as in `native_thread`.
        let vm = unsafe { jni::JavaVM::from_raw(jvm::vm()) };
        crate::daemon_env::with_cached_daemon_raw_env(&vm, |_| ()).expect("a Java thread's env");
    });
    assert_eq!(thrown, None);
    assert_eq!(jvm::attached_daemons(), 0);
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// `DetachCurrentThread` may block until every starting Java thread reached a
/// safepoint, so an exiting thread must not call it while it holds what a
/// starting thread needs: the Windows loader lock, which older standard
/// libraries (Rust 1.88, our MSRV) hold around `thread_local!` destructors.
/// Stand-in for the safepoint: a detach that waits for a thread started from
/// inside it.
#[test]
fn an_exiting_thread_detaches_where_other_threads_can_start() {
    if !in_child("an_exiting_thread_detaches_where_other_threads_can_start") {
        return;
    }
    let (report, started) = std::sync::mpsc::channel();
    jvm::on_detach(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(()));
        let _ = report.send(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    });
    assert!(native_thread(1).iter().all(Result::is_ok));
    assert_eq!(
        started.recv_timeout(Duration::from_secs(60)),
        Ok(true),
        "no thread could start while an exiting one was detaching"
    );
}

// ── the budgets ─────────────────────────────────────────────────────────

/// One dispatch once the per-thread arrays fit the traffic.  The debug
/// assertions of a test build add a `GetArrayLength` per request array and an
/// `ExceptionCheck` per callback that starts with a `GetEnv`.
const BUDGETS: &str = "\
sync: GetArrayLength*1 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*1
direct: GetDirectBufferAddress*2 GetDirectBufferCapacity*2
async: CallBooleanMethodA*1 DeleteGlobalRef*1 DeleteLocalRef*1 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 GetEnv*1 NewByteArray*1 NewGlobalRef*1 SetByteArrayRegion*1
async rejected: CallBooleanMethodA*1 DeleteLocalRef*1 ExceptionCheck*2 NewByteArray*1 SetByteArrayRegion*1
sync 100 KiB: GetArrayLength*1 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*2
async 100 KiB: CallBooleanMethodA*1 DeleteGlobalRef*1 DeleteLocalRef*1 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 GetEnv*1 NewByteArray*1 NewGlobalRef*1 SetByteArrayRegion*2
poll-first 100 KiB: GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*2
poll-first ready: GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*1
poll-first pending: CallBooleanMethodA*1 DeleteGlobalRef*1 DeleteLocalRef*1 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 GetEnv*1 NewByteArray*1 NewGlobalRef*1 SetByteArrayRegion*1
event loop ready: GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*1
event loop pending: CallBooleanMethodA*1 DeleteGlobalRef*1 DeleteLocalRef*1 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 GetEnv*1 NewByteArray*2 NewGlobalRef*1 SetByteArrayRegion*2
streaming: CallVoidMethodA*1 ExceptionCheck*1 GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*2
streaming header: CallVoidMethodA*2 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*2
streaming 100 KiB: CallVoidMethodA*2 ExceptionCheck*2 GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 NewLocalRef*1 SetByteArrayRegion*2
streaming frames: CallVoidMethodA*8 ExceptionCheck*8 GetArrayLength*2 GetByteArrayRegion*1 NewByteArray*1 SetByteArrayRegion*4
bidirectional: CallIntMethodA*2 CallVoidMethodA*2 DeleteGlobalRef*1 ExceptionCheck*6 GetArrayLength*2 GetByteArrayRegion*2 GetEnv*2 NewByteArray*1 NewGlobalRef*1 SetByteArrayRegion*2
bidirectional header: CallIntMethodA*2 CallVoidMethodA*3 DeleteGlobalRef*1 ExceptionCheck*7 GetArrayLength*2 GetByteArrayRegion*2 GetEnv*2 NewByteArray*1 NewGlobalRef*1 SetByteArrayRegion*2
bidirectional producer: CallIntMethodA*7 CallVoidMethodA*3 DeleteGlobalRef*2 ExceptionCheck*17 GetArrayLength*2 GetByteArrayRegion*7 GetEnv*7 NewByteArray*1 NewGlobalRef*2 SetByteArrayRegion*2
";

#[test]
#[cfg_attr(not(debug_assertions), ignore = "BUDGETS are those of a debug build")]
fn every_mode_makes_exactly_these_jni_calls() {
    if !in_child("every_mode_makes_exactly_these_jni_calls") {
        return;
    }
    let mut report = String::new();
    let requests = Requests::new();
    for case in requests.cases() {
        // An array the case before left too large is dropped after 8 dispatches.
        for _ in 0..12 {
            assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
        }
        let calls = jvm::calls_during(|| {
            assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
        });
        // Whether the worker that answers was attached before is up to Tokio.
        let calls = calls.replace("AttachCurrentThreadAsDaemon*1 ", "");
        let _ = writeln!(report, "{}: {calls}", case.name);
    }
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
    assert!(report == BUDGETS, "changed budgets:\n{report}");
}

/// The default mode of small requests, a fetched overflow included.
#[test]
fn a_pooled_direct_dispatch_makes_no_jni_call() {
    if !in_child("a_pooled_direct_dispatch_makes_no_jni_call") {
        return;
    }
    let requests = Requests::new();
    for (request, body) in [
        (&requests.ok, &b"ok"[..]),
        (&requests.big, &requests.big_body),
    ] {
        let calls = jvm::calls_during(|| {
            let outcome = pooled(request, 4096);
            assert_eq!(
                (outcome.status(), outcome.thrown.as_deref()),
                (Some(200), None)
            );
            assert!(outcome.whole_body() == body);
        });
        assert_eq!(calls, "");
    }
}

// ── every JNI failure ───────────────────────────────────────────────────

/// Run `case` once per fallible JNI call it makes, with the heap exhausted
/// from that call on (for a while when a worker answers: it waits for memory;
/// first of all, before anything was resolved and cached), with that call
/// failing alone, and with one allocation more, and note what broke.
fn survive_every_fault(case: &Case<'_>, problems: &mut Vec<String>) {
    let by_worker =
        matches!(case.name, "async" | "async 100 KiB") || case.name.ends_with("pending");
    for more in [if by_worker { 6 } else { u32::MAX }, 0, 1] {
        for n in 0.. {
            jvm::fail_nth(n, more);
            let outcome = (case.dispatch)();
            let hit = jvm::take_fault();
            let at = format!("{}: call {n} ({hit:?}) + {more} failing", case.name);
            println!(
                "{at}: {:?} {:?}, notified {}, closed {}",
                outcome.status(),
                outcome.thrown,
                outcome.notified,
                outcome.closed
            );
            let mut check = |fine: bool, problem: &str| {
                if !fine {
                    problems.push(format!("{at}: {problem}: {:?}", outcome.thrown));
                }
            };
            let violations = jvm::take_violations();
            check(violations.is_empty(), &violations.join(", "));
            check(jvm::foreign_locals() == 0, "leaked local refs");
            let (strong, weak) = jvm::pinned_arrays();
            check(strong + weak <= 2, "leaked arrays");
            check(outcome.notified <= 1, "notified twice");
            check(outcome.closed <= 1, "closed twice");
            // `complete()` threw: Java's own failure, after it was reached.
            let threw = hit == Some("CallBooleanMethodA");
            check(
                outcome.wire.is_some() || outcome.thrown.is_some() || threw,
                "neither a response nor an exception",
            );
            check(
                matches!(outcome.thrown.as_deref(), None | Some(OOM | ABORTED | IO)),
                "an undocumented exception",
            );
            // A success without an exception is a complete one.
            check(
                outcome.status() != Some(200)
                    || outcome.thrown.is_some()
                    || case.unhealthy(&outcome).is_none(),
                "a truncated 200",
            );
            let next = case.unhealthy(&(case.dispatch)());
            check(next.is_none(), &format!("the next dispatch: {next:?}"));
            if hit.is_none() {
                break;
            }
        }
    }
}

fn every_mode_survives_every_jni_failure() {
    let mut problems = Vec::new();
    let requests = Requests::new();
    for case in requests.cases() {
        survive_every_fault(&case, &mut problems);
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_jni_failure_is_answered() {
    if in_child("every_jni_failure_is_answered") {
        every_mode_survives_every_jni_failure();
    }
}

/// The same while the method cache cannot be resolved, whichever class it
/// fails at: every callback looks its method up by name.
#[test]
fn every_jni_failure_is_answered_through_the_by_name_fallbacks() {
    if !in_child("every_jni_failure_is_answered_through_the_by_name_fallbacks") {
        return;
    }
    for class in [
        "java/io/InputStream",
        "java/io/OutputStream",
        "java/util/function/Consumer",
        "java/util/concurrent/CompletableFuture",
    ] {
        jvm::hide_class(Some(class));
        every_mode_survives_every_jni_failure();
    }
    // A failed resolution is not for ever: the next dispatch tries again.
    jvm::hide_class(None);
    let request = wire("GET", "/ok", "");
    let lookups = || {
        let calls = jvm::calls_during(|| {
            streaming(&request, true, Sink::default());
        });
        calls.contains("GetMethodID")
    };
    assert_eq!([lookups(), lookups()], [true, false]);
}

// ── panics ──────────────────────────────────────────────────────────────

/// The panic `500`, or the abort of a response that is already on its way: also
/// for a payload whose own `Drop` panics.
#[test]
fn every_mode_answers_a_handler_panic() {
    if !in_child("every_mode_answers_a_handler_panic") {
        return;
    }
    let mut wrong = String::new();
    for path in ["/panic", "/panic/later", "/panic/body"] {
        let request = wire("GET", path, "");
        let stream = |header| streaming(&request, header, Sink::default());
        let both_ways = |header| bidirectional(&request, header, &Source::of(1, 64));
        for (mode, outcome) in [
            ("sync", sync(&request)),
            ("direct", direct(&request, 1 << 16)),
            ("async", future(Some(&request), Entry::Spawn)),
            ("poll-first", future(Some(&request), Entry::PollFirst)),
            ("event loop", future(Some(&request), Entry::EventLoop)),
            ("streaming", stream(false)),
            ("streaming header", stream(true)),
            ("bidirectional", both_ways(false)),
            ("bidirectional header", both_ways(true)),
            ("direct pooled", pooled(&request, 4096)),
        ] {
            let streams = mode.starts_with("streaming") || mode.starts_with("bidirectional");
            let aborted = streams && path == "/panic/body";
            let header = outcome.wire.as_deref().map_or("", |wire| split(wire).0);
            if outcome.thrown.as_deref() != aborted.then_some(ABORTED)
                || header.contains(r#""panicked":"true""#) == aborted
            {
                let _ = writeln!(wrong, "{path} {mode}: {:?} {header}", outcome.thrown);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// `System.loadLibrary` fails; nothing unwinds into the JVM.
#[test]
fn a_panicking_app_factory_fails_the_load() {
    if !in_child("a_panicking_app_factory_fails_the_load") {
        return;
    }
    let loaded = failing_library::JNI_OnLoad(super::LoadingVm(jvm::vm()), ptr::null_mut());
    assert_eq!(loaded, jni::sys::JNI_ERR);
}

/// A handler that calls back into Java finds the JVM before the first
/// dispatch, whatever that one's mode is.
#[test]
fn loading_the_library_hands_the_jvm_to_the_jni_crate() {
    if !in_child("loading_the_library_hands_the_jvm_to_the_jni_crate") {
        return;
    }
    super::mark_jni_loaded(super::LoadingVm(ptr::null_mut()));
    assert!(jni::JavaVM::singleton().is_err());
    super::mark_jni_loaded(super::LoadingVm(jvm::vm()));
    let vm = jni::JavaVM::singleton().expect("the JVM that loaded the library");
    assert_eq!(vm.get_raw(), jvm::vm());
}

/// An `OutputStream` that throws (a disconnected client) aborts the response,
/// and is not written to again.
#[test]
fn a_throwing_output_stream_aborts_the_response() {
    if !in_child("a_throwing_output_stream_aborts_the_response") {
        return;
    }
    let frames = wire("GET", "/frames", "");
    // Without a header callback nothing was committed yet: a clean `500`.
    // An older bridge JAR has no `ABORTED`: the plain exception then.
    for (with_header, hidden, thrown) in [
        (false, None, None),
        (true, None, Some(ABORTED)),
        (true, Some(ABORTED), Some(IO)),
    ] {
        jvm::hide_class(hidden);
        let broken = Sink {
            throws: Some(IO),
            ..Sink::default()
        };
        let outcome = streaming(&frames, with_header, broken);
        assert_eq!(outcome.thrown.as_deref(), thrown);
        assert_eq!(outcome.status(), Some(if with_header { 200 } else { 500 }));
        assert_eq!(outcome.writes, 1);
    }
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// An array above 64 KiB is only kept weakly: once the collector took it, the
/// next dispatch starts over with a new one.
#[test]
fn a_collected_array_is_replaced() {
    if !in_child("a_collected_array_is_replaced") {
        return;
    }
    let requests = Requests::new();
    let cases = requests.cases();
    for name in ["streaming 100 KiB", "bidirectional producer"] {
        let case = cases.iter().find(|case| case.name == name).expect("a case");
        for _ in 0..3 {
            assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{name}");
            jvm::collect_garbage();
        }
    }
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

#[path = "jni_impl_callback_tests.rs"]
mod callbacks;
#[path = "jni_impl_race_tests.rs"]
mod races;
#[cfg(feature = "ws")]
#[path = "jni_impl_ws_tests.rs"]
mod websockets;
