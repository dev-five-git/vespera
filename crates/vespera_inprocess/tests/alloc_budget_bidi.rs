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
//! Counted per upload, every `alloc` / `realloc` — the host pull closure's own
//! chunk `Vec`s too, so the byte figures read "host chunks + engine overhead"
//! — split by thread: the host `block_on` thread, and every other thread (the
//! runtime workers, the producer's blocking thread). Each figure has an exact
//! **floor**, the minimum over the uploads, that must not rise (a change
//! that removes allocations passes and should tighten it), and a documented
//! allowance for the allocations only some uploads make because of thread
//! scheduling (see the budgets at the end). The single-thread inline case
//! has no allowance on the host thread: every upload allocates the same.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use http_body_util::BodyExt;
use vespera_inprocess::{RequestChunk, dispatch_bidirectional_streaming, register_app_named};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// `(allocs, bytes)` of the current thread: const-initialised, no
    /// destructor, so the allocator can bump it without allocating.
    static THREAD: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Count one allocation of `size` bytes, process-wide and for this thread.
fn bump(size: usize) {
    ALLOCS.fetch_add(1, Ordering::Relaxed);
    BYTES.fetch_add(size, Ordering::Relaxed);
    let _ = THREAD.try_with(|count| {
        let (allocs, bytes) = count.get();
        count.set((allocs + 1, bytes + size));
    });
}

struct Counting;

// SAFETY: every method delegates to the `System` allocator with the exact
// same arguments; only relaxed counters are bumped first.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump(new_size);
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

/// What one upload allocated: on the thread that drives it (the host's
/// `block_on` thread: request parse, routing, the handler, inline pulls) and
/// on every other thread (the runtime workers and the producer's blocking
/// thread), as `(allocs, bytes)` each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sample {
    host: (usize, usize),
    other: (usize, usize),
}

/// One [`Sample`] per upload, over `iters` uploads after 20 settling ones.
/// This binary's single test is the only code running, so the process-wide
/// counters minus the host thread's hold exactly what the other threads
/// allocated for the upload.
fn samples(iters: usize, mut op: impl FnMut()) -> Vec<Sample> {
    for _ in 0..20 {
        op();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let all = (ALLOCS.load(Ordering::SeqCst), BYTES.load(Ordering::SeqCst));
        let host = THREAD.with(Cell::get);
        op();
        let host = THREAD.with(Cell::get).sub(host);
        let all = (ALLOCS.load(Ordering::SeqCst), BYTES.load(Ordering::SeqCst)).sub(all);
        samples.push(Sample {
            host,
            other: all.sub(host),
        });
    }
    samples
}

/// Component-wise difference of two `(allocs, bytes)` counts.
trait Sub {
    fn sub(self, earlier: Self) -> Self;
}

impl Sub for (usize, usize) {
    fn sub(self, earlier: Self) -> Self {
        (self.0 - earlier.0, self.1 - earlier.1)
    }
}

/// Fill the blocking pool with idle threads: run `threads` blocking tasks at
/// once, each waiting until all have started, so each holds its own thread.
fn warm_blocking_pool(rt: &tokio::runtime::Runtime, threads: usize) {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
    let tasks: Vec<_> = (0..threads)
        .map(|_| {
            let barrier = std::sync::Arc::clone(&barrier);
            rt.spawn_blocking(move || {
                barrier.wait();
            })
        })
        .collect();
    for task in tasks {
        rt.block_on(task).unwrap();
    }
}

/// The component-wise `(min, max)` of `pick` over `samples`: each figure over
/// all the uploads, like [`median`]. (The order of the pairs compares the
/// bytes only between uploads that allocated equally often, so the bytes of
/// an outlier were not gated when another upload allocated once more.)
fn range(
    samples: &[Sample],
    pick: fn(&Sample) -> (usize, usize),
) -> ((usize, usize), (usize, usize)) {
    let allocs = || samples.iter().map(|s| pick(s).0);
    let bytes = || samples.iter().map(|s| pick(s).1);
    (
        (allocs().min().unwrap(), bytes().min().unwrap()),
        (allocs().max().unwrap(), bytes().max().unwrap()),
    )
}

/// `uploads` synthetic samples: the host at its inline floor, the other threads
/// as `other(i)` for upload `i` (the gate's self-test, see the test).
fn synthetic(uploads: usize, other: impl Fn(usize) -> (usize, usize)) -> Vec<Sample> {
    (0..uploads)
        .map(|i| Sample {
            host: (20, 1_933),
            other: other(i),
        })
        .collect()
}

