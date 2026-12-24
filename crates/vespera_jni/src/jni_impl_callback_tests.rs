//! What may happen inside the Java callbacks of a dispatch (a child of
//! `protocol_tests`): another dispatch, a garbage collection, an `InputStream`
//! that breaks its contract; and `DirectStash.stream0`, which answers through
//! the same callbacks, under every JNI failure.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::super::direct_stash;
use super::*;

/// `dispatchResumableAt0` of a response that overflows 1 KiB: its token.
fn stash(request: &[u8]) -> jlong {
    let dispatch = symbol!(direct_stash::Java_com_devfive_vespera_bridge_DirectStash_dispatchResumableAt0
        as (jlong, jint, jlong, jint) -> jint);
    let mut input = request.to_vec();
    let mut out = vec![0; 1024];
    let (written, thrown) = jvm::native_call(|env| {
        let (in_at, in_len) = region(&mut input);
        let (at, len) = region(&mut out);
        dispatch(env, ptr::null_mut(), in_at, in_len, at, len)
    });
    assert!(written < 0 && thrown.is_none(), "{written} {thrown:?}");
    jlong::from_be_bytes(out[..8].try_into().unwrap())
}

/// `stream0`.
fn stream_stashed(token: jlong) -> Outcome {
    let native = symbol!(
        crate::jni_impl_streaming_header::Java_com_devfive_vespera_bridge_DirectStash_stream0
            as (jlong, jobject, jobject)
    );
    let (header, sink) = (Arc::new(Sink::default()), Arc::new(Sink::default()));
    let (consumer_id, thrown) = jvm::native_call(|env| {
        let (consumer, consumer_id) = jvm::local(env, &header);
        let (out, _) = jvm::local(env, &sink);
        native(env, ptr::null_mut(), token, consumer, out);
        consumer_id
    });
    Outcome {
        wire: Some(header.bytes()).filter(|h| !h.is_empty()),
        thrown,
        body: sink.bytes(),
        notified: jvm::attempts(consumer_id, "accept(Ljava/lang/Object;)V"),
        ..Outcome::default()
    }
}

/// `discard0`: whether `token` was still redeemable.
fn discard(token: jlong) -> bool {
    let native =
        symbol!(direct_stash::Java_com_devfive_vespera_bridge_DirectStash_discard0 as (jlong));
    let before = direct_stash::stashed_count();
    let ((), thrown) = jvm::native_call(|env| native(env, ptr::null_mut(), token));
    assert_eq!(thrown, None);
    direct_stash::stashed_count() < before
}

/// A stashed response, streamed.  One that could not be set up (the `500`) is
/// still redeemable, one that was on its way is gone.
fn stashed(request: &[u8]) -> Outcome {
    let token = stash(request);
    let outcome = stream_stashed(token);
    let kept = discard(token);
    if let Some(status) = outcome.status() {
        assert_eq!(kept, status != 200, "{status} {:?}", outcome.thrown);
    }
    outcome
}

/// [`stashed`] with one large frame and with frames that are waited for.  An
/// overflow leaves the stash's sweeper on the runtime: no [`future`] after it.
fn stashed_cases(requests: &Requests) -> [Case<'_>; 2] {
    [
        ("stashed 100 KiB", &requests.big, &requests.big_body),
        ("stashed frames", &requests.frames, &requests.frames_body),
    ]
    .map(|(name, request, body)| Case {
        name,
        dispatch: Box::new(|| stashed(request)),
        status: 200,
        body: Some(body),
    })
}

