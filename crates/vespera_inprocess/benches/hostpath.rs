//! Host-path criterion benchmarks: the shapes the foreign hosts (JNI, C ABI)
//! drive through the **shared** runtime (`runtime::block_on_shared_runtime`),
//! plus contended scaling reports.  Opt-in (not part of the PR bench gate):
//!
//! ```text
//! cargo bench -p vespera_inprocess --features runtime --bench hostpath
//! cargo bench -p vespera_inprocess --features runtime --bench hostpath -- host_bidi
//! VESPERA_HOSTPATH_SCALING=1 cargo bench ... --bench hostpath -- --bench scaling
//! ```
//!
//! Groups: `host_sync` (buffered GET), `host_bidi` (bidirectional uploads of
//! 64 B / 300 KiB / 1 MiB — plus the 1 MiB one declaring its length and a
//! 1 MiB echo through both drivers: the inline fast path, the inline budget edge and
//! the producer path), `host_upload` (1 / 16 / 64 MiB through the producer,
//! fast and slow handler), `host_frames` (header-first SSE-like stream),
//! `host_async` (1000 `cancellable` spawned dispatches).  With
//! `VESPERA_HOSTPATH_SCALING=1`, printed `scaling` reports: `T` OS threads
//! hammering the shared runtime (sync GET and inline bidirectional).

use std::alloc::{GlobalAlloc, Layout};
use std::ops::ControlFlow;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::Path,
    response::Response,
    routing::{get, post},
};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use http_body_util::BodyExt;
use vespera_inprocess::runtime::{block_on_shared_runtime, runtime, try_acquire_async_permit};
use vespera_inprocess::{
    RequestChunk, cancel, cancellable, dispatch_bidirectional_streaming, dispatch_from_bytes_async,
    dispatch_streaming_with_header_async,
};

struct Counting;

static COUNTING: AtomicBool = AtomicBool::new(false);
/// Cleared by the `scaling` reports: the live-bytes counter is ONE atomic
/// every allocation of every thread would otherwise write, which made the
/// bench's own allocator the contended word the reports then measured.
static LIVE: AtomicBool = AtomicBool::new(true);
static CURRENT: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call unchanged to mimalloc; the atomics only observe sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !LIVE.load(Ordering::Relaxed) {
            return unsafe { mimalloc::MiMalloc.alloc(layout) };
        }
        let size = signed(layout.size());
        let now = CURRENT.fetch_add(size, Ordering::Relaxed) + size;
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        unsafe { mimalloc::MiMalloc.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if LIVE.load(Ordering::Relaxed) {
            CURRENT.fetch_sub(signed(layout.size()), Ordering::Relaxed);
        }
        unsafe { mimalloc::MiMalloc.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if !LIVE.load(Ordering::Relaxed) {
            return unsafe { mimalloc::MiMalloc.realloc(ptr, layout, new_size) };
        }
        let delta = signed(new_size) - signed(layout.size());
        let now = CURRENT.fetch_add(delta, Ordering::Relaxed) + delta;
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(new_size, Ordering::Relaxed);
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        unsafe { mimalloc::MiMalloc.realloc(ptr, layout, new_size) }
    }
}

fn signed(size: usize) -> isize {
    isize::try_from(size).unwrap_or(isize::MAX)
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Run `f` `iters` times with allocation counting on; print per-op allocs,
/// bytes and the peak heap above the starting live bytes.
fn report(label: &str, iters: usize, mut f: impl FnMut()) {
    if !LIVE.load(Ordering::Relaxed) {
        // A `scaling` run switched the live-bytes counter off for good.
        return;
    }
    f();
    let base = CURRENT.load(Ordering::Relaxed);
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    for _ in 0..iters {
        f();
    }
    COUNTING.store(false, Ordering::Relaxed);
    let peak = usize::try_from(PEAK.load(Ordering::Relaxed).saturating_sub(base)).unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    let per = |v: usize| v as f64 / iters as f64;
    eprintln!(
        "[hostpath] {label}: {:.2} allocs/op, {:.0} bytes/op, peak heap +{} KiB",
        per(ALLOCS.load(Ordering::Relaxed)),
        per(BYTES.load(Ordering::Relaxed)),
        peak / 1024
    );
}

fn heavy(group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>) {
    group.sample_size(20);
    group.warm_up_time(Duration::from_millis(500));
    group.measurement_time(Duration::from_secs(3));
}

async fn ok() -> &'static str {
    "ok"
}

