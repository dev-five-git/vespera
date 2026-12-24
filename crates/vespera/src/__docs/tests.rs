use std::sync::atomic::Ordering;

use rstest::rstest;
use vespera_core::gzip::crc32;

use super::*;

#[rstest]
#[case::exact(r#""abc""#, true)]
#[case::weak(r#"W/"abc""#, true)]
#[case::star("*", true)]
#[case::padded_star(" *\t", true)]
#[case::star_in_a_list(r#""x", *"#, false)]
#[case::star_before_a_list(r#"*, "abc""#, false)]
#[case::star_prefix("*abc", false)]
#[case::listed_later(r#""x", W/"y" ,"abc""#, true)]
#[case::padded(" \t\"abc\" ", true)]
#[case::other(r#""abd""#, false)]
#[case::prefix_only(r#""ab""#, false)]
#[case::empty("", false)]
#[case::separators_only(" , ,", false)]
#[case::unquoted("abc", false)]
#[case::weak_unquoted("W/abc", false)]
#[case::unterminated(r#""abc"#, false)]
#[case::malformed_before_match(r#"abc, "abc""#, false)]
fn if_none_match_lists(#[case] list: &str, #[case] matches: bool) {
    assert_eq!(list_matches(list.as_bytes(), b"abc"), matches);
}

/// The published FNV-1a 64 test vectors.
#[test]
fn fnv1a64_matches_the_reference_vectors() {
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
}

/// `Accept-Encoding` negotiation (RFC 9110 §12.5.3): each case is the list of
/// fields a request carries.
#[rstest]
#[case::absent(&[], false)]
#[case::empty(&[""], false)]
#[case::gzip(&["gzip"], true)]
#[case::browser(&["gzip, deflate, br, zstd"], true)]
#[case::upper_case(&["GZIP"], true)]
#[case::x_gzip(&["x-gzip"], true)]
#[case::padded(&[" deflate , gzip ; q=0.5 "], true)]
#[case::upper_q(&["gzip;Q=0.2"], true)]
#[case::other_parameter_first(&["gzip;level=9;q=0.3"], true)]
#[case::parameter_without_value(&["gzip;fast"], true)]
#[case::second_field(&["br", "gzip"], true)]
#[case::other_codings_only(&["br, deflate"], false)]
#[case::identity_only(&["identity"], false)]
#[case::star(&["*"], true)]
#[case::star_refused(&["*;q=0"], false)]
#[case::gzip_refused(&["gzip;q=0"], false)]
#[case::gzip_refused_zeros(&["gzip;q=0.000"], false)]
#[case::gzip_refused_despite_star(&["gzip;q=0, *"], false)]
#[case::refusal_wins_over_a_repeat(&["gzip", "gzip;q=0"], false)]
#[case::star_covers_gzip(&["br, *;q=0.5"], true)]
#[case::identity_preferred(&["gzip;q=0.5, identity"], false)]
#[case::identity_tied(&["gzip;q=0.5, identity;q=0.5"], true)]
#[case::identity_lower(&["gzip, identity;q=0.9"], true)]
#[case::identity_refused(&["gzip, identity;q=0"], true)]
#[case::star_ranks_identity(&["gzip;q=0.4, *;q=0.6"], false)]
#[case::unlisted_identity(&["gzip;q=0.001"], true)]
#[case::one_point(&["gzip;q=1."], true)]
#[case::one_with_zeros(&["gzip;q=1.000"], true)]
#[case::above_one(&["gzip;q=1.5"], false)]
#[case::two(&["gzip;q=2"], false)]
#[case::four_decimals(&["gzip;q=0.5000"], false)]
#[case::not_a_number(&["gzip;q=abc"], false)]
#[case::no_whole_part(&["gzip;q=.5"], false)]
#[case::empty_q(&["gzip;q="], false)]
#[case::malformed_q_is_ignored(&["gzip;q=x, gzip"], true)]
fn negotiates_gzip(#[case] fields: &[&str], #[case] gzip: bool) {
    let mut headers = HeaderMap::new();
    for field in fields {
        headers.append(ACCEPT_ENCODING, HeaderValue::from_str(field).unwrap());
    }
    assert_eq!(accepts_gzip(&headers), gzip, "{fields:?}");
}

