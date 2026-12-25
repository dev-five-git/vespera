//! Races between the threads of the dispatches (a child of `protocol_tests`):
//! the worker that completes a future against a cancel and against the
//! shutdown that drops its task, a request producer that outlives its
//! dispatch, and Java threads that come and go while the collector runs.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::*;

const RACES: &str = "races";

/// The producer of `/started` is in the `read` that does not return.
static PARKED: AtomicBool = AtomicBool::new(false);

fn router() -> vespera_inprocess::Router {
    vespera_inprocess::Router::new()
        .route("/never", get(std::future::pending::<()>))
        .route(
            // Reads past the inline pulls, then answers without the rest.
            "/started",
            post(|body: axum::body::Body| async {
                let mut frames = body.into_data_stream();
                for _ in 0..4 {
                    let _ = futures_util::StreamExt::next(&mut frames).await;
                }
                while !PARKED.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                "started"
            }),
        )
}

fn in_racing_child(test: &str) -> bool {
    let child = in_child(&format!("races::{test}"));
    if child {
        vespera_inprocess::register_app_named(RACES, router);
    }
    child
}

// ── futures ─────────────────────────────────────────────────────────────

/// A `CompletableFuture`: the status of every completion, and how many
/// in-flight slots were taken at that moment.
#[derive(Default)]
struct Watched(Mutex<Vec<(u16, usize)>>);

impl JavaObject for Watched {
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        assert_eq!(method, "complete(Ljava/lang/Object;)Z");
        let answer = (decode(&args.bytes(0)).0, crate::jni_impl::async_in_flight());
        self.0.lock().unwrap().push(answer);
        Ok(1)
    }
}

/// A dispatch that was begun.
struct Started {
    future: Arc<Watched>,
    future_id: usize,
    /// Cancels it (0 = answered already).
    token: jlong,
    /// The wire a poll-first one returned at once.
    inline: Option<Vec<u8>>,
}

fn start(request: &[u8], entry: Entry) -> Started {
    let (started, thrown) = try_start(request, entry);
    assert_eq!(thrown, None);
    started
}

/// [`start`], and what the native threw.
fn try_start(request: &[u8], entry: Entry) -> (Started, Option<String>) {
    let future = Arc::new(Watched::default());
    let ((future_id, (inline, token)), thrown) = jvm::native_call(|env| {
        let array = jvm::local_bytes(env, request);
        let (completable, id) = jvm::local(env, &future);
        (id, entry.call(env, completable, array))
    });
    let started = Started {
        future,
        future_id,
        token,
        inline,
    };
    (started, thrown)
}

impl Started {
    /// Waits for its one answer: the status, and the slots taken when it came.
    /// Once the future is released nothing can complete it any more.
    fn answer(&self) -> (u16, usize) {
        wait_until("an answer", || {
            self.inline.is_some() || !self.future.0.lock().unwrap().is_empty()
        });
        wait_until("the future is released", || {
            jvm::pinned(self.future_id) == 0
        });
        let mut answers = self.future.0.lock().unwrap().clone();
        answers.extend(self.inline.as_deref().map(|wire| (decode(wire).0, 0)));
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers[0]
    }
}

/// `AsyncDispatch.cancel0`: whether the dispatch was still running.
fn cancel(token: jlong) -> bool {
    let native = symbol!(super::super::async_dispatch::Java_com_devfive_vespera_bridge_AsyncDispatch_cancel0
        as (jlong) -> jni::sys::jboolean);
    jvm::native_call(|env| native(env, ptr::null_mut(), token)).0
}

/// `VesperaBridge.shutdown0`.
pub(super) fn shutdown(millis: jlong) -> bool {
    let native = symbol!(super::super::config::Java_com_devfive_vespera_bridge_VesperaBridge_shutdown0
        as (jlong) -> jni::sys::jboolean);
    jvm::native_call(|env| native(env, ptr::null_mut(), millis)).0
}