/// The component-wise median of `pick` over `samples`: what a typical upload
/// allocated (a worker woken by scheduling in one upload of many does not move
/// it).
fn median(samples: &[Sample], pick: fn(&Sample) -> (usize, usize)) -> (usize, usize) {
    let mut allocs: Vec<usize> = samples.iter().map(|s| pick(s).0).collect();
    let mut bytes: Vec<usize> = samples.iter().map(|s| pick(s).1).collect();
    allocs.sort_unstable();
    bytes.sort_unstable();
    (allocs[allocs.len() / 2], bytes[bytes.len() / 2])
}

/// One per-thread figure of a case: its exact floor (the minimum over the
/// uploads, which must not rise), the allowance of a typical upload on top of
/// it (the median), and the allowance of the worst upload (scheduling outliers).
/// A regression every upload makes raises the minimum and fails the floor; one
/// that most uploads make raises the median; the worst-case allowance only
/// bounds the outliers.
struct Bound {
    floor: (usize, usize),
    typical: (usize, usize),
    extra: (usize, usize),
}

/// A figure whose typical upload is no more than its worst one allows.
const fn bound(floor: (usize, usize), extra: (usize, usize)) -> Bound {
    Bound {
        floor,
        typical: extra,
        extra,
    }
}

/// Check `pick` over `samples` against `bound`; returns the observed range.
fn check(name: &str, samples: &[Sample], pick: fn(&Sample) -> (usize, usize), bound: &Bound) {
    let (min, max) = range(samples, pick);
    let typical = median(samples, pick);
    eprintln!(
        "VESPERA_ALLOC bidi {name}: {min:?}..={max:?} median {typical:?} (floor {:?}, typical + at most {:?}, worst + at most {:?})",
        bound.floor, bound.typical, bound.extra
    );
    assert!(
        min.0 <= bound.floor.0 && min.1 <= bound.floor.1,
        "{name}: the floor regressed to {min:?} (budget {:?})",
        bound.floor
    );
    assert!(
        typical.0 <= min.0 + bound.typical.0 && typical.1 <= min.1 + bound.typical.1,
        "{name}: the typical upload {typical:?} exceeds the floor {min:?} by more than {:?}",
        bound.typical
    );
    assert!(
        max.0 <= min.0 + bound.extra.0 && max.1 <= min.1 + bound.extra.1,
        "{name}: {max:?} exceeds the floor {min:?} by more than {:?}",
        bound.extra
    );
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

    let inline = samples(ITERS, || upload(&rt, &wire, 1, 64));
    // Idle blocking threads before the producer case: a producer whose
    // previous thread has not yet returned to the pool takes another idle
    // one instead of spawning a thread (several allocations, timing-dependent).
    warm_blocking_pool(&rt, IDLE_BLOCKING_THREADS);
    let producer = samples(ITERS, || upload(&rt, &wire, 4, CHUNK));

    check("inline 1x64B host", &inline, |s| s.host, &INLINE_HOST);
    check("inline 1x64B other", &inline, |s| s.other, &INLINE_OTHER);
    check(
        "producer 4x256KiB host",
        &producer,
        |s| s.host,
        &PRODUCER_HOST,
    );
    check(
        "producer 4x256KiB other",
        &producer,
        |s| s.other,
        &PRODUCER_OTHER,
    );

    // The gate itself, on synthetic figures, after the measurements (so these
    // allocations are not counted): a quiet worker passes; one scheduling
    // outlier within the worst-case allowance passes; an outlier above it
    // fails; a typical upload above the typical allowance fails with the
    // minimum still at the floor; a worker allocation in every upload fails
    // the floor.
    let passes = |samples: &[Sample]| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            check("gate", samples, |s| s.other, &INLINE_OTHER);
        }))
        .is_ok()
    };
    assert!(
        passes(&synthetic(ITERS, |_| (0, 0))),
        "a quiet worker passes"
    );
    assert!(
        passes(&synthetic(ITERS, |i| if i == 0 {
            (8, 2_048)
        } else {
            (0, 0)
        })),
        "one outlier within the worst-case allowance passes"
    );
    assert!(
        !passes(&synthetic(ITERS, |i| if i == 0 {
            (9, 2_049)
        } else {
            (0, 0)
        })),
        "an outlier above the worst-case allowance fails"
    );
    assert!(
        !passes(&synthetic(ITERS, |i| if i < 120 {
            (5, 300)
        } else {
            (0, 0)
        })),
        "a typical upload above the typical allowance fails with the floor intact"
    );
    // Each allowance is inclusive, and each of its two figures gates alone.
    let most =
        |figure: (usize, usize)| synthetic(ITERS, move |i| if i < 120 { figure } else { (0, 0) });
    assert!(
        passes(&most((4, 256))),
        "a typical upload at the typical allowance passes"
    );
    assert!(
        !passes(&most((0, 257))),
        "the bytes of a typical upload gate alone"
    );
    assert!(
        !passes(&most((5, 0))),
        "the allocations of a typical upload gate alone"
    );
    assert!(
        !passes(&synthetic(ITERS, |i| if i == 0 {
            (0, 2_049)
        } else {
            (0, 0)
        })),
        "the bytes of an outlier gate alone"
    );
    assert!(
        !passes(&synthetic(ITERS, |i| match i {
            0 => (1, 0),
            1 => (0, 2_049),
            _ => (0, 0),
        })),
        "the bytes of an outlier gate beside an upload that allocates more often"
    );
    assert!(
        !passes(&synthetic(ITERS, |_| (0, 1))),
        "a byte more in every upload fails the floor"
    );
    assert!(
        !passes(&synthetic(ITERS, |_| (1, 64))),
        "a worker allocation in every upload fails the floor"
    );
}