#[test]
fn opaque_field_is_skipped() {
    let mut headers = HeaderMap::new();
    headers.append(
        ACCEPT_ENCODING,
        HeaderValue::from_bytes(b"gz\xffip").unwrap(),
    );
    assert!(!accepts_gzip(&headers));
    headers.append(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    assert!(accepts_gzip(&headers));
}

#[rstest]
#[case::zero("0", Some(0))]
#[case::zero_point("0.", Some(0))]
#[case::half("0.5", Some(500))]
#[case::three_digits("0.123", Some(123))]
#[case::one("1", Some(1000))]
#[case::one_zeros("1.00", Some(1000))]
#[case::one_nonzero("1.01", None)]
#[case::signed("-0", None)]
#[case::digit_in_fraction("0.5a", None)]
fn parses_qvalues(#[case] value: &str, #[case] expected: Option<u16>) {
    let parameter = format!("q={value}");
    assert_eq!(qvalue(std::iter::once(parameter.as_str())), expected);
}

fn bundle(slots: [&[u8]; 3]) -> &'static [u8] {
    let mut bytes = Vec::new();
    for slot in slots {
        bytes.extend_from_slice(&u32::try_from(slot.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(slot);
    }
    bytes.leak()
}

#[test]
fn precompressed_splits_the_three_slots() {
    let (spec, redoc) = (gzip(b"spec"), gzip(b"redoc!"));
    let parsed = Precompressed::parse(bundle([&spec, b"", &redoc]));
    assert_eq!(parsed.spec, spec);
    assert_eq!(parsed.swagger_ui, b"");
    assert_eq!(parsed.redoc, redoc);
}

/// L7: a bundle whose slots are not what `vespera!` wrote is rejected (at
/// compile time, in the generated `const`): no document at all (a zero-filled
/// file), a slot that is no gzip member, a member cut short, and a trailer
/// length no deflate stream of that size inflates to (or zero).
#[rstest]
#[case::no_document(bundle([b"", b"", b""]), "holds no document")]
#[case::not_gzip(bundle([b"{\"openapi\":\"3.1.0\"} padded", b"", b""]), "not a gzip member")]
#[case::too_short(bundle([&[0x1f, 0x8b, 8, 0], b"", b""]), "not a gzip member")]
#[case::other_method(bundle([&with(&gzip(b"spec"), 2, 7), b"", b""]), "not a gzip member")]
#[case::zero_length(bundle([b"", &with_size(&gzip(b"spec"), 0), b""]), "implausible length")]
#[case::huge_length(bundle([b"", b"", &with_size(&gzip(b"spec"), u32::MAX)]), "implausible length")]
fn corrupted_bundle_panics(#[case] bytes: &'static [u8], #[case] message: &str) {
    let panic = std::panic::catch_unwind(|| Precompressed::parse(bytes)).unwrap_err();
    let text = panic.downcast_ref::<&str>().copied().unwrap_or_default();
    assert!(text.contains(message), "{text}");
}

/// `member` with its byte at `index` replaced.
fn with(member: &[u8], index: usize, byte: u8) -> Vec<u8> {
    let mut member = member.to_vec();
    member[index] = byte;
    member
}

/// `member` with the `ISIZE` of its trailer replaced.
fn with_size(member: &[u8], size: u32) -> Vec<u8> {
    let mut member = member.to_vec();
    let end = member.len();
    member[end - 4..].copy_from_slice(&size.to_le_bytes());
    member
}

/// A static slot that is empty although its document is served (nothing at
/// compile time knows which slots a router serves) is compressed at runtime:
/// an empty `Content-Encoding: gzip` body is never sent.
#[test]
fn an_empty_static_slot_is_compressed_at_runtime() {
    static DOCUMENT: CachedDocument = CachedDocument::new();
    let variant = DOCUMENT.gzip_variant(|| "hello".into(), Gzip::Static(b""));
    assert_eq!(variant.body, gzip(b"hello"));
}

#[rstest]
#[case::empty(&[], "truncated gzip bundle")]
#[case::short_prefix(&[1, 0, 0], "truncated gzip bundle")]
#[case::short_slot(&[5, 0, 0, 0, b'a'], "truncated gzip bundle")]
#[case::two_slots(&[0, 0, 0, 0, 0, 0, 0, 0], "truncated gzip bundle")]
#[case::trailing(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9], "trailing bytes")]
fn malformed_bundle_panics(#[case] bytes: &'static [u8], #[case] message: &str) {
    let panic = std::panic::catch_unwind(|| Precompressed::parse(bytes)).unwrap_err();
    let text = panic.downcast_ref::<&str>().copied().unwrap_or_default();
    assert!(text.contains(message), "{text}");
}

/// The lazy gzip representation is built from the identity document (built
/// first when no identity request came yet) with the given compressor.
#[test]
fn lazy_gzip_compresses_the_identity_document() {
    static DOCUMENT: CachedDocument = CachedDocument::new();
    let variant = DOCUMENT.gzip_variant(|| "hello".into(), Gzip::Lazy(gzip));
    let deflated = &variant.body[10..variant.body.len() - 8];
    let data = miniz_oxide::inflate::decompress_to_vec(deflated).unwrap();
    assert_eq!(data, b"hello");
    assert_eq!(
        variant.body[variant.body.len() - 8..][..4],
        crc32(b"hello").to_le_bytes()
    );
    assert!(variant.etag.to_str().unwrap().ends_with("-gzip\""));
    // The identity representation it was built from is kept, untouched.
    assert_eq!(&*DOCUMENT.identity.get().unwrap().body, b"hello");
}

#[test]
fn owned_identity_document_is_kept() {
    static DOCUMENT: CachedDocument = CachedDocument::new();
    let variant = DOCUMENT.identity_variant(|| String::from("owned").into());
    assert_eq!(&*variant.body, b"owned");
    assert_eq!(variant.etag, format!("\"{:016x}-5\"", fnv1a64(b"owned")));
}

fn gzip_request() -> Request {
    Request::builder()
        .header(ACCEPT_ENCODING, "gzip")
        .body(Body::empty())
        .unwrap()
}

/// A runtime-built document is built on the blocking pool, once per
/// representation: the one the request selects, and nothing when it is ready.
#[tokio::test]
async fn prepare_builds_a_runtime_document_on_the_blocking_pool() {
    static DOCUMENT: CachedDocument = CachedDocument::new();
    static BUILT_ON: std::sync::Mutex<Vec<std::thread::ThreadId>> =
        std::sync::Mutex::new(Vec::new());
    fn build() -> Cow<'static, str> {
        BUILT_ON.lock().unwrap().push(std::thread::current().id());
        "hello".into()
    }
    let plain = Request::new(Body::empty());
    for _ in 0..2 {
        DOCUMENT.prepare(&plain, build, Gzip::Lazy(gzip)).await;
        assert!(DOCUMENT.identity.get().is_some());
        assert!(DOCUMENT.gzip.get().is_none(), "not asked for yet");
    }
    for _ in 0..2 {
        DOCUMENT
            .prepare(&gzip_request(), build, Gzip::Lazy(gzip))
            .await;
        assert!(DOCUMENT.gzip.get().is_some());
    }
    let built_on = BUILT_ON.lock().unwrap().clone();
    assert_eq!(built_on.len(), 1, "the identity document is built once");
    assert_ne!(built_on[0], std::thread::current().id());
    // `respond` serves what `prepare` built.
    let response = DOCUMENT.respond(&gzip_request(), "text/plain", build, Gzip::Lazy(gzip));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
    assert_eq!(BUILT_ON.lock().unwrap().len(), 1);
}

/// A compile-time document is left to `respond` (static data, built in
/// place); so is any document outside a Tokio runtime, or one whose build
/// task panics.
#[test]
fn prepare_leaves_the_other_documents_to_respond() {
    use futures_util::FutureExt;
    static COMPILE_TIME: CachedDocument = CachedDocument::new();
    static NO_RUNTIME: CachedDocument = CachedDocument::new();
    static PANICKING: CachedDocument = CachedDocument::new();
    static PANICS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn panicking() -> Cow<'static, str> {
        PANICS.fetch_add(1, Ordering::SeqCst);
        panic!("build failed")
    }
    let request = gzip_request();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(COMPILE_TIME.prepare(&request, || "hello".into(), Gzip::Static(b"gz")));
    assert!(COMPILE_TIME.gzip.get().is_none());

    let prepared = NO_RUNTIME
        .prepare(&request, || "hello".into(), Gzip::Lazy(gzip))
        .now_or_never();
    assert_eq!(prepared, Some(()));
    assert!(NO_RUNTIME.gzip.get().is_none());

    // Called inside the runtime's context, like a handler: the task is
    // started, panics on the pool, and releases the request.
    let _context = runtime.enter();
    runtime.block_on(PANICKING.prepare(&request, panicking, Gzip::Lazy(gzip)));
    assert!(PANICKING.gzip.get().is_none() && PANICKING.identity.get().is_none());
    assert_eq!(PANICS.load(Ordering::SeqCst), 1, "the task ran the build");
    // The build was given up, not forgotten: no second task, nothing to wait
    // for, for either representation the panicking build touched.
    for retry in [&request, &Request::new(Body::empty())] {
        let again = PANICKING.prepare(retry, panicking, Gzip::Lazy(gzip));
        assert_eq!(again.now_or_never(), Some(()));
    }
    assert_eq!(PANICS.load(Ordering::SeqCst), 1);
}