/// Counts the request body (fast consumer).
async fn sink(body: Body) -> String {
    let mut total = 0usize;
    let mut stream = body;
    while let Some(Ok(frame)) = stream.frame().await {
        if let Ok(data) = frame.into_data() {
            total += data.len();
        }
    }
    total.to_string()
}

/// Buffers the request body and sends it back (the `/echo/bytes` shape of
/// `benches/dispatch.rs`).
async fn echo(body: Bytes) -> Bytes {
    body
}

/// Counts the request body, spinning ~20 µs per frame (slow consumer: the
/// channel fills and the producer waits for space).
async fn slow_sink(body: Body) -> String {
    let mut total = 0usize;
    let mut stream = body;
    while let Some(Ok(frame)) = stream.frame().await {
        if let Ok(data) = frame.into_data() {
            total += data.len();
            let until = Instant::now() + Duration::from_micros(20);
            while Instant::now() < until {
                std::hint::spin_loop();
            }
        }
    }
    total.to_string()
}

/// `n` small frames, each one waited for (a `yield_now` between them): the
/// tail delivers every frame and fires a flush hint, as for SSE.
async fn ticks(Path(n): Path<usize>) -> Response {
    let stream = futures_util::stream::unfold(0usize, move |i| async move {
        if i == n {
            return None;
        }
        tokio::task::yield_now().await;
        Some((
            Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(b"data: tick\n\n")),
            i + 1,
        ))
    });
    Response::new(Body::from_stream(stream))
}

fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        vespera_inprocess::register_app_named("_default", || {
            Router::new()
                .route("/ok", get(ok))
                .route("/sink", post(sink))
                .route("/echo", post(echo))
                .route("/slow_sink", post(slow_sink))
                .route("/ticks/{n}", get(ticks))
                .layer(axum::extract::DefaultBodyLimit::disable())
        });
        drop(runtime().expect("shared runtime"));
    });
}

fn wire(method: &str, path: &str) -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"{method}","path":"{path}"}}"#);
    let mut wire = Vec::with_capacity(4 + header.len());
    wire.extend_from_slice(&u32::try_from(header.len()).expect("len").to_be_bytes());
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// A pull closure serving `total` bytes in `chunk`-byte `Vec`s, then `End`.
fn pull_of(total: usize, chunk: usize) -> impl FnMut() -> RequestChunk + Send + 'static {
    let mut remaining = total;
    move || {
        if remaining == 0 {
            return RequestChunk::End;
        }
        let len = remaining.min(chunk);
        remaining -= len;
        RequestChunk::Data(vec![0xA5u8; len])
    }
}

/// One bidirectional upload of `total` bytes through the shared runtime.
fn upload(path_wire: &[u8], total: usize, chunk: usize) {
    let mut echoed = Vec::new();
    let header = block_on_shared_runtime(dispatch_bidirectional_streaming(
        path_wire.to_vec(),
        pull_of(total, chunk),
        |c: &[u8]| {
            echoed.extend_from_slice(c);
            ControlFlow::Continue(())
        },
    ))
    .expect("runtime");
    assert!(header.len() > 4);
    assert_eq!(echoed, total.to_string().as_bytes(), "upload: short body");
}

/// One 1 MiB-class echo upload as a future (the caller picks the driver).
async fn echo_upload(path_wire: &[u8], total: usize) -> usize {
    let mut echoed = 0usize;
    let header = dispatch_bidirectional_streaming(
        path_wire.to_vec(),
        pull_of(total, CHUNK),
        |c: &[u8]| {
            echoed += c.len();
            ControlFlow::Continue(())
        },
    )
    .await;
    assert!(header.len() > 4);
    assert_eq!(echoed, total, "echo: short body");
    echoed
}

const CHUNK: usize = 256 * 1024;