#[test]
fn a_stashed_response_is_streamed_whatever_fails() {
    if !in_child("callbacks::a_stashed_response_is_streamed_whatever_fails") {
        return;
    }
    let requests = Requests::new();
    let mut problems = Vec::new();
    // Hidden: the callbacks by name, and the exception of an older bridge.
    for class in [
        None,
        Some("java/io/OutputStream"),
        Some("java/util/function/Consumer"),
        Some(ABORTED),
    ] {
        jvm::hide_class(class);
        for case in stashed_cases(&requests) {
            survive_every_fault(&case, &mut problems);
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// No memory for the chunk array: a `500`, and the response, whose handler
/// ran, is still there.
#[test]
fn a_stashed_response_outlives_a_failed_setup() {
    if !in_child("callbacks::a_stashed_response_outlives_a_failed_setup") {
        return;
    }
    let requests = Requests::new();
    // Resolves the methods: the array is then the first thing to fail.
    assert_eq!(stashed(&requests.big).status(), Some(200));
    // On a thread that has none yet.
    std::thread::spawn(move || {
        let token = stash(&requests.big);
        jvm::fail_nth(0, 0);
        let refused = stream_stashed(token);
        assert_eq!(jvm::take_fault(), Some("NewByteArray"));
        assert_eq!((refused.status(), refused.thrown), (Some(500), None));
        let outcome = stream_stashed(token);
        assert_eq!((outcome.status(), outcome.thrown), (Some(200), None));
        assert!(outcome.body == requests.big_body);
    })
    .join()
    .expect("redeemable");
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// The body panics behind the frame that overflowed (and so does the drop of
/// the panic's payload): the response is on its way, so it is aborted.
#[test]
fn a_stashed_body_that_panics_aborts_the_response() {
    if !in_child("callbacks::a_stashed_body_that_panics_aborts_the_response") {
        return;
    }
    let token = stash(&wire("GET", "/panic/body", ""));
    let outcome = stream_stashed(token);
    assert_eq!(outcome.status(), Some(200));
    assert_eq!(outcome.thrown.as_deref(), Some(ABORTED));
    assert_eq!(outcome.notified, 1);
    // It is gone: an answer that says that the handler ran, no exception.
    assert!(!discard(token));
    let outcome = stream_stashed(token);
    assert_eq!((outcome.status(), outcome.thrown), (Some(500), None));
    let wire = outcome.wire.expect("a header");
    assert!(split(&wire).0.contains(r#""handler_ran":"true""#));
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// A dispatch of every synchronous mode from inside every callback of every
/// mode is answered like any other, and the outer one never notices.  Only a
/// runtime worker (`complete()`) must not wait: the panic `500` there.
#[test]
fn a_callback_may_dispatch_in_every_mode() {
    if !in_child("callbacks::a_callback_may_dispatch_in_every_mode") {
        return;
    }
    let answers = Arc::new(Mutex::new(BTreeSet::new()));
    let threads = Arc::new(Mutex::new(HashSet::from([std::thread::current().id()])));
    let (inner, inside) = (Requests::new(), AtomicBool::new(false));
    let (nested, callers) = (Arc::clone(&answers), Arc::clone(&threads));
    jvm::on_call(move |method| {
        // Not from the callbacks of the nested ones as well.
        if inside.swap(true, Ordering::SeqCst) {
            return;
        }
        callers.lock().unwrap().insert(std::thread::current().id());
        for case in inner.cases() {
            // They wait until no task is alive; the outer dispatch may be one.
            if case.name.starts_with("async") || case.name.starts_with("poll-first") {
                continue;
            }
            let outcome = (case.dispatch)();
            let header = outcome.wire.as_deref().map_or("", |wire| split(wire).0);
            let answer = match case.unhealthy(&outcome) {
                None => "answered".to_owned(),
                Some(_) if header.contains(r#""panicked":"true""#) => "refused".to_owned(),
                Some(problem) => format!("{}: {problem}", case.name),
            };
            let method = method.split('(').next().unwrap().to_owned();
            nested.lock().unwrap().insert((method, answer));
        }
        inside.store(false, Ordering::SeqCst);
    });
    let requests = Requests::new();
    for case in requests.cases().iter().chain(&stashed_cases(&requests)) {
        assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
    }
    let expected = [
        ("accept", "answered"),
        ("close", "answered"),
        // Of a rejected request: still on the caller's thread.
        ("complete", "answered"),
        ("complete", "refused"),
        ("flush", "answered"),
        ("read", "answered"),
        ("write", "answered"),
    ];
    let expected = expected.map(|(method, answer)| (method.to_owned(), answer.to_owned()));
    assert_eq!(*answers.lock().unwrap(), BTreeSet::from(expected));
    wait_until("the producers end", || jvm::foreign_locals() == 0);
    // One per direction and thread, none of the nested ones' own.
    let (strong, weak) = jvm::pinned_arrays();
    let threads = threads.lock().unwrap().len();
    assert!(strong + weak <= 2 * threads, "{strong} + {weak} arrays");
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// The collector takes nothing that a dispatch still uses, at whatever JNI
/// call it runs, and the arrays it takes in between are replaced.
#[test]
fn a_collection_at_any_call_takes_nothing_in_use() {
    if !in_child("callbacks::a_collection_at_any_call_takes_nothing_in_use") {
        return;
    }
    let requests = Requests::new();
    for case in requests.cases().iter().chain(&stashed_cases(&requests)) {
        for every in 1..=8 {
            jvm::collect_every(every);
            for _ in 0..3 {
                assert_eq!(case.unhealthy(&(case.dispatch)()), None, "{}", case.name);
            }
        }
    }
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}

/// An `InputStream` whose `read` answers `then` after `good` proper reads of
/// 50 bytes, and whose `close` throws.
struct Broken {
    good: AtomicUsize,
    then: Result<jint, &'static str>,
}

impl JavaObject for Broken {
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str> {
        if method == "close()V" {
            return Err(IO);
        }
        let good = self.good.load(Ordering::SeqCst);
        if good == 0 {
            return self.then;
        }
        self.good.store(good - 1, Ordering::SeqCst);
        args.fill(0, &[b'x'; 50]);
        Ok(50)
    }
}

/// Neither a truncated upload nor an access outside the array, on the caller's
/// thread (a body declared to be small) and on a producer's.
#[test]
fn a_broken_input_stream_fails_the_request() {
    if !in_child("callbacks::a_broken_input_stream_fails_the_request") {
        return;
    }
    let mut problems = String::new();
    for headers in [r#""content-length":"300""#, ""] {
        let request = wire("POST", "/echo", headers);
        for then in [
            Ok(jint::MIN),
            Ok(-2),
            Ok(jint::MAX),
            Ok(16 * 1024 * 1024),
            Err(IO),
            Err(OOM),
        ] {
            for (good, with_header) in (0..6).flat_map(|n| [(n, false), (n, true)]) {
                let source = Broken {
                    good: AtomicUsize::new(good),
                    then,
                };
                let outcome = bidirectional(&request, with_header, &Arc::new(source));
                let answer = (outcome.status(), outcome.thrown.as_deref(), outcome.closed);
                if answer != (Some(400), None, 1) {
                    let _ = writeln!(problems, "{headers} {then:?} after {good}: {answer:?}");
                }
            }
        }
    }
    assert!(problems.is_empty(), "{problems}");
    assert_eq!(jvm::take_violations(), Vec::<String>::new());
}
