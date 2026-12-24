//! Deterministic **allocation-budget gate** for the in-process dispatch
//! hot paths.
//!
//! The criterion timing benches drift ±8–10 % on shared CI runners, so
//! the `bench.yml` gate can only fire at a loose ±10 % threshold — a
//! genuine sub-10 % regression slips through.  The *number of heap
//! allocations per dispatch*, by contrast, is **deterministic**: identical
//! inputs allocate identically on every run, every machine.  A global
//! counting allocator records `alloc` / `realloc` calls so these tests
//! assert an exact per-op allocation budget — catching an accidental new
//! allocation (or a `Vec` that starts reallocating because a capacity
//! estimate regressed) at **zero noise**.  This is the Rust-side analogue
//! of the Java `PerfAllocBench`'s `getThreadAllocatedBytes` approach.
//!
//! Budgets are the exact counts measured per feature set, asserted as
//! **upper bounds**: a change that REMOVES allocations passes (and should
//! then tighten the budget); a change that ADDS one fails.
//!
//! All measurements run inside ONE `#[test]` so they execute
//! single-threaded — libtest runs test fns concurrently by default and the
//! allocator counter is process-global, so separate test fns would race.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::routing::{get, post};
use bytes::Bytes;
use serde_json::json;
use tokio::runtime::{Builder, Runtime};
use vespera_inprocess::{
    DirectWriteResult, RequestEnvelope, dispatch, dispatch_from_bytes, dispatch_into,
    dispatch_into_async_borrowed, dispatch_owned, dispatch_typed, register_app,
};

// ── Counting global allocator ────────────────────────────────────────

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static REALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method delegates to the `System` allocator with the exact
// same arguments; we only bump relaxed counters first, which cannot affect
// allocation correctness.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOCS.fetch_add(1, Ordering::Relaxed);
        // A grow requests its extra bytes; a shrink requests none.
        BYTES.fetch_add(new_size.saturating_sub(layout.size()), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

// ── Fixtures ─────────────────────────────────────────────────────────

async fn ping() -> &'static str {
    "pong"
}

async fn echo(body: Bytes) -> Bytes {
    body
}

/// Extracts the host principal (a shared handle: no field is copied).
async fn whoami(principal: vespera_inprocess::Principal) -> &'static str {
    ["user", "admin"][usize::from(principal.has_authority("ROLE_ADMIN"))]
}

/// Returns a `422` with a JSON `{"errors":[...]}` body so the wire path
/// exercises the `to_wire_bytes` 422 `validation_errors` hoist plus the
/// header-capacity estimate. Two realistic errors push the hoisted header
/// JSON past the `WIRE_HEADER_RESERVE` floor, so a build whose capacity
/// estimate ignores the hoisted errors reallocates once mid-serialize; the
/// validation-errors capacity estimate removes that realloc.
async fn validate_fail() -> axum::response::Response {
    use axum::response::IntoResponse;
    (
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        )],
        r#"{"errors":[{"path":"username","message":"length is lower than 3"},{"path":"email","message":"not a valid email"}]}"#,
    )
        .into_response()
}

/// A 1 KiB JSON response (a static body: the bytes are not allocated per
/// request, so the case measures the dispatch, not the handler).
async fn json_1k() -> axum::response::Response {
    use axum::response::IntoResponse;
    static BODY: [u8; 1024] = {
        let mut body = [b' '; 1024];
        body[0] = b'"';
        body[1023] = b'"';
        body
    };
    (
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        )],
        &BODY[..],
    )
        .into_response()
}

fn router() -> Router {
    Router::new()
        .route("/", get(ping))
        .route("/ping", get(ping))
        .route("/echo", post(echo))
        .route("/validate", post(validate_fail))
        .route("/json1k", get(json_1k))
        .route("/whoami", get(whoami))
}

fn install() {
    static INIT: Once = Once::new();
    INIT.call_once(|| register_app(router));
}

fn runtime() -> Runtime {
    Builder::new_current_thread().enable_all().build().unwrap()
}