fn assert_nothing_left() {
    assert_eq!(crate::jni_impl::async_in_flight(), 0);
    wait_until("the workers are done", || jvm::foreign_locals() == 0);
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// The shutdown drops the task of a dispatch that never ends: a `503`, and an
/// inline continuation of the future finds the slot free already.
fn shutdown_answers_a_pending_dispatch(entry: Entry) {
    let pending = start(&wire_to(RACES, "GET", "/never", ""), entry);
    assert_eq!(crate::jni_impl::async_in_flight(), 1);
    assert!(shutdown(50));
    assert_eq!(pending.answer(), (503, 0));
    // One begun after it is answered before the call returns.
    let late = start(&wire("GET", "/ok", ""), entry);
    assert!(late.inline.is_some() || !late.future.0.lock().unwrap().is_empty());
    assert_eq!(late.answer(), (503, 0));
    assert_nothing_left();
}

#[test]
fn a_shutdown_answers_a_pending_async_dispatch() {
    if in_racing_child("a_shutdown_answers_a_pending_async_dispatch") {
        shutdown_answers_a_pending_dispatch(Entry::Spawn);
    }
}

#[test]
fn a_shutdown_answers_a_pending_poll_first_dispatch() {
    if in_racing_child("a_shutdown_answers_a_pending_poll_first_dispatch") {
        shutdown_answers_a_pending_dispatch(Entry::PollFirst);
    }
}

#[test]
fn a_shutdown_answers_a_pending_dispatch_of_an_event_loop() {
    if in_racing_child("a_shutdown_answers_a_pending_dispatch_of_an_event_loop") {
        shutdown_answers_a_pending_dispatch(Entry::EventLoop);
    }
}

/// A handler that waits for ever, and no memory to hand it over: the event loop
/// gets an error at once, and nothing of the dispatch is left.
#[test]
fn an_event_loop_never_waits_for_a_handler_it_cannot_hand_over() {
    if !in_racing_child("an_event_loop_never_waits_for_a_handler_it_cannot_hand_over") {
        return;
    }
    let never = wire_to(RACES, "GET", "/never", "");
    let mut failed = Vec::new();
    for n in 0.. {
        jvm::fail_nth(n, 0);
        let (started, thrown) = try_start(&never, Entry::EventLoop);
        let Some(call) = jvm::take_fault() else {
            assert!(cancel(started.token));
            assert_eq!(started.answer(), (503, 0));
            break;
        };
        let header = started.inline.as_deref().map_or("", |wire| split(wire).0);
        let ran = header.contains(r#""status":500"#) && header.contains(r#""handler_ran":"true""#);
        assert!(ran != (thrown.as_deref() == Some(OOM)), "{call}: {header}");
        assert_eq!((started.token, crate::jni_impl::async_in_flight()), (0, 0));
        assert_eq!(jvm::pinned(started.future_id), 0);
        failed.push(call);
    }
    assert_eq!(failed, ["NewByteArray", "GetJavaVM", "NewGlobalRef"]);
    assert_nothing_left();
}

/// A dispatch of an event loop made inside a Java callback, on the thread of
/// another dispatch or on a worker, is not polled there: a worker answers it.
#[test]
fn a_callback_never_polls_a_dispatch_of_an_event_loop() {
    if !in_racing_child("a_callback_never_polls_a_dispatch_of_an_event_loop") {
        return;
    }
    let started = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let (nested, ok) = (Arc::clone(&started), wire("GET", "/ok", ""));
    jvm::on_call(move |method| {
        // Once per callback: the nested ones have a `complete` as well, and it
        // may come after all the cases.
        let name = method.split('(').next().unwrap().to_owned();
        let mut nested = nested.lock().unwrap();
        nested
            .entry(name)
            .or_insert_with(|| Some(start(&ok, Entry::EventLoop)));
    });
    for case in Requests::new().cases() {
        assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
    }
    // The names stay: a `complete` that comes now starts no further one.
    let nested: Vec<_> = (started.lock().unwrap().iter_mut())
        .map(|(callback, dispatch)| (callback.clone(), dispatch.take().unwrap()))
        .collect();
    let callbacks: Vec<_> = nested
        .iter()
        .map(|(callback, _)| callback.as_str())
        .collect();
    let all = ["accept", "close", "complete", "flush", "read", "write"];
    assert_eq!(callbacks, all);
    for (callback, dispatch) in nested {
        assert!(dispatch.inline.is_none(), "{callback}: polled");
        assert_eq!(dispatch.answer().0, 200, "{callback}");
    }
    assert_nothing_left();
}

/// Dispatches begun, answered, cancelled and dropped while the runtime shuts
/// down: every future gets one answer.
#[test]
fn a_shutdown_in_the_middle_answers_every_future_once() {
    if !in_racing_child("a_shutdown_in_the_middle_answers_every_future_once") {
        return;
    }
    // The runtime is up when the race begins.
    let later = start(&wire("GET", "/later", ""), Entry::Spawn);
    assert_eq!(later.answer(), (200, 0));
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Vec<_> = (0..6_usize)
        .map(|first| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let never = wire_to(RACES, "GET", "/never", "");
                let later = wire("GET", "/later", "");
                let mut all = Vec::new();
                for n in first.. {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let request = if n % 4 == 0 { &never } else { &later };
                    let started = start(request, ENTRIES[n % 3]);
                    if n % 5 == 0 {
                        cancel(started.token);
                    }
                    all.push(started);
                }
                all
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    assert!(shutdown(100));
    std::thread::sleep(Duration::from_millis(20));
    stop.store(true, Ordering::SeqCst);
    for started in threads.into_iter().flat_map(|t| t.join().unwrap()) {
        let (status, _) = started.answer();
        assert!([200, 503].contains(&status), "{status}");
    }
    assert_nothing_left();
}

/// A cancel that comes just as the worker completes the future.
#[test]
fn a_cancel_racing_the_completion_answers_once() {
    if !in_racing_child("a_cancel_racing_the_completion_answers_once") {
        return;
    }
    let (tokens, cancels) = mpsc::channel();
    let canceller = std::thread::spawn(move || {
        for token in cancels {
            cancel(token);
            assert!(!cancel(token), "cancelled twice");
        }
    });
    let never = wire_to(RACES, "GET", "/never", "");
    let later = wire("GET", "/later", "");
    for n in 0..3000 {
        let entry = [Entry::Spawn, Entry::EventLoop][n / 8 % 2];
        let started = start(if n % 8 == 0 { &never } else { &later }, entry);
        for _ in 0..(n % 7) * 40 {
            std::hint::spin_loop();
        }
        tokens.send(started.token).unwrap();
        let (status, slots) = started.answer();
        assert!([200, 503].contains(&status), "{status}");
        assert_eq!(slots, 0, "its own slot");
    }
    drop(tokens);
    canceller.join().unwrap();
    assert_nothing_left();
}

// ── the per-thread arrays ───────────────────────────────────────────────

/// A Java object whose methods are one closure.
struct Java<F>(F);

impl<F> JavaObject for Java<F>
where
    F: Fn(&str, &Args) -> Result<jint, &'static str> + Send + Sync,
{
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        (self.0)(method, args)
    }
}

/// A producer is in a `read` that `close()` does not end when its dispatch
/// returns.  The next uploads of the thread never see what that `read` writes
/// in the end, nor does it see theirs.
#[test]
fn a_detached_producer_never_shares_its_array() {
    if !in_racing_child("a_detached_producer_never_shares_its_array") {
        return;
    }
    for with_header in [false, true] {
        let (release, released) = mpsc::channel::<()>();
        let (reads, released) = (AtomicUsize::new(0), Mutex::new(released));
        let written = Arc::new(AtomicBool::new(false));
        let late = Arc::clone(&written);
        let stuck = Java(move |method: &str, args: &Args| {
            if method == "close()V" {
                return Ok(0);
            }
            if reads.fetch_add(1, Ordering::SeqCst) < 5 {
                args.fill(0, &[b'x'; 4096]);
                return Ok(4096);
            }
            PARKED.store(true, Ordering::SeqCst);
            let _ = released.lock().unwrap().recv();
            PARKED.store(false, Ordering::SeqCst);
            assert!(args.bytes(0)[..4096] == [b'x'; 4096], "written to");
            args.fill(0, &[b'!'; 4096]);
            late.store(true, Ordering::SeqCst);
            Ok(4096)
        });
        let started = Instant::now();
        let request = wire_to(RACES, "POST", "/started", "");
        let (outcome, stuck_id) = upload(&request, with_header, &Arc::new(stuck));
        assert!(started.elapsed() > Duration::from_secs(1), "not detached");
        assert_eq!((outcome.status(), outcome.thrown), (Some(200), None));
        assert_eq!((&outcome.body[..], outcome.closed), (&b"started"[..], 1));
        for round in 0..4 {
            let body = vec![b'a' + round; 10_000];
            let left = Mutex::new(Some(body.clone()));
            let (release, written) = (release.clone(), Arc::clone(&written));
            let source = Java(move |method: &str, args: &Args| {
                if method == "close()V" {
                    return Ok(0);
                }
                let Some(body) = left.lock().unwrap().take() else {
                    return Ok(-1);
                };
                args.fill(0, &body);
                if round == 1 {
                    // The late `read` writes while this one is running.
                    release.send(()).unwrap();
                    wait_until("the late read", || written.load(Ordering::SeqCst));
                }
                Ok(jint::try_from(body.len()).unwrap())
            });
            let request = wire("POST", "/echo", "");
            let outcome = bidirectional(&request, with_header, &Arc::new(source));
            assert_eq!((outcome.status(), outcome.thrown), (Some(200), None));
            assert!(outcome.body == body, "round {round}: a shared array");
        }
        wait_until("the late producer ends", || jvm::pinned(stuck_id) == 0);
        let (strong, weak) = jvm::pinned_arrays();
        assert!(strong + weak <= 2, "{strong} + {weak} arrays");
    }
    assert_nothing_left();
}

/// Java threads that dispatch in every mode at once and exit: every answer is
/// right, and the next dispatch releases what they left.
#[test]
fn threads_that_come_and_go_leave_nothing_behind() {
    if !in_racing_child("threads_that_come_and_go_leave_nothing_behind") {
        return;
    }
    jvm::collect_every(61);
    for generation in 0..8 {
        let threads = (0..8).map(|thread| {
            std::thread::spawn(move || {
                let requests = Requests::new();
                let cases = requests.cases();
                for n in 0..2 * cases.len() {
                    // Every case, each thread at another one.
                    let case = &cases[(generation + thread + n * 5) % cases.len()];
                    if case.waits_for_every_task() {
                        let status = start(&requests.later, ENTRIES[n % 3]).answer().0;
                        assert_eq!(status, 200);
                    } else {
                        assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
                    }
                }
            })
        });
        for thread in threads.collect::<Vec<_>>() {
            thread.join().unwrap();
        }
    }
    assert_ne!(jvm::pinned_arrays(), (0, 0));
    assert_eq!(sync(&wire("GET", "/ok", "")).status(), Some(200));
    assert_eq!(jvm::pinned_arrays(), (0, 0));
    assert_nothing_left();
}