fn bench_host_sync(c: &mut Criterion) {
    install();
    let get_ok = wire("GET", "/ok");
    let mut group = c.benchmark_group("host_sync");
    heavy(&mut group);
    let run = || block_on_shared_runtime(dispatch_from_bytes_async(get_ok.clone())).expect("rt");
    group.bench_function("ok", |b| b.iter(run));
    group.finish();
    report("host_sync ok", 2000, || drop(run()));
}

fn bench_host_bidi(c: &mut Criterion) {
    install();
    let post = wire("POST", "/sink");
    let mut group = c.benchmark_group("host_bidi");
    heavy(&mut group);
    // (id, total bytes): one inline chunk; 2 chunks + End = 3 pulls; 4 chunks.
    for (id, total) in [
        ("inline_64b", 64usize),
        ("three_pull_300k", 300 * 1024),
        ("four_chunk_1m", 1024 * 1024),
    ] {
        group.throughput(Throughput::Bytes(total as u64));
        group.bench_function(id, |b| b.iter(|| upload(&post, total, CHUNK)));
        report(&format!("host_bidi {id}"), 500, || {
            upload(&post, total, CHUNK);
        });
    }
    // The 4-chunk upload again, declaring its `Content-Length`: with the
    // default inline cap it is the same path as `four_chunk_1m` (3 inline
    // pulls, then the producer); run with `VESPERA_STREAMING_INLINE_PULLS=8`
    // to measure it pulled inline whole (no producer thread at all).
    let total = 1024 * 1024;
    let declared = {
        let header = format!(
            r#"{{"v":1,"method":"POST","path":"/sink","headers":{{"content-length":"{total}"}}}}"#
        );
        let mut wire = u32::try_from(header.len())
            .expect("len")
            .to_be_bytes()
            .to_vec();
        wire.extend_from_slice(header.as_bytes());
        wire
    };
    group.throughput(Throughput::Bytes(total as u64));
    group.bench_function("declared_1m", |b| {
        b.iter(|| upload(&declared, total, CHUNK));
    });
    // The same 1 MiB echo (4 chunks pulled, buffered by the handler, sent
    // back in one frame) driven by the two ways a host thread can drive a
    // dispatch on the shared runtime: `RuntimeLease::block_on` (the per-thread
    // park loop every synchronous host entry uses) and Tokio's own
    // `Handle::block_on`.  Their difference is the driver loop alone.
    let echo_wire = wire("POST", "/echo");
    let lease = runtime().expect("rt");
    group.bench_function("echo_1m_lease", |b| {
        b.iter(|| lease.block_on(echo_upload(&echo_wire, total)));
    });
    group.bench_function("echo_1m_handle", |b| {
        b.iter(|| lease.handle().block_on(echo_upload(&echo_wire, total)));
    });
    group.finish();
}

fn bench_host_upload(c: &mut Criterion) {
    install();
    let mut group = c.benchmark_group("host_upload");
    heavy(&mut group);
    group.sample_size(10);
    for (kind, path) in [("fast", "/sink"), ("slow", "/slow_sink")] {
        let post = wire("POST", path);
        for mib in [1usize, 16, 64] {
            let total = mib * 1024 * 1024;
            group.throughput(Throughput::Bytes(total as u64));
            group.bench_with_input(BenchmarkId::new(kind, mib), &mib, |b, _| {
                b.iter(|| upload(&post, total, CHUNK));
            });
            report(&format!("host_upload {kind} {mib} MiB"), 3, || {
                upload(&post, total, CHUNK);
            });
        }
    }
    group.finish();
}

fn bench_host_frames(c: &mut Criterion) {
    install();
    let mut group = c.benchmark_group("host_frames");
    heavy(&mut group);
    for n in [16usize, 256] {
        let get_ticks = wire("GET", &format!("/ticks/{n}"));
        let run = || {
            let mut seen = 0usize;
            let outcome = block_on_shared_runtime(dispatch_streaming_with_header_async(
                get_ticks.clone(),
                |_h: &[u8]| {},
                |c: &[u8]| {
                    seen += c.len();
                    ControlFlow::Continue(())
                },
            ))
            .expect("rt");
            assert_eq!(outcome, vespera_inprocess::StreamOutcome::Complete);
            assert_eq!(seen, n * 12);
        };
        group.throughput(Throughput::Elements(n as u64));
        group.bench_with_input(BenchmarkId::new("ticks", n), &n, |b, _| b.iter(run));
        report(&format!("host_frames ticks {n}"), 100, run);
    }
    group.finish();
}

