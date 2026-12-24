use super::*;

/// [`stash_put`] on the process-global stash (the test reopens it with
/// [`reset_stash`] first).
fn put(token: Option<u64>, pending: PendingDirectResponse) -> u64 {
    stash_put(token, pending).expect("the stash is open and has room")
}

/// A materialised `400` (malformed wire, no app needed) that overflows
/// an empty buffer.
fn pending() -> PendingDirectResponse {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    match rt.block_on(vespera_inprocess::dispatch_into_async_borrowed_resumable(
        &[0, 0, 0, 1, b'{'],
        &mut [],
    )) {
        ResumableDirectWrite::Overflow(pending) => pending,
        ResumableDirectWrite::Complete(_) => panic!("an empty buffer always overflows"),
    }
}

/// Ceilings for a test stash: `entries` count, `bytes` budget.
const fn limits(entries: usize, bytes: usize) -> Limits {
    Limits {
        entries,
        bytes,
        ttl: STASH_TTL,
    }
}

/// A stash that shares no state with the process-global one.
fn local() -> Stash {
    Stash {
        next: 1,
        entries: BTreeMap::new(),
        expiry: BTreeSet::new(),
        held: 0,
        checked_out: 0,
        checked_out_bytes: 0,
        closed: false,
        sweeper: false,
    }
}

#[test]
fn exact_flag_only_for_an_unclamped_size() {
    let max = usize::try_from(jint::MAX).unwrap();
    assert_eq!(handle_flags(max, true, false), FLAG_EXACT);
    assert_eq!(
        handle_flags(max + 1, true, false),
        0,
        "clamped size is not exact"
    );
    assert_eq!(handle_flags(usize::MAX, true, true), FLAG_STREAM);
    assert_eq!(handle_flags(10, false, true), FLAG_STREAM);
}

/// An overflow stashed before a panic that the symbol's outer guard catches
/// (part of [`stash_handle_protocol_and_eviction`]: the stash is global).
fn orphaned_entry_is_released() {
    // The handle is withdrawn (zeroed, `RuntimeException`), so the
    // entry is released at once instead of sitting there until its TTL.
    let stashed = Cell::new(0);
    let mut out = vec![0u8; 64];
    assert!(stash_overflow_noting(&mut out, pending(), &stashed) < 0);
    assert_eq!(
        stashed.get(),
        u64::from_be_bytes(out[..8].try_into().unwrap()),
        "the call noted the token it wrote into the handle"
    );
    assert_eq!(stashed_count(), 1);
    discard_orphan(&stashed);
    assert_eq!(stashed_count(), 0, "released by the panic path");
    assert_eq!(stashed_bytes(), 0);
    assert_eq!(stashed.get(), 0);
    // Nothing noted (no overflow, or a refused one): a no-op that leaves
    // every other entry alone.
    let other = put(None, pending());
    discard_orphan(&stashed);
    assert_eq!(stashed_count(), 1);
    assert!(stash_take(other).is_some());
    // No room for a handle: nothing stored, nothing noted.
    let mut tiny = vec![0u8; 4];
    assert!(stash_overflow_noting(&mut tiny, pending(), &stashed) < 0);
    assert_eq!(stashed.get(), 0);
    reset_stash();
}