/// A served document whose compile-time gzip slot is empty is compressed at
/// run time: `prepare` does that on the blocking pool for a gzip request, and
/// leaves the identity request (static text) to `respond`.
#[tokio::test]
async fn prepare_compresses_an_empty_compile_time_slot_on_the_blocking_pool() {
    static DOCUMENT: CachedDocument = CachedDocument::new();
    let build: fn() -> Cow<'static, str> = || "hello".into();
    let plain = Request::new(Body::empty());
    DOCUMENT.prepare(&plain, build, Gzip::Static(b"")).await;
    assert!(DOCUMENT.identity.get().is_none() && DOCUMENT.gzip.get().is_none());

    DOCUMENT
        .prepare(&gzip_request(), build, Gzip::Static(b""))
        .await;
    let compressed = DOCUMENT.gzip.get().expect("built by prepare");
    assert_eq!(&*compressed.body, gzip(b"hello").as_slice());
    let response = DOCUMENT.respond(&gzip_request(), "text/plain", build, Gzip::Static(b""));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
}

/// A blocking-pool thread held until released: saturates a pool of one.
fn hold_the_blocking_pool(
    runtime: &tokio::runtime::Runtime,
) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (started_tx, started) = std::sync::mpsc::channel();
    let holder = runtime.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        let _ = held.recv();
    });
    started.recv().unwrap();
    (release, holder)
}