/// Assemble `[u32 BE header_len | header JSON | body]` wire bytes with an
/// arbitrary request-header set.
fn encode(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let header_map: serde_json::Map<String, serde_json::Value> = headers
        .iter()
        .map(|(k, v)| ((*k).to_owned(), serde_json::Value::String((*v).to_owned())))
        .collect();
    let header = json!({ "v": 1, "method": method, "path": path, "headers": header_map });
    let header_bytes = serde_json::to_vec(&header).unwrap();
    let mut wire = Vec::with_capacity(4 + header_bytes.len() + body.len());
    wire.extend_from_slice(&u32::try_from(header_bytes.len()).unwrap().to_be_bytes());
    wire.extend_from_slice(&header_bytes);
    wire.extend_from_slice(body);
    wire
}

/// A bodyless GET of `path` carrying a host `principal` (name, 3 authorities,
/// 2 attributes).
fn principal_wire(path: &str) -> Vec<u8> {
    let header = format!(
        r#"{{"v":1,"method":"GET","path":"{path}","principal":{{"name":"alice","authorities":["ROLE_USER","ROLE_ADMIN","SCOPE_read"],"attributes":{{"tenant":"acme","sub":"42"}}}}}}"#
    );
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// The `status` of a complete wire response.
fn status_of(wire: &[u8]) -> u64 {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    header["status"].as_u64().unwrap()
}

/// The status a borrowed direct write of `wire` answers (must fit `out`).
fn borrowed_status(rt: &Runtime, wire: &[u8], out: &mut [u8]) -> u64 {
    let DirectWriteResult::Complete(n) = rt.block_on(dispatch_into_async_borrowed(wire, out))
    else {
        panic!("the response fits the 64 KiB out buffer");
    };
    status_of(&out[..n])
}

/// One measured allocation sample: TOTAL `alloc` calls, `realloc` calls
/// and bytes requested over `iters` ops (after `warmup` settling ops).
/// Totals, not per-op quotients: an integer division would hide a
/// regression that allocates on only some ops (one extra allocation every
/// other dispatch is +0.5 per op, truncated to +0).
struct Sample {
    allocs: usize,
    reallocs: usize,
    bytes: usize,
    iters: usize,
}

impl Sample {
    /// `alloc` + `realloc` calls over every measured op.
    const fn ops(&self) -> usize {
        self.allocs + self.reallocs
    }

    /// `total / iters` for display (fractional when not every op allocates
    /// the same).
    #[allow(clippy::cast_precision_loss)]
    fn per_op(&self, total: usize) -> f64 {
        total as f64 / self.iters as f64
    }
}

/// Run `op` `warmup` times to settle one-time lazy initialisation
/// (`OnceLock` routers / config), then measure `iters` ops against the
/// global counters.
fn measure(warmup: usize, iters: usize, mut op: impl FnMut()) -> Sample {
    for _ in 0..warmup {
        op();
    }
    let a0 = ALLOCS.load(Ordering::Relaxed);
    let r0 = REALLOCS.load(Ordering::Relaxed);
    let b0 = BYTES.load(Ordering::Relaxed);
    for _ in 0..iters {
        op();
    }
    Sample {
        allocs: ALLOCS.load(Ordering::Relaxed) - a0,
        reallocs: REALLOCS.load(Ordering::Relaxed) - r0,
        bytes: BYTES.load(Ordering::Relaxed) - b0,
        iters,
    }
}

const HEADERS_16: &[(&str, &str)] = &[
    ("host", "api.example.com"),
    ("user-agent", "Mozilla/5.0 (bench) Gecko/20100101"),
    ("accept", "application/json, text/plain, */*"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-language", "en-US,en;q=0.9"),
    ("content-type", "application/json"),
    (
        "authorization",
        "Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
    ),
    ("x-request-id", "01HV2N3M4P5Q6R7S8T9V0W1X2Y"),
    ("x-forwarded-for", "203.0.113.7"),
    ("x-forwarded-proto", "https"),
    ("referer", "https://app.example.com/dashboard"),
    ("cookie", "session=abc123; theme=dark; lang=en"),
    ("origin", "https://app.example.com"),
    ("cache-control", "no-cache"),
    ("connection", "keep-alive"),
    ("dnt", "1"),
];

/// The first 12 of [`HEADERS_16`], `content-type` included.
const HEADERS_12: &[(&str, &str)] = HEADERS_16.split_at(12).0;

/// The names of [`HEADERS_16`] as a Go host spells them: `X-Forwarded-For`.
fn canonical_names() -> Vec<String> {
    let canonical_case = |name: &str| -> String {
        name.split_inclusive('-')
            .map(|part| part[..1].to_ascii_uppercase() + &part[1..])
            .collect()
    };
    HEADERS_16
        .iter()
        .map(|(name, _)| canonical_case(name))
        .collect()
}

#[test]
fn allocation_budgets() {
    install();
    let rt = runtime();
    let mut out = vec![0u8; 64 * 1024];

    // ── Case A: bodyless GET via the borrowed direct-write path. No input
    // clone (borrows `wire`), no output `Vec` (writes into `out`), no body
    // copy — isolates the pure per-dispatch allocation floor.
    let wire_get = encode("GET", "/ping", &[], &[]);
    // Every case is checked to answer its real status once, so a budget can
    // never pass by measuring an error path (400 / 404) instead.
    assert_eq!(borrowed_status(&rt, &wire_get, &mut out), 200);
    let bodyless = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_get, &mut out));
    });

    // ── Case B: small POST echo (borrowed). Adds the one body-copy
    // allocation (`Bytes::copy_from_slice`) over Case A.
    let wire_post = encode(
        "POST",
        "/echo",
        &[("content-type", "application/json")],
        br#"{"k":1}"#,
    );
    assert_eq!(borrowed_status(&rt, &wire_post, &mut out), 200);
    let small_post = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_post, &mut out));
    });

    // ── Case C: 16-header POST (borrowed). Locks the request-header
    // handling allocation count — guards the content-type-scan fusion and
    // any future header-path allocation regression.  The request-header pair
    // `Vec` is now pre-reserved at `TYPICAL_HEADER_CAP` (16), so a 16-header
    // request fills WITHOUT the realloc the previous capacity-8 reserve paid
    // (realloc-free; was 1 realloc).
    let wire_hdrs = encode("POST", "/echo", HEADERS_16, br#"{"k":1}"#);
    assert_eq!(borrowed_status(&rt, &wire_hdrs, &mut out), 200);
    let headers_post = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_hdrs, &mut out));
    });

    // ── Case D: bodyless GET via the buffered materialise path
    // (`dispatch_from_bytes`). Includes the input `wire.clone()` and the
    // response `Vec` allocation the direct-write path avoids — guards the
    // primary FFI entry point.
    assert_eq!(status_of(&dispatch_from_bytes(wire_get.clone(), &rt)), 200);
    let materialise = measure(200, 2000, || {
        let _ = dispatch_from_bytes(wire_get.clone(), &rt);
    });

    // ── Case E: bodyless GET via `dispatch_into` (owned input clone, reused
    // out buffer) — the JNI `dispatchDirect` sync path shape.
    let DirectWriteResult::Complete(n) = dispatch_into(wire_get.clone(), &mut out, &rt) else {
        panic!("the response fits the 64 KiB out buffer");
    };
    assert_eq!(status_of(&out[..n]), 200);
    let direct_into = measure(200, 2000, || {
        let _ = dispatch_into(wire_get.clone(), &mut out, &rt);
    });

    // ── Case F: 422 JSON response via the buffered materialise path. The
    // `to_wire_bytes` 422 path hoists `{"errors":[...]}` into the wire
    // header's `validation_errors`. With the hoisted-errors length folded
    // into the capacity estimate the response `Vec` is sized to serialise the
    // header in one shot — the realloc a hoist-blind estimate paid is gone.
    let wire_validate = encode(
        "POST",
        "/validate",
        &[("content-type", "application/json")],
        br#"{"x":1}"#,
    );
    assert_eq!(
        status_of(&dispatch_from_bytes(wire_validate.clone(), &rt)),
        422
    );
    let validate_422 = measure(200, 2000, || {
        let _ = dispatch_from_bytes(wire_validate.clone(), &rt);
    });

    // ── Case G: 12-header POST (borrowed) that already carries
    // `content-type`: the request `HeaderMap` must be sized for exactly the
    // 12 headers (one 12-entry bucket), not 13 (http rounds 13 up to a
    // 24-entry table) — locked by the byte budget.
    let wire_h12 = encode("POST", "/echo", HEADERS_12, br#"{"k":1}"#);
    assert_eq!(borrowed_status(&rt, &wire_h12, &mut out), 200);
    let headers12_post = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_h12, &mut out));
    });

    // ── Case H: owned 2 KiB POST echo via the buffered materialise path.
    let body_2k = vec![b'x'; 2048];
    let wire_echo_2k = encode(
        "POST",
        "/echo",
        &[("content-type", "application/octet-stream")],
        &body_2k,
    );
    assert_eq!(
        status_of(&dispatch_from_bytes(wire_echo_2k.clone(), &rt)),
        200
    );
    let echo_2k = measure(200, 2000, || {
        let _ = dispatch_from_bytes(wire_echo_2k.clone(), &rt);
    });

    // ── Case I: borrowed DIRECT GET with 12 request headers answering a
    // 1 KiB JSON body.
    let wire_json_1k = encode("GET", "/json1k", HEADERS_12, &[]);
    assert_eq!(borrowed_status(&rt, &wire_json_1k, &mut out), 200);
    let json_1k = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_json_1k, &mut out));
    });

    // ── Case J: bodyless GET (borrowed) carrying a host `principal` (name,
    // 3 authorities, 2 attributes): parsed straight into the shared
    // `Principal` (`Arc`) request extension.
    let wire_principal = principal_wire("/ping");
    assert_eq!(borrowed_status(&rt, &wire_principal, &mut out), 200);
    let with_principal = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_principal, &mut out));
    });

    // ── Case K: Case J's principal, extracted by the handler. The extension
    // is a shared handle, so the extraction copies no field: K adds only the
    // `/whoami` route's own difference over J.
    let wire_whoami = principal_wire("/whoami");
    assert_eq!(borrowed_status(&rt, &wire_whoami, &mut out), 200);
    let extracted_principal = measure(200, 2000, || {
        let _ = rt.block_on(dispatch_into_async_borrowed(&wire_whoami, &mut out));
    });

    let mut more = more_cases(&rt, &mut out);
    more.extend(text_cases(&rt));

    // (label, sample, budget). Both totals are gated: allocation OPS
    // (`alloc` + `realloc` calls) and requested BYTES.  Both are
    // deterministic for a given build.
    let mut cases = vec![
        ("A bodyless-GET borrowed", &bodyless, BUDGET_A),
        ("B small-POST borrowed", &small_post, BUDGET_B),
        ("C 16-header-POST borrowed", &headers_post, BUDGET_C),
        ("D bodyless-GET materialise", &materialise, BUDGET_D),
        ("E bodyless-GET dispatch_into", &direct_into, BUDGET_E),
        ("F 422-validate materialise", &validate_422, BUDGET_F),
        ("G 12-header-POST borrowed", &headers12_post, BUDGET_G),
        ("H 2KiB-echo materialise", &echo_2k, BUDGET_H),
        ("I 12-header-GET 1KiB-JSON borrowed", &json_1k, BUDGET_I),
        ("J principal-GET borrowed", &with_principal, BUDGET_J),
        (
            "K principal-extracting-GET borrowed",
            &extracted_principal,
            BUDGET_K,
        ),
    ];
    cases.extend(
        more.iter()
            .map(|(name, sample, budget)| (*name, sample, *budget)),
    );
    check(&cases);
}