/// One test: the stash is process-global, so the scenarios must not
/// interleave with each other.
#[test]
fn stash_handle_protocol_and_eviction() {
    // Start from an open, empty stash: an earlier failed run in this process
    // may have left it closed or holding entries.
    reset_stash();

    // Handle written, redeemable exactly once.
    let mut out = vec![0u8; 64];
    let p = pending();
    let required = p.required_bytes();
    let code = stash_overflow(&mut out, p);
    assert_eq!(code, -jint::try_from(required).unwrap());
    let token = u64::from_be_bytes(out[..8].try_into().unwrap());
    assert_ne!(token, 0);
    assert_eq!(out[8] & FLAG_EXACT, FLAG_EXACT);
    assert_eq!(out[8] & FLAG_STREAM, 0);
    let token = jlong::try_from(token).unwrap();
    assert!(take_stashed(token).is_some());
    assert!(take_stashed(token).is_none(), "redeemed once");
    assert!(take_stashed(-1).is_none());

    // No room for a handle: nothing is written or kept.
    let mut tiny = vec![0xAAu8; 4];
    assert!(stash_overflow(&mut tiny, pending()) < 0);
    assert_eq!(tiny, [0xAA; 4]);
    assert!(lock_stash().entries.is_empty());
    reset_stash();

    orphaned_entry_is_released();

    // Live entries are never evicted early.  At the entry ceiling a fresh
    // overflow is refused — the handler ran, so with a `500` flagged
    // `handler_ran`, never a retryable 503 — and every entry still awaiting
    // redemption stays redeemable (R41-J2-MED1).
    let max = vespera_inprocess::direct_stash_max_entries();
    let live: Vec<u64> = (0..max).map(|_| put(None, pending())).collect();
    assert_eq!(stashed_count(), max);
    let mut out = vec![0u8; 1024];
    let code = stash_overflow(&mut out, pending());
    let len = usize::try_from(code).expect("a complete refusal wire");
    let header = wire_status(&out[..len]);
    assert!(header.contains(r#""status":500"#), "{header}");
    assert!(header.contains(r#""handler_ran":"true""#), "{header}");
    assert!(
        out[..len].ends_with(b"(DIRECT overflow stash full); do not retry it blindly"),
        "{:?}",
        String::from_utf8_lossy(&out[..len])
    );
    assert_eq!(stashed_count(), max, "nothing was evicted");
    for token in live {
        assert!(
            stash_take(token).is_some(),
            "a live entry was evicted under pressure"
        );
    }
    assert_eq!(stashed_count(), 0);
    reset_stash();

    // Expired entries are swept by any access, not only by a put.
    let stale = Instant::now()
        .checked_sub(STASH_TTL + Duration::from_secs(1))
        .expect("monotonic clock far enough from its origin");
    let expired = put(None, pending());
    let live = put(None, pending());
    lock_stash().backdate(expired, stale);
    assert!(stash_take(live).is_some());
    assert!(
        lock_stash().entries.is_empty(),
        "expired entry swept by a take"
    );
    reset_stash();

    // A re-stash over a live token displaces that entry: it leaves the
    // stash and its bytes are released (it is dropped after the lock).
    let each = pending().held_bytes();
    assert!(each > 0, "a materialised wire holds its bytes");
    let live = put(None, pending());
    let _ = put(Some(live), pending());
    assert_eq!(stashed_count(), 1, "the displaced entry left the stash");
    assert_eq!(stashed_bytes(), each, "its bytes were released");
    assert!(stash_take(live).is_some());
    assert_eq!(stashed_bytes(), 0, "removals release their bytes");
    reset_stash();

    // Closed by the shutdown's cleanup: nothing is stored (a new entry or a
    // re-stash), and an overflow answers the closed refusal wire instead.
    clear_stash();
    assert_eq!(
        stash_put(None, pending()).err(),
        Some(Refusal::Closed),
        "closed refuses a new entry"
    );
    assert_eq!(stash_put(Some(7), pending()).err(), Some(Refusal::Closed));
    let mut out = vec![0u8; 1024];
    let code = stash_overflow(&mut out, pending());
    let len = usize::try_from(code).expect("a complete refusal wire");
    assert_eq!(
        &out[..len],
        closed_refusal_wire().as_slice(),
        "the refused overflow answers the closed refusal wire"
    );
    assert!(wire_status(&out[..len]).contains(r#""handler_ran":"true""#));
    assert_eq!(stashed_count(), 0, "nothing stored after the close");
    reset_stash();
}

/// A re-put over a live token always stores (it replaces its own entry,
/// so the count does not grow), even at the ceiling; nothing else leaves.
/// Uses a local `Stash`, so it does not race the process-global one.
#[test]
fn re_put_at_the_ceiling_keeps_every_other_entry() {
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(3, usize::MAX);
    let mut evicted = Vec::new();
    let tokens: Vec<u64> = (0..3)
        .map(|_| {
            stash
                .put(None, now, pending(), caps, &mut evicted)
                .expect("room")
        })
        .collect();
    let live = *tokens.last().expect("the ceiling is not empty");
    let token = stash
        .put(Some(live), now, pending(), caps, &mut evicted)
        .expect("a re-put is never refused");
    assert_eq!(token, live, "the re-put keeps its token");
    assert_eq!(evicted.len(), 1, "only the displaced live entry leaves");
    assert_eq!(stash.entries.len(), 3, "no entry was lost");
    for token in &tokens {
        assert!(
            stash.entries.contains_key(token),
            "an unrelated entry was evicted by the re-put"
        );
    }
}

/// A fetch that has taken its entry out keeps that entry counted: a fresh
/// stash that the ceiling admits only without the checkout is refused
/// while the fetch runs, and the fetch's re-put under its token stores
/// anyway (its space was never given away).  Releasing the checkout then
/// leaves exactly the re-stashed entries counted.  Local `Stash`, so it
/// does not race the process-global one.
#[test]
fn checked_out_entry_counts_toward_the_ceilings_until_released() {
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(2, usize::MAX);
    let mut evicted = Vec::new();
    let first = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    let (taken, bytes) = stash.check_out(first).expect("stashed");
    assert_eq!(stash.entries.len(), 1);
    assert_eq!(stash.checked_out, 1);

    let (refusal, refused) = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect_err("the checked-out entry counts toward the ceiling");
    assert_eq!(refusal, Refusal::Full);
    drop((refused, taken));

    let restashed = stash
        .put(Some(first), now, pending(), caps, &mut evicted)
        .expect("a re-put is never refused");
    assert_eq!(restashed, first);
    stash.release_checkout(bytes);
    assert_eq!(stash.checked_out, 0);
    assert_eq!(stash.checked_out_bytes, 0);
    assert_eq!(stash.entries.len(), 2);
    assert!(evicted.is_empty(), "nothing live was evicted");
}

/// The count ceiling refuses a fresh stash (`Full`) and hands the response
/// back unstored; a live entry is never displaced to make room.
#[test]
fn full_stash_refuses_a_fresh_entry_and_keeps_the_live_ones() {
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(2, usize::MAX);
    let mut evicted = Vec::new();
    let first = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    let second = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    let (refusal, refused) = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect_err("the ceiling is reached");
    assert_eq!(refusal, Refusal::Full);
    drop(refused);
    assert!(evicted.is_empty(), "nothing live was evicted");
    assert!(stash.entries.contains_key(&first));
    assert!(stash.entries.contains_key(&second));
}

/// The byte ceiling refuses a fresh stash that would exceed it, while a
/// single response is kept alone when the stash is empty.
#[test]
fn byte_ceiling_refuses_a_fresh_entry_and_keeps_one_alone() {
    let mut stash = local();
    let now = Instant::now();
    let mut evicted = Vec::new();
    let each = pending().held_bytes();
    assert!(each > 0, "a materialised wire holds its bytes");
    let caps = limits(usize::MAX, each * 2);
    stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    assert_eq!(stash.held, each * 2);
    let (refusal, _refused) = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect_err("over the byte ceiling");
    assert_eq!(refusal, Refusal::Full);
    assert_eq!(stash.entries.len(), 2, "live entries kept");
    assert_eq!(stash.held, each * 2, "a refused entry counts nothing");

    let mut alone = local();
    let zero = limits(usize::MAX, 0);
    alone
        .put(None, now, pending(), zero, &mut evicted)
        .expect("kept alone in an empty stash");
    assert!(
        alone.put(None, now, pending(), zero, &mut evicted).is_err(),
        "not alone any more"
    );
    assert!(evicted.is_empty());
}

/// Expired entries are swept by a put, so they make room under the count
/// ceiling; they are evicted, live ones never are.
#[test]
fn expired_entries_make_room_under_the_ceiling() {
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(1, usize::MAX);
    let mut evicted = Vec::new();
    let stale = now
        .checked_sub(STASH_TTL + Duration::from_secs(1))
        .expect("monotonic clock far enough from its origin");
    let old = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("room");
    stash.backdate(old, stale);
    let fresh = stash
        .put(None, now, pending(), caps, &mut evicted)
        .expect("the expired entry was swept, so there is room");
    assert_eq!(evicted.len(), 1, "the expired entry left");
    assert!(!stash.entries.contains_key(&old));
    assert!(stash.entries.contains_key(&fresh));
}

/// `Stash::insert` hands the displaced entry back (the caller drops it
/// outside the lock) and keeps the held-byte count exact.  Uses a local
/// `Stash`, so it does not race the process-global one.
#[test]
fn insert_returns_the_displaced_entry() {
    let mut stash = local();
    let now = Instant::now();
    let each = pending().held_bytes();
    assert!(stash.insert(5, now, pending()).is_none(), "fresh token");
    let displaced = stash.insert(5, now, pending());
    assert!(displaced.is_some(), "the entry at token 5 is returned");
    assert_eq!(stash.held, each, "the displaced bytes are released");
    assert_eq!(stash.entries.len(), 1);
}

fn wire_status(wire: &[u8]) -> String {
    let len = usize::try_from(u32::from_be_bytes(wire[..4].try_into().unwrap())).unwrap();
    String::from_utf8_lossy(&wire[4..4 + len]).into_owned()
}

/// Its `()` is the handler's output type: Rust 1.88 infers none from a bare
/// `panic!`.
fn fail_handler() {
    panic!("handler panic under test");
}

/// Round 13.  Runs in a CHILD process: it builds the process-global
/// shared runtime (which fixes the runtime config other tests set) and
/// uses the global stash.
#[test]
fn resumable_dispatch_never_reruns_a_handler() {
    const CHILD_ENV: &str = "VESPERA_JNI_STASH_RESUMABLE_CHILD";
    const APP: &str = "stash_resumable_test";
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // Runs of `/big` only: the redeem check must show the stash served the
    // response without re-running that handler (its own counter).
    static BIG_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(
            std::env::current_exe().expect("current unit-test executable"),
        )
        .args([
            "--exact",
            "jni_impl::direct::stash::tests::resumable_dispatch_never_reruns_a_handler",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run isolated resumable child test");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated resumable test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    vespera_inprocess::register_app_named(APP, || {
        vespera_inprocess::Router::new()
            .route(
                "/panic",
                axum::routing::get(|| async {
                    CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    fail_handler();
                }),
            )
            .route(
                "/big",
                axum::routing::get(|| async {
                    BIG_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    "x".repeat(4096)
                }),
            )
    });
    let request_for = |path: &str| {
        let header = format!(r#"{{"v":1,"method":"GET","path":"{path}","app":"{APP}"}}"#);
        let mut request = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        request.extend_from_slice(header.as_bytes());
        request
    };
    let request = request_for("/panic");

    // An `out` below the 1 KiB minimum asks for it before the handler runs.
    let mut tiny = vec![0xAAu8; vespera_inprocess::MIN_DIRECT_OUT_BYTES - 1];
    let code = dispatch_resumable(&request, &mut tiny).expect("runtime");
    assert_eq!(
        code,
        direct_overflow_code(vespera_inprocess::MIN_DIRECT_OUT_BYTES)
    );
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::SeqCst), 0);
    // The handle area is zeroed (no stale token from an earlier overflow).
    assert_eq!(tiny[..STASH_HANDLE_LEN], [0; STASH_HANDLE_LEN]);
    assert_eq!(
        tiny[STASH_HANDLE_LEN..],
        [0xAA; vespera_inprocess::MIN_DIRECT_OUT_BYTES - 1 - STASH_HANDLE_LEN]
    );
    // A buffer shorter than the handle area is zeroed in full.
    let mut shorter = [0xAAu8; 4];
    assert!(dispatch_resumable(&request, &mut shorter).is_some());
    assert_eq!(shorter, [0; 4]);

    // A panicking handler's `500` wire fits the minimum: complete, and the
    // handler ran exactly once.
    let mut minimum = vec![0u8; vespera_inprocess::MIN_DIRECT_OUT_BYTES];
    let code = dispatch_resumable(&request, &mut minimum).expect("runtime");
    assert!(code >= 0, "the panic wire fits the minimum: {code}");
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(wire_status(&minimum).contains(r#""panicked":"true""#));

    // A response overflowing the minimum is stashed: a handle, redeemable
    // without a re-run of its handler.
    let mut small = vec![0u8; vespera_inprocess::MIN_DIRECT_OUT_BYTES];
    let code = dispatch_resumable(&request_for("/big"), &mut small).expect("runtime");
    let required = usize::try_from(-code).expect("an overflow");
    assert!(required > small.len(), "{code}");
    assert_eq!(BIG_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
    let token = u64::from_be_bytes(small[..8].try_into().unwrap());
    assert_ne!(token, 0, "the overflow left a stash handle");
    let mut big = vec![0u8; required];
    let written = fetch_into(jlong::try_from(token).unwrap(), &mut big);
    assert_eq!(usize::try_from(written).unwrap(), required);
    let header = wire_status(&big);
    assert!(header.contains(r#""status":200"#), "{header}");
    assert_eq!(BIG_CALLS.load(std::sync::atomic::Ordering::SeqCst), 1);
    reset_stash();

    // An error wire that overflows `out` without a handle: `-(len)`
    // and a zeroed handle area, never `Integer.MIN_VALUE`.
    let wire = closed_refusal_wire();
    let mut out = [0xAAu8; 16];
    assert_eq!(
        write_error_wire(&mut out, &wire),
        direct_overflow_code(wire.len())
    );
    assert_eq!(out[..STASH_HANDLE_LEN], [0; STASH_HANDLE_LEN]);
    assert_eq!(out[STASH_HANDLE_LEN..], [0xAA; 16 - STASH_HANDLE_LEN]);
    let mut fits = vec![0u8; wire.len()];
    assert_eq!(
        write_error_wire(&mut fits, &wire),
        direct_complete_code(wire.len())
    );
    assert_eq!(fits, wire);
}

/// A `Full` (exact-length) body overflows `out` before a single frame is
/// read, so the response holds its whole body while `held_bytes` reports
/// only the header.  The stash counts it at its full size: a second one is
/// refused under a byte ceiling the header-only count would have admitted
/// thousands of times over.
#[test]
fn an_unread_exact_length_body_counts_at_its_full_size() {
    const APP: &str = "stash_accounting_test";
    const BODY: usize = 1024 * 1024;
    vespera_inprocess::register_app_named(APP, || {
        vespera_inprocess::Router::new()
            .route("/full", axum::routing::get(|| async { "x".repeat(BODY) }))
    });
    let full = || {
        let header = format!(r#"{{"v":1,"method":"GET","path":"/full","app":"{APP}"}}"#);
        let mut request = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        request.extend_from_slice(header.as_bytes());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let mut out = vec![0u8; 1024];
        match rt.block_on(vespera_inprocess::dispatch_into_async_borrowed_resumable(
            &request, &mut out,
        )) {
            ResumableDirectWrite::Overflow(pending) => pending,
            ResumableDirectWrite::Complete(_) => panic!("a 1 MiB body overflows 1 KiB"),
        }
    };

    let pending = full();
    assert!(pending.is_exact());
    assert!(
        pending.held_bytes() < 4096,
        "the body is not read: only the header is held ({} bytes)",
        pending.held_bytes()
    );
    assert!(pending.required_bytes() > BODY);
    assert_eq!(stash_cost(&pending), pending.required_bytes());

    // Under a 1.5 MiB ceiling one fits, the second is refused.
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(usize::MAX, BODY + BODY / 2);
    let mut evicted = Vec::new();
    stash
        .put(None, now, pending, caps, &mut evicted)
        .expect("room for one");
    assert!(stash.held > BODY);
    let (refusal, _refused) = stash
        .put(None, now, full(), caps, &mut evicted)
        .expect_err("the full-size count reaches the ceiling");
    assert_eq!(refusal, Refusal::Full);

    // A body of unknown length still counts what it holds in memory.
    let unknown = pending_of_unknown_length();
    assert!(!unknown.is_exact());
    assert_eq!(stash_cost(&unknown), unknown.held_bytes());
}

/// A streamed (chunked, unknown-length) response that overflows a 1 KiB
/// `out`.
fn pending_of_unknown_length() -> PendingDirectResponse {
    pending_stream("/stream")
}

/// The body of `/bomb`: dropping it panics.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("body drop panic under test");
    }
}

fn pending_stream(path: &str) -> PendingDirectResponse {
    const APP: &str = "stash_accounting_stream_test";
    vespera_inprocess::register_app_named(APP, || {
        let chunk = || Ok::<_, std::io::Error>(vec![b'y'; 1024]);
        vespera_inprocess::Router::new()
            .route(
                "/stream",
                axum::routing::get(move || async move {
                    let chunks = (0..4).map(move |_| chunk());
                    axum::body::Body::from_stream(futures_util::stream::iter(chunks))
                }),
            )
            .route(
                "/bomb",
                axum::routing::get(move || async move {
                    let bomb = Bomb;
                    let chunks = (0..4).map(move |_| {
                        let _ = &bomb;
                        chunk()
                    });
                    axum::body::Body::from_stream(futures_util::stream::iter(chunks))
                }),
            )
    });
    let header = format!(r#"{{"v":1,"method":"GET","path":"{path}","app":"{APP}"}}"#);
    let mut request = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    request.extend_from_slice(header.as_bytes());
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let mut out = vec![0u8; 1024];
    match rt.block_on(vespera_inprocess::dispatch_into_async_borrowed_resumable(
        &request, &mut out,
    )) {
        ResumableDirectWrite::Overflow(pending) => pending,
        ResumableDirectWrite::Complete(_) => panic!("4 KiB overflows 1 KiB"),
    }
}

/// The sweep pops only the expired prefix of the time-ordered index, also
/// when token order and timestamp order disagree (a re-stashed entry keeps
/// its old token with a fresh timestamp), and the index stays in step with
/// the entries through removals, check-outs and re-puts.
#[test]
fn sweep_pops_only_the_expired_prefix_in_timestamp_order() {
    let mut stash = local();
    let now = Instant::now();
    let caps = limits(usize::MAX, usize::MAX);
    let mut evicted = Vec::new();
    let old = |secs: u64| {
        now.checked_sub(STASH_TTL + Duration::from_secs(secs))
            .expect("monotonic clock far enough from its origin")
    };
    let tokens: Vec<u64> = (0..5)
        .map(|_| {
            stash
                .put(None, now, pending(), caps, &mut evicted)
                .expect("room")
        })
        .collect();
    // Token order: t0 < t1 < … ; timestamp order: t3, t1 expired (t3 the
    // oldest), the rest live — a re-stash would produce exactly this shape.
    stash.backdate(tokens[3], old(20));
    stash.backdate(tokens[1], old(10));
    assert_eq!(stash.expiry.len(), 5);

    stash.sweep(now, STASH_TTL, &mut evicted);
    assert_eq!(evicted.len(), 2, "exactly the two expired entries left");
    assert!(!stash.entries.contains_key(&tokens[1]));
    assert!(!stash.entries.contains_key(&tokens[3]));
    for live in [tokens[0], tokens[2], tokens[4]] {
        assert!(stash.entries.contains_key(&live), "a live entry was swept");
    }
    assert_eq!(stash.expiry.len(), 3, "the index follows the entries");

    // Removal, check-out and re-put keep the index in step.
    assert!(stash.remove(tokens[0]).is_some());
    let (taken, bytes) = stash.check_out(tokens[2]).expect("stashed");
    assert_eq!(stash.expiry.len(), 1);
    drop(taken);
    stash
        .put(Some(tokens[2]), now, pending(), caps, &mut evicted)
        .expect("re-put");
    stash.release_checkout(bytes);
    assert_eq!(stash.expiry.len(), 2);
    assert_eq!(stash.entries.len(), 2);
    let indexed: Vec<u64> = stash.expiry.iter().map(|&(_, token)| token).collect();
    let mut keys: Vec<u64> = stash.entries.keys().copied().collect();
    let mut sorted = indexed.clone();
    sorted.sort_unstable();
    keys.sort_unstable();
    assert_eq!(sorted, keys);

    // A sweep with nothing expired touches nothing.
    let before = evicted.len();
    stash.sweep(now, STASH_TTL, &mut evicted);
    assert_eq!(evicted.len(), before);
    assert_eq!(stash.drain().len(), 2);
    assert!(stash.expiry.is_empty());
    assert_eq!(stash.held, 0);
}

/// The sweeper releases an abandoned entry at its TTL without any further
/// stash access, then stops (and re-arms on the next put).  Runs in a CHILD
/// process with a 100 ms TTL: the stash and its knobs are process-global.
#[test]
fn sweeper_releases_an_abandoned_entry_without_another_access() {
    const CHILD_ENV: &str = "VESPERA_JNI_STASH_SWEEPER_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(
            std::env::current_exe().expect("current unit-test executable"),
        )
        .args([
            "--exact",
            "jni_impl::direct::stash::tests::sweeper_releases_an_abandoned_entry_without_another_access",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("VESPERA_DIRECT_STASH_TTL_MS", "100")
        .output()
        .expect("run isolated sweeper child test");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated sweeper test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    assert_eq!(
        vespera_inprocess::direct_stash_ttl(),
        Duration::from_millis(100)
    );
    reset_stash();
    let (first, second) = (pending(), pending());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        put(None, first);
        assert!(lock_stash().sweeper, "the put armed the sweeper");
        tokio::time::sleep(Duration::from_millis(600)).await;
        let stash = lock_stash();
        assert!(stash.entries.is_empty(), "swept without another access");
        assert_eq!(stash.held, 0);
        assert!(!stash.sweeper, "the sweeper stopped on an empty stash");
    });
    rt.block_on(async {
        put(None, second);
        assert!(lock_stash().sweeper, "the next put re-armed it");
    });
    reset_stash();
}

/// Whichever call sweeps the stash drops the expired responses, so one whose
/// body panics in its `Drop` must fail neither that call nor the sweeper.
/// Runs in a child process: the stash is process-global.
#[test]
fn a_body_that_panics_when_dropped_fails_nobody_else() {
    const CHILD_ENV: &str = "VESPERA_JNI_STASH_DROP_PANIC_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(
            std::env::current_exe().expect("current unit-test executable"),
        )
        .args([
            "--exact",
            "jni_impl::direct::stash::tests::a_body_that_panics_when_dropped_fails_nobody_else",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run the isolated drop-panic child test");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated drop-panic test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let expired = Instant::now()
        .checked_sub(STASH_TTL * 2)
        .expect("monotonic clock far enough from its origin");
    // Two at once: a panic during the unwind of another one aborts.
    let plant = || {
        for token in [(); 2].map(|()| put(None, pending_stream("/bomb"))) {
            lock_stash().backdate(token, expired);
        }
    };

    // Swept by another request's overflow ...
    plant();
    let token = put(None, pending());
    assert_eq!(stashed_count(), 1);
    // ... and by its fetch, whose checkout is given back.
    plant();
    let mut out = vec![0; 1024];
    assert!(fetch_into(jlong::try_from(token).unwrap(), &mut out) > 0);
    assert_eq!((stashed_count(), lock_stash().checked_out), (0, 0));

    // Swept by the sweeper, which goes on and stops as usual.
    let bombs = [(); 2].map(|()| pending_stream("/bomb"));
    let short = Limits {
        ttl: Duration::from_millis(20),
        ..limits(usize::MAX, usize::MAX)
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        for bomb in bombs {
            stash_put_within(None, bomb, short).expect("room");
        }
        assert!(lock_stash().sweeper, "the put armed the sweeper");
        let started = Instant::now();
        while lock_stash().sweeper {
            assert!(started.elapsed() < Duration::from_secs(20), "never stopped");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    assert_eq!((stashed_count(), stashed_bytes()), (0, 0));

    // The shutdown's cleanup.
    plant();
    clear_stash();
    assert_eq!(stashed_count(), 0);
}

/// Records, when dropped, whether a Tokio context was entered.
struct ContextProbe(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for ContextProbe {
    fn drop(&mut self) {
        self.0.store(
            tokio::runtime::Handle::try_current().is_ok(),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

/// A stashed response dropped by a redemption native (a bare Java thread) is
/// dropped inside the shared runtime's context, so a body whose `Drop` needs
/// one (`tokio::spawn`, a timer) does not panic.  The runtime is never built
/// for it, and after the shutdown there is no context left to give.
///
/// Runs in a child process: it builds and shuts down the process-global
/// shared runtime, which the other unit tests of this binary share.
#[test]
fn a_stashed_response_is_dropped_inside_the_runtime_context() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const CHILD_ENV: &str = "VESPERA_JNI_STASH_DROP_CONTEXT_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(
            std::env::current_exe().expect("current unit-test executable"),
        )
        .args([
            "--exact",
            "jni_impl::direct::stash::tests::a_stashed_response_is_dropped_inside_the_runtime_context",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .expect("run the isolated drop-context child test");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated drop-context test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let seen = Arc::new(AtomicBool::new(true));
    let probe = || ContextProbe(Arc::clone(&seen));

    // Never built: dropped bare, and the drop does not build the runtime.
    drop_in_runtime([probe()]);
    assert!(!seen.load(Ordering::SeqCst));
    assert!(!vespera_inprocess::runtime::runtime_built());

    // Built (a dispatch ran): a bare thread drops inside its context ...
    drop(crate::jni_impl::runtime().expect("the shared runtime builds"));
    assert!(tokio::runtime::Handle::try_current().is_err());
    drop_in_runtime([probe()]);
    assert!(seen.load(Ordering::SeqCst));
    // ... and leaves the thread outside it again.
    assert!(tokio::runtime::Handle::try_current().is_err());

    // The after-the-lock guard of the sweeps does the same.
    seen.store(false, Ordering::SeqCst);
    drop(InRuntime(vec![probe()]));
    assert!(seen.load(Ordering::SeqCst));
    drop(InRuntime::<ContextProbe>(Vec::new()));

    // Already inside a context (a dispatch's `block_on`): dropped there.
    seen.store(false, Ordering::SeqCst);
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(async { drop_in_runtime([probe()]) });
    assert!(seen.load(Ordering::SeqCst));

    // Shut down: no context is left, the value is still dropped.
    assert!(crate::jni_impl::shutdown_runtime(Duration::from_secs(5)));
    drop_in_runtime([probe()]);
    assert!(!seen.load(Ordering::SeqCst));
}