fn one_blocking_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

/// A burst of first requests starts ONE build task. With the blocking pool
/// saturated that task waits in the pool's queue, and so does the first
/// request; a request that finds the task still queued after the grace (zero
/// here) builds the document in place (as all did before the build moved to
/// the pool), which releases the first one too. Once the pool frees up the
/// queued task finds the document built.
#[test]
fn a_saturated_blocking_pool_does_not_stall_the_route() {
    use futures_util::FutureExt;
    static DOCUMENT: CachedDocument = CachedDocument::with_grace(Duration::ZERO);
    static BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn build() -> Cow<'static, str> {
        BUILDS.fetch_add(1, Ordering::SeqCst);
        "hello".into()
    }
    let runtime = one_blocking_thread();
    let (release, holder) = hold_the_blocking_pool(&runtime);
    let request = gzip_request();
    let _context = runtime.enter();

    let mut first = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    assert_eq!(
        (&mut first).now_or_never(),
        None,
        "queued behind the holder"
    );
    // The next request starts no second task and does not wait for the
    // pool: it takes the build over…
    let later = DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip));
    assert_eq!(later.now_or_never(), Some(()));
    assert!(DOCUMENT.gzip.get().is_none(), "nothing was built yet");
    // …and one that arrives before it got to its `respond` waits for it,
    // not for the pool.
    let mut behind = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    assert_eq!((&mut behind).now_or_never(), None, "the build was taken");
    let response = DOCUMENT.respond(&request, "text/plain", build, Gzip::Lazy(gzip));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
    // The in-place build released both, with the pool still saturated.
    assert_eq!((&mut behind).now_or_never(), Some(()));
    assert_eq!((&mut first).now_or_never(), Some(()), "released");
    for _ in 0..2 {
        let later = DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip));
        assert_eq!(later.now_or_never(), Some(()));
    }
    // The identity representation has a build task of its own.
    let plain = Request::new(Body::empty());
    let mut identity = Box::pin(DOCUMENT.prepare(&plain, build, Gzip::Lazy(gzip)));
    assert_eq!(
        (&mut identity).now_or_never(),
        Some(()),
        "built by the gzip one"
    );

    release.send(()).unwrap();
    runtime.block_on(async {
        holder.await.unwrap();
        // The pool has one thread and runs its queue in order: this task
        // ends after the (now idle) build task did.
        tokio::task::spawn_blocking(|| {}).await.unwrap();
    });
    assert_eq!(BUILDS.load(Ordering::SeqCst), 1, "built once, in place");
}