/// The request spellings that must cost no more than the plain ones.
fn more_cases(rt: &Runtime, out: &mut [u8]) -> Vec<(&'static str, Sample, Budget)> {
    let mut cases = Vec::new();
    let mut borrowed = |name, wire: &[u8], budget| {
        assert_eq!(borrowed_status(rt, wire, out), 200, "{name}");
        let sample = measure(200, 2000, || {
            let _ = rt.block_on(dispatch_into_async_borrowed(wire, out));
        });
        cases.push((name, sample, budget));
    };

    // ── Case L: `/` is the default `Uri`, so nothing is copied to parse it.
    let root = encode("GET", "/", &[], &[]);
    borrowed("L bodyless-GET of / borrowed", &root, BUDGET_L);

    // ── Case M: Case C as a Go host sends it (`X-Forwarded-For`): a common
    // name is known in any case.
    let names = canonical_names();
    let headers: Vec<(&str, &str)> = names
        .iter()
        .zip(HEADERS_16)
        .map(|(name, (_, value))| (name.as_str(), *value))
        .collect();
    let canonical = encode("POST", "/echo", &headers, br#"{"k":1}"#);
    borrowed("M canonical-case 16-header-POST", &canonical, BUDGET_C);

    // ── Case N: a value that is not ASCII (the servlet's Latin-1 view of
    // UTF-8 bytes) is mapped into the one allocation the header keeps.
    let korean: String = "\u{d64d}\u{ae38}\u{b3d9}, \u{c11c}\u{c6b8}"
        .bytes()
        .map(char::from)
        .collect();
    let latin1 = encode("GET", "/ping", &[("x-user-name", &korean)], &[]);
    borrowed("N non-ASCII-header GET borrowed", &latin1, BUDGET_N);

    // ── Case Q: a logged-in user's request as the Java proxy sends it (client
    // address, scheme, principal). With axum's own entries the extension map
    // outgrows its first allocation, so it starts with the larger one.
    if cfg!(feature = "connect-info") {
        let mut facts = principal_wire("/ping");
        facts.pop();
        facts.extend(br#","remote_addr":"203.0.113.7:51234","scheme":"https"}"#);
        let len = u32::try_from(facts.len() - 4).unwrap();
        facts[..4].copy_from_slice(&len.to_be_bytes());
        borrowed("Q host-facts GET borrowed", &facts, BUDGET_Q);
    }
    cases
}

/// The text envelope API.
fn text_cases(rt: &Runtime) -> Vec<(&'static str, Sample, Budget)> {
    let mut cases = Vec::new();

    // ── Case O: 16 headers and a separate query. The borrowed envelope's
    // strings are read, not cloned: only the body is copied.
    let app = router();
    let mut envelope = RequestEnvelope {
        method: "POST".to_owned(),
        path: "/echo".to_owned(),
        query: "page=2&limit=10".to_owned(),
        headers: canonical_names()
            .into_iter()
            .zip(HEADERS_16)
            .map(|(name, (_, value))| (name, (*value).to_owned()))
            .collect(),
        body: r#"{"k":1}"#.to_owned(),
        principal: None,
    };
    let typed = || rt.block_on(dispatch_typed(app.clone(), &envelope));
    assert_eq!(typed().status, 200);
    let sample = measure(200, 2000, || drop(typed()));
    cases.push(("O 16-header envelope dispatch_typed", sample, BUDGET_O));

    // ── Case P: Case O with the envelope moved in (cloned for each run:
    // 1 map, 32 header strings, method, path, query and body).
    let owned = || rt.block_on(dispatch_owned(app.clone(), envelope.clone()));
    assert_eq!(owned().status, 200);
    let sample = measure(200, 2000, || drop(owned()));
    cases.push(("P 16-header envelope dispatch_owned", sample, BUDGET_P));

    // ── Case R: Case O as text, with a 5 KiB JSON body: the text is written
    // into one allocation.
    envelope.body = serde_json::to_string(&vec![json!({"id": 1, "name": "alice"}); 200]).unwrap();
    let text = || rt.block_on(dispatch(app.clone(), &envelope));
    let answer: serde_json::Value = serde_json::from_str(&text()).unwrap();
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["body"], envelope.body.as_str());
    let sample = measure(200, 2000, || drop(text()));
    cases.push(("R 5KiB-JSON envelope dispatch", sample, BUDGET_R));
    cases
}

/// Print every case, then assert each against its budget.
fn check(cases: &[(&str, &Sample, Budget)]) {
    // Print every case first so a regression failure still shows the full
    // picture (the asserts below would otherwise stop at the first miss).
    for &(name, sample, budget) in cases {
        eprintln!(
            "VESPERA_ALLOC {name}: allocs/op={} reallocs/op={} bytes/op={} ops/op={} \
             (budget {} ops, {} bytes)",
            sample.per_op(sample.allocs),
            sample.per_op(sample.reallocs),
            sample.per_op(sample.bytes),
            sample.per_op(sample.ops()),
            budget.ops,
            budget.bytes
        );
    }
    // The budget is per op; compare the raw totals against `budget * iters`
    // so a fractional per-op excess still fails.
    for &(name, sample, budget) in cases {
        assert!(
            sample.ops() <= budget.ops * sample.iters,
            "{name} allocation regressed: {} alloc-ops/op \
             (allocs={}, reallocs={} over {} ops) exceeds budget {}",
            sample.per_op(sample.ops()),
            sample.allocs,
            sample.reallocs,
            sample.iters,
            budget.ops
        );
        assert!(
            sample.bytes <= budget.bytes * sample.iters,
            "{name} allocated bytes regressed: {} bytes/op exceeds budget {}",
            sample.per_op(sample.bytes),
            budget.bytes
        );
    }
}

/// Per-op allocation budget of one case: `alloc` + `realloc` calls, and
/// bytes requested (a grow counts its extra bytes).
#[derive(Clone, Copy)]
struct Budget {
    ops: usize,
    bytes: usize,
}

// Budgets — set to the EXACT per-op figures measured in a debug test build
// (the only profile CI runs this binary in; a release build boxes fewer
// `block_on` futures and can only count less).  Both figures are
// deterministic, so a change that ADDS one allocation (or one byte) trips
// the matching assert; one that REMOVES some passes and SHOULD then tighten
// the constant.  Most of each count is axum routing + tokio `block_on`
// (framework), not vespera wire code.
//
// The package-only figures are the same with `--no-default-features`,
// `connect-info`, `runtime`, `ffi` or `bench-support`.  The workspace
// figures apply on Linux, Windows and macOS CI (`Test`, `Test
// (windows-latest)`, `Test (macos-latest)`, branch coverage): there
// `tracing` is on (through `examples/testkit`) and the examples unify more
// dependency features, which add further framework allocations.  `tracing`
// is the cfg this binary can see, so it selects the workspace budgets; a
// package-only `--features tracing` run counts less and passes them.
const fn budget(package: (usize, usize), workspace: (usize, usize)) -> Budget {
    let (ops, bytes) = if cfg!(feature = "tracing") {
        workspace
    } else {
        package
    };
    Budget { ops, bytes }
}
// (ops, bytes) per op: (package, workspace).  Round 2 (2026-12) took every
// case down; see the PR "perf(inprocess): round-2 dispatch core" for the
// per-change table. Round 3: `vespera` no longer turns on axum's
// `original-uri` (-2 allocations / -112 bytes in the workspace build); the
// workspace keeps `matched-path` through `tracing` (+1 allocation / +16 bytes
// over the package figures). J: the principal is an `Arc` (+1 / +24 over the
// owned extension); K: extracting it copies nothing.
const BUDGET_A: Budget = budget((10, 924), (11, 940)); // bodyless GET, borrowed: no clone / no output Vec / no body copy
const BUDGET_B: Budget = budget((16, 1725), (17, 1741)); // A + body copy and box, header map; the value is prebuilt
const BUDGET_C: Budget = budget((24, 4461), (25, 4477)); // B with 16 headers (inline, no spill), 8 values of its own
const BUDGET_D: Budget = budget((12, 1197), (13, 1213)); // dispatch_from_bytes: +input clone +response Vec
const BUDGET_E: Budget = budget((11, 997), (12, 1013)); // dispatch_into: +input clone, reused out
const BUDGET_F: Budget = budget((17, 2119), (18, 2135)); // 422 materialise: realloc-free borrowed-string hoist
const BUDGET_G: Budget = budget((23, 3126), (24, 3142)); // borrowed: 12 headers incl. content-type, exact HeaderMap
const BUDGET_H: Budget = budget((17, 6128), (18, 6144)); // owned 2 KiB echo, materialised
const BUDGET_I: Budget = budget((19, 2438), (20, 2454)); // borrowed GET, 12 headers, 1 KiB JSON
const BUDGET_J: Budget = budget((22, 1709), (23, 1725)); // borrowed GET with a principal
const BUDGET_K: Budget = budget((22, 2117), (23, 2133)); // J + a handler extracting the principal
const BUDGET_L: Budget = budget((9, 919), (10, 935)); // A without the path copy
const BUDGET_N: Budget = budget((14, 1060), (15, 1076)); // A + the header map, one name and one value
const BUDGET_O: Budget = budget((30, 5168), (31, 5184)); // C + query join and response strings; no envelope clone
const BUDGET_P: Budget = budget((66, 7264), (67, 7280)); // O + the clone the run itself makes
const BUDGET_Q: Budget = budget((24, 1889), (25, 1905)); // J + address and scheme, in one map allocation
const BUDGET_R: Budget = budget((31, 16481), (32, 16497)); // O with a larger body, and the text in one piece