fn bench_host_async(c: &mut Criterion) {
    const N: usize = 1000;
    install();
    let get_ok = wire("GET", "/ok");
    let mut group = c.benchmark_group("host_async");
    heavy(&mut group);
    group.throughput(Throughput::Elements(N as u64));
    let lease = runtime().expect("rt");
    let run = || {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(N);
        for _ in 0..N {
            let (_token, fut) = cancellable(dispatch_from_bytes_async(get_ok.clone()));
            let tx = tx.clone();
            lease.spawn(async move {
                let _ = fut.await;
                let _ = tx.send(());
            });
        }
        for _ in 0..N {
            rx.recv().expect("completion");
        }
    };
    group.bench_function("cancellable_1000", |b| b.iter(run));
    group.finish();
}

/// `T` threads × `op` on the shared runtime for a fixed window: total ops/s
/// and efficiency vs one thread.
fn scaling(label: &str, op: &(dyn Fn() + Sync)) {
    const WINDOW: Duration = Duration::from_millis(1_500);
    let mut base = 0u64;
    for threads in [1usize, 2, 4, 8, 16, 32, 64] {
        let total: u64 = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let started = Instant::now();
                        let mut ops = 0u64;
                        while started.elapsed() < WINDOW {
                            for _ in 0..64 {
                                op();
                            }
                            ops += 64;
                        }
                        ops
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("thread")).sum()
        });
        let per_sec = total * 1_000 / u64::try_from(WINDOW.as_millis()).unwrap_or(1);
        if threads == 1 {
            base = per_sec;
        }
        let ideal = base * u64::try_from(threads).unwrap_or(u64::MAX);
        eprintln!(
            "[hostpath] scaling {label} threads={threads}: {per_sec} ops/s, efficiency {}%",
            100 * per_sec / ideal.max(1)
        );
    }
}

fn bench_scaling(_c: &mut Criterion) {
    if std::env::var("VESPERA_HOSTPATH_SCALING").is_err() {
        return;
    }
    install();
    LIVE.store(false, Ordering::Relaxed);
    // The host-entry floor alone (lease + drive a ready future): what every
    // synchronous dispatch pays before the router runs.
    scaling("noop", &|| {
        block_on_shared_runtime(std::future::ready(())).expect("rt");
    });
    let get_ok = wire("GET", "/ok");
    scaling("sync_ok", &|| {
        drop(block_on_shared_runtime(dispatch_from_bytes_async(
            get_ok.clone(),
        )));
    });
    let post = wire("POST", "/sink");
    scaling("bidi_inline_64b", &|| upload(&post, 64, CHUNK));
    // The cancel registry alone: register, cancel and drop one token per op
    // (two shard locks), the contended path of every `dispatchAsync`.
    scaling("cancellable", &|| {
        let (token, fut) = cancellable(std::future::ready(()));
        std::hint::black_box(cancel(token));
        drop(fut);
    });
    // The slot under the in-flight cap that every async dispatch takes and
    // gives back.
    scaling("async_permit", &|| {
        drop(try_acquire_async_permit().expect("under the cap"));
    });
    // The poll-first host entry's own cost: a lease plus its context guard,
    // against the lease alone.  `lease_and_enter` is the former per-call
    // `enter()` (a handle clone per call); `lease_and_enter_host` is the
    // once-per-thread `enter_host()` the poll-first entry uses now.
    scaling("lease_only", &|| {
        drop(runtime().expect("rt"));
    });
    scaling("lease_and_enter", &|| {
        let lease = runtime().expect("rt");
        let _context = lease.enter();
    });
    scaling("lease_and_enter_host", &|| {
        let lease = runtime().expect("rt");
        let _context = lease.enter_host();
    });
}

criterion_group!(
    benches,
    bench_scaling,
    bench_host_sync,
    bench_host_bidi,
    bench_host_upload,
    bench_host_frames,
    bench_host_async,
);
criterion_main!(benches);
