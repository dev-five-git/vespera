//! Deterministic **allocation budgets** for the bidirectional streaming
//! request path (the sibling of `alloc_budget.rs`, in its own binary so its
//! single `#[test]` owns the process-global counters).
//!
//! Two shapes, both driven like the JNI `dispatchFullStreaming*` symbols
//! drive them — a multi-thread runtime's `block_on` on a host thread:
//!
//! * **one-chunk inline body** (64 B + `End`): both pulls run inline on the
//!   `block_on` thread, no producer, channel or blocking thread;
//! * **4-chunk producer body** (4 × 256 KiB + `End`): the inline budget is
//!   spent, the `spawn_blocking` producer takes the rest through the bounded
//!   channel.
//!
//! Counted: every `alloc` / `realloc` in the process during the measured
//! dispatches (the producer thread's included; the runtime's idle workers
//! allocate nothing) — the host pull closure's own chunk `Vec`s too, so the
//! byte figures read "host chunks + engine overhead".  Budgets are upper
//! bounds: a change that adds an allocation fails, one that removes some
//! passes and should tighten them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use http_body_util::BodyExt;
use vespera_inprocess::{RequestChunk, dispatch_bidirectional_streaming, register_app_named};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method delegates to the `System` allocator with the exact
// same arguments; only relaxed counters are bumped first.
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
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const APP: &str = "alloc_budget_bidi";
const CHUNK: usize = 256 * 1024;

/// Counts the request body.
async fn sink(body: Body) -> String {
    let mut total = 0usize;
    let mut body = body;
    while let Some(Ok(frame)) = body.frame().await {
        total += frame.data_ref().map_or(0, bytes::Bytes::len);
    }
    total.to_string()
}

fn wire() -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"POST","path":"/sink","app":"{APP}"}}"#);
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// One upload of `chunks` chunks of `len` bytes; checks the echoed count.
fn upload(rt: &tokio::runtime::Runtime, wire: &[u8], chunks: usize, len: usize) {
    let mut left = chunks;
    let pull = move || {
        if left == 0 {
            return RequestChunk::End;
        }
        left -= 1;
        RequestChunk::Data(vec![0xA5; len])
    };
    let mut echoed = Vec::with_capacity(16);
    let _header = rt.block_on(dispatch_bidirectional_streaming(
        wire.to_vec(),
        pull,
        |c: &[u8]| {
            echoed.extend_from_slice(c);
            ControlFlow::Continue(())
        },
    ));
    assert_eq!(echoed, (chunks * len).to_string().as_bytes());
}

/// `(allocs, bytes)` over `iters` uploads, after 20 settling ones.
fn measure(iters: usize, mut op: impl FnMut()) -> (usize, usize) {
    for _ in 0..20 {
        op();
    }
    let (a0, b0) = (ALLOCS.load(Ordering::SeqCst), BYTES.load(Ordering::SeqCst));
    for _ in 0..iters {
        op();
    }
    (
        ALLOCS.load(Ordering::SeqCst) - a0,
        BYTES.load(Ordering::SeqCst) - b0,
    )
}

#[test]
fn bidirectional_allocation_budgets() {
    const ITERS: usize = 200;
    register_app_named(APP, || Router::new().route("/sink", post(sink)));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let wire = wire();

    let (inline_allocs, inline_bytes) = measure(ITERS, || upload(&rt, &wire, 1, 64));
    let (producer_allocs, producer_bytes) = measure(ITERS, || upload(&rt, &wire, 4, CHUNK));

    #[allow(clippy::cast_precision_loss)]
    let per = |v: usize| v as f64 / ITERS as f64;
    eprintln!(
        "VESPERA_ALLOC bidi inline 1x64B: allocs/op={} bytes/op={} (budget {BUDGET_INLINE} / {BUDGET_INLINE_BYTES} B)",
        per(inline_allocs),
        per(inline_bytes)
    );
    eprintln!(
        "VESPERA_ALLOC bidi producer 4x256KiB: allocs/op={} bytes/op={} (budget {BUDGET_PRODUCER} / {BUDGET_PRODUCER_BYTES} B)",
        per(producer_allocs),
        per(producer_bytes)
    );
    assert!(
        inline_allocs <= BUDGET_INLINE * ITERS + SLACK,
        "inline bidirectional allocations regressed: {} per op",
        per(inline_allocs)
    );
    assert!(
        inline_bytes <= BUDGET_INLINE_BYTES * ITERS + SLACK * 1024,
        "inline bidirectional bytes regressed: {} per op",
        per(inline_bytes)
    );
    assert!(
        producer_allocs <= BUDGET_PRODUCER * ITERS + SLACK,
        "producer bidirectional allocations regressed: {} per op",
        per(producer_allocs)
    );
    assert!(
        producer_bytes <= BUDGET_PRODUCER_BYTES * ITERS + SLACK * 1024,
        "producer bidirectional bytes regressed: {} per op",
        per(producer_bytes)
    );
}

// Budgets per upload (debug test build).  `tracing` selects the workspace
// column, as in `alloc_budget.rs` (more framework allocations there).
//
// Measured 2026-12 (local Windows), per upload:
//
// | case | before (r1) | `-p vespera_inprocess` | `-p ... --all-features` |
// |------|-------------|------------------------|-------------------------|
// | inline 1 x 64 B      | 26 allocs / 2329 B    | 20 / 1997 B    | 22 / 4101 B    |
// | producer 4 x 256 KiB | 32 allocs / 1052675 B | 27 / 1052375 B | 29 / 1054479 B |
//
// (before: the inline budget was 2, so the producer case then ran 2 pulls
// inline instead of 3.)  The workspace column (CI `Test` jobs: `tracing` on
// through `examples/testkit`, more unified dependency features) measured
// 22 / 4101 B and 29 / 1054479 B (`cargo test --workspace`, round 3: axum's
// `original-uri` is no longer on) on Windows and Linux, the same as
// `--all-features`; macOS CI counts one more allocation (64 bytes) in both, so
// the workspace budget is the macOS figure.
const fn budget(package: usize, workspace: usize) -> usize {
    if cfg!(feature = "tracing") {
        workspace
    } else {
        package
    }
}
const BUDGET_INLINE: usize = budget(20, 23);
const BUDGET_INLINE_BYTES: usize = budget(2_000, 4_170);
const BUDGET_PRODUCER: usize = budget(27, 30);
const BUDGET_PRODUCER_BYTES: usize = budget(1_052_380, 1_054_550);
/// Allocations a runtime may make once in a while during the measured
/// window (an occasional worker / timer bookkeeping allocation, not per
/// upload): the totals may exceed `budget * ITERS` by at most this.
const SLACK: usize = 8;