/// Counts the wake-ups it receives.
#[derive(Default)]
struct Wakes(std::sync::atomic::AtomicUsize);

impl std::task::Wake for Wakes {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// Requests that arrive while the first build of a representation runs wait
/// for it in `prepare` — woken once, when it ends — instead of blocking their
/// async worker in `respond` on the document's `OnceLock` for the rest of the
/// build (a burst of first requests used to stop every worker for that long).
#[test]
fn requests_behind_a_running_build_wait_without_blocking_a_worker() {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::task::{Context, Poll};

    use futures_util::FutureExt;
    static DOCUMENT: CachedDocument = CachedDocument::new();
    static BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    /// Tells the test that the build runs, then waits to be let go.
    static GATE: std::sync::Mutex<Option<(Sender<()>, Receiver<()>)>> = std::sync::Mutex::new(None);
    fn build() -> Cow<'static, str> {
        BUILDS.fetch_add(1, Ordering::SeqCst);
        let (started, held) = GATE.lock().unwrap().take().expect("built once");
        started.send(()).unwrap();
        held.recv().unwrap();
        "hello".into()
    }
    let (started, running) = channel();
    let (let_go, held) = channel();
    *GATE.lock().unwrap() = Some((started, held));

    let runtime = one_blocking_thread();
    let request = gzip_request();
    let _context = runtime.enter();
    let mut first = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    assert_eq!((&mut first).now_or_never(), None);
    running.recv().unwrap();

    // The build is running on the pool: later requests wait for it, for
    // either representation (the gzip build builds the identity one too).
    let counted = std::sync::Arc::new(Wakes::default());
    let waker: std::task::Waker = std::sync::Arc::clone(&counted).into();
    let mut cx = Context::from_waker(&waker);
    let plain = Request::new(Body::empty());
    let mut waiting = [
        Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip))),
        Box::pin(DOCUMENT.prepare(&plain, build, Gzip::Lazy(gzip))),
    ];
    for _ in 0..2 {
        // Polled twice: one waker is kept per waiter.
        for later in &mut waiting {
            assert_eq!(later.as_mut().poll(&mut cx), Poll::Pending);
        }
    }
    assert_eq!(counted.0.load(Ordering::SeqCst), 0);
    assert_eq!(BUILDS.load(Ordering::SeqCst), 1, "no second build");

    let_go.send(()).unwrap();
    runtime.block_on(async {
        first.await;
        // The pool has one thread and runs its queue in order: this task
        // ends after the build task did, wake-ups included.
        tokio::task::spawn_blocking(|| {}).await.unwrap();
    });
    // The identity build ended first (inside the gzip one) and woke the
    // waker registered for it; the gzip build woke the same waker again.
    assert_eq!(counted.0.load(Ordering::SeqCst), 2, "one wake-up per build");
    for later in &mut waiting {
        assert_eq!(later.as_mut().poll(&mut cx), Poll::Ready(()));
    }
    let response = DOCUMENT.respond(&request, "text/plain", build, Gzip::Lazy(gzip));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
    assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
}