// Per upload, debug test build. `tracing` selects the workspace figures, as
// in `alloc_budget.rs` (more framework allocations there).
//
// * host — the `block_on` thread: request parse, routing, the handler and
//   the inline pulls. The inline case runs ONLY there and is exact: every
//   upload allocates the same (`extra` 0). The producer case adds what the
//   host does while it waits: a host that finds the body or the producer
//   join not ready yet parks, and when it waits on the bounded producer join
//   it arms a timer (a `Sleep` / timer-wheel entry) — up to
//   `PRODUCER_HOST.extra` more, only under scheduling pressure.
// * other — the runtime workers and the producer's blocking thread. The
//   producer floor is the host chunk the producer pulls: it makes its
//   parker only when it has to wait. The extras are the runtime's: a
//   worker woken while the host thread waits may allocate a 32-byte
//   scheduler node, and a producer that found no idle blocking thread
//   spawns one (`IDLE_BLOCKING_THREADS` makes that rare).
//
// Measured 2026-12-24 (Windows): package host floors 20 / 1933 B (inline) and
// 25 / 790135 B (producer, 3 chunks pulled inline), other floors 0 and
// 1 / 262144 B (the 4th chunk). Workspace host floors: 21 / 1949 B and
// 26 / 790151 B. The macOS CI figures (23 / 4165 B and 30 / 792623 B, identical
// in every upload) are older, from when the dispatch future was so large that a
// debug `block_on` boxed it. Extras seen 2026-12-21 (100 runs x 200
// uploads with every core loaded): host +6 / +719 B, other +2 / +64 B.
const fn by_features(package: Bound, workspace: Bound) -> Bound {
    if cfg!(feature = "tracing") {
        workspace
    } else {
        package
    }
}
/// A workspace host floor: as measured on Windows and Linux, or on macOS CI,
/// whose host thread allocates a little more in every upload (the same count
/// in each one, so still an exact floor).
const fn per_os(windows_linux: (usize, usize), macos: (usize, usize)) -> (usize, usize) {
    if cfg!(target_os = "macos") {
        macos
    } else {
        windows_linux
    }
}
const INLINE_HOST: Bound = by_features(
    bound((20, 1_933), (0, 0)),
    bound(per_os((21, 1_949), (23, 4_165)), (0, 0)),
);
// The inline worker figure. Round 3 (CI `Rust branch coverage`, run
// 51048669178, Windows, llvm-cov build) saw one of 200 uploads with 4 allocations
// / 900 B on the runtime's other threads, the host at its exact 22 / 4101 B in
// every upload; the floor (0 / 0) is a worker that had nothing to do. A
// genuine per-dispatch allocation on a worker is in EVERY upload, so it raises
// the minimum and fails the exact floor, whatever the allowance. The typical
// allowance (the median: a regression most uploads make) keeps the old
// (4, 256); the worst-case allowance (8, 2_048) covers only the outliers of
// that run.
const INLINE_OTHER: Bound = Bound {
    floor: (0, 0),
    typical: (4, 256),
    extra: (8, 2_048),
};
const PRODUCER_HOST: Bound = by_features(
    bound((25, 790_135), (12, 2_048)),
    bound(per_os((26, 790_151), (30, 792_623)), (12, 2_048)),
);
const PRODUCER_OTHER: Bound = bound((1, 262_144), (16, 4_096));
/// Idle blocking threads made before the producer case.
const IDLE_BLOCKING_THREADS: usize = 4;