/// A request that arrives right behind the first one — the build task was
/// started and has not run yet — waits for the task instead of building in
/// place: on a pool that is not saturated the task starts at once, and a
/// burst of first requests must not put the build on a worker.
#[test]
fn a_request_right_behind_the_first_waits_for_the_queued_task() {
    use futures_util::FutureExt;
    static DOCUMENT: CachedDocument = CachedDocument::with_grace(Duration::MAX);
    static BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn build() -> Cow<'static, str> {
        BUILDS.fetch_add(1, Ordering::SeqCst);
        "hello".into()
    }
    let runtime = one_blocking_thread();
    let (release, holder) = hold_the_blocking_pool(&runtime);
    let request = gzip_request();
    let _context = runtime.enter();
    let mut first = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    let mut second = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    assert_eq!((&mut first).now_or_never(), None);
    assert_eq!((&mut second).now_or_never(), None, "within the grace");
    assert_eq!(BUILDS.load(Ordering::SeqCst), 0);

    release.send(()).unwrap();
    runtime.block_on(async {
        holder.await.unwrap();
        first.await;
        second.await;
    });
    assert!(DOCUMENT.gzip.get().is_some(), "built by the task");
    assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
}

/// A build task still queued when the runtime shuts down releases the
/// request waiting for it as soon as the pool thread that holds it up is
/// free: Tokio then either runs the queued task or cancels it, and `respond`
/// serves the document either way (built in place in the second case).
#[test]
fn a_build_queued_at_shutdown_still_releases_the_request() {
    use futures_util::FutureExt;
    static DOCUMENT: CachedDocument = CachedDocument::new();
    let build: fn() -> Cow<'static, str> = || "hello".into();
    let runtime = one_blocking_thread();
    let (release, _holder) = hold_the_blocking_pool(&runtime);
    let request = gzip_request();
    let mut queued = {
        let _context = runtime.enter();
        Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)))
    };
    assert_eq!((&mut queued).now_or_never(), None);
    runtime.shutdown_background();
    // The wait is driven from another runtime (any executor will do).
    release.send(()).unwrap();
    one_blocking_thread().block_on(queued);
    let response = DOCUMENT.respond(&request, "text/plain", build, Gzip::Lazy(gzip));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
}

/// The first request is cancelled (its client went away) while its build
/// task is still queued: the task is not cancelled with it, so the document
/// is built as soon as the pool frees up — and whichever comes first, that
/// task or a later request's `respond`, the document is built once and no
/// later `prepare` waits for anything.
#[test]
fn a_cancelled_first_request_does_not_leave_the_document_unbuilt() {
    use futures_util::FutureExt;
    static DOCUMENT: CachedDocument = CachedDocument::with_grace(Duration::ZERO);
    static BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn build() -> Cow<'static, str> {
        BUILDS.fetch_add(1, Ordering::SeqCst);
        "hello".into()
    }
    let runtime = one_blocking_thread();
    let (release, holder) = hold_the_blocking_pool(&runtime);
    let request = gzip_request();
    let _context = runtime.enter();

    let mut first = Box::pin(DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip)));
    assert_eq!((&mut first).now_or_never(), None, "queued");
    drop(first);
    // A request right behind the cancelled one is not stalled either.
    let later = DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip));
    assert_eq!(later.now_or_never(), Some(()));
    assert!(DOCUMENT.gzip.get().is_none(), "nothing was built yet");

    // The pool frees up: the queued task runs although nobody awaits it.
    release.send(()).unwrap();
    runtime.block_on(async {
        holder.await.unwrap();
        // The pool has one thread and runs its queue in order: this task
        // ends after the build task did.
        tokio::task::spawn_blocking(|| {}).await.unwrap();
    });
    assert!(DOCUMENT.gzip.get().is_some(), "built by the orphaned task");
    let ready = DOCUMENT.prepare(&request, build, Gzip::Lazy(gzip));
    assert_eq!(ready.now_or_never(), Some(()));
    let response = DOCUMENT.respond(&request, "text/plain", build, Gzip::Lazy(gzip));
    assert_eq!(response.headers()[CONTENT_ENCODING], "gzip");
    assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
}

/// The grace of a document is the default one unless a test sets its own
/// (`with_grace` is otherwise only evaluated at compile time, in statics).
#[test]
fn a_document_waits_the_default_grace_for_a_queued_task() {
    assert_eq!(CachedDocument::default().grace, QUEUE_GRACE);
    let patient = CachedDocument::with_grace(Duration::MAX);
    assert_eq!(patient.grace, Duration::MAX);
    assert!(patient.identity.get().is_none() && patient.gzip.get().is_none());
}
