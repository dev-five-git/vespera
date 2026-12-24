//! Allocation budget of what the host entry points add around a dispatch
//! (`alloc_budget.rs` holds the dispatch itself): the cancellation registry,
//! the lease and the drive of the shared runtime, and the hand-over of a
//! response to a C host.  Deterministic counts of a counting allocator.
//!
//! One `#[test]`: the counters are process-wide.
#![cfg(feature = "ffi")]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ffi::c_void;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use axum::Router;
use axum::routing::post;
use vespera_inprocess::cancellable;
use vespera_inprocess::ffi::{VESPERA_OK, vespera_dispatch, vespera_dispatch_async, vespera_free};
use vespera_inprocess::runtime::{block_on_shared_runtime, set_runtime_worker_threads};

/// Reallocations of the whole process.
static REALLOCS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// `(allocations, reallocations)` of this thread: the test harness and a
    /// runtime worker that starts up allocate whenever they like.
    static COUNTS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

struct Counting;

// SAFETY: every method hands its arguments to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (allocs, reallocs) = COUNTS.get();
        COUNTS.set((allocs + 1, reallocs));
        // SAFETY: the caller's contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract; `ptr` came from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let (allocs, reallocs) = COUNTS.get();
        COUNTS.set((allocs, reallocs + 1));
        REALLOCS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract; `ptr` came from `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn app() -> Router {
    Router::new().route("/echo", post(|body: String| async { body }))
}

vespera_inprocess::ffi_app!(app);

/// Reallocations per response of the C ABI: its buffer has room to spare,
/// which is given back when it becomes the `Box<[u8]>` the host frees.  `0`
/// once dispatch builds a response in a buffer of its exact size: an exact
/// one is handed over as it is (unit test in `ffi.rs`).
const SHRINKS: usize = 1;

/// `(allocations, reallocations)` of `runs` runs of `op` on this thread, after
/// as many to warm up what is kept between them.
fn count(runs: usize, mut op: impl FnMut()) -> (usize, usize) {
    (0..runs).for_each(|_| op());
    let before = COUNTS.get();
    (0..runs).for_each(|_| op());
    let after = COUNTS.get();
    (after.0 - before.0, after.1 - before.1)
}

/// Reallocations of `runs` runs of `op` on all threads, warmed up alike.
fn process_reallocs(runs: usize, mut op: impl FnMut()) -> usize {
    (0..runs).for_each(|_| op());
    let before = REALLOCS.load(Ordering::SeqCst);
    (0..runs).for_each(|_| op());
    REALLOCS.load(Ordering::SeqCst) - before
}

/// Register, run and deregister a future that waits `waits` times.
fn cancellable_run(waits: usize) {
    let (_token, run) = cancellable(async move {
        for _ in 0..waits {
            tokio::task::yield_now().await;
        }
    });
    let mut run = pin!(run);
    let mut cx = Context::from_waker(Waker::noop());
    let polls = std::iter::repeat_with(|| run.as_mut().poll(&mut cx));
    assert_eq!(polls.take_while(Poll::is_pending).count(), waits);
}

unsafe extern "C" fn on_response(user_data: *mut c_void, response: *mut u8, len: usize) {
    // SAFETY: `user_data` is the leaked sender of `dispatch_async`; the
    // response is this callback's and freed once.
    unsafe {
        let sender = &*user_data.cast::<mpsc::SyncSender<usize>>();
        vespera_free(response, len);
        let _ = sender.send(len);
    }
}

#[test]
fn the_host_entry_points_stay_within_their_allocation_budget() {
    // One worker: the warm-up runs of an async dispatch have started it.
    assert!(set_runtime_worker_threads(1));
    assert_eq!(vespera_init(), VESPERA_OK);

    // The registry keeps the room of its maps; an entry is a waker, not an
    // allocation of its own.
    assert_eq!(count(1000, || cancellable_run(0)), (0, 0), "ready at once");
    assert_eq!(count(1000, || cancellable_run(3)), (0, 0), "waits");

    let drive = || assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    assert_eq!(count(1000, drive), (0, 0), "lease + drive");

    let header = br#"{"v":1,"method":"POST","path":"/echo"}"#;
    let mut request = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    request.extend_from_slice(header);
    for body in [0, 10, 1000, 100_000] {
        request.resize(4 + header.len() + body, b'x');
        let (mut out, mut out_len) = (std::ptr::null_mut(), 0);
        let (_, reallocs) = count(20, || {
            // SAFETY: a live request; the response is freed once.
            unsafe {
                let code = vespera_dispatch(
                    request.as_ptr(),
                    request.len(),
                    &raw mut out,
                    &raw mut out_len,
                );
                assert_eq!(code, VESPERA_OK);
                vespera_free(out, out_len);
            }
            assert!(out_len > body);
        });
        assert_eq!(reallocs, 20 * SHRINKS, "vespera_dispatch, {body} bytes");

        let (sender, responses) = mpsc::sync_channel::<usize>(1);
        let user_data = Box::into_raw(Box::new(sender)).cast::<c_void>();
        let reallocs = process_reallocs(20, || {
            // SAFETY: a live request; the leaked sender outlives the callback.
            let code = unsafe {
                vespera_dispatch_async(
                    request.as_ptr(),
                    request.len(),
                    Some(on_response),
                    user_data,
                )
            };
            assert_eq!(code, VESPERA_OK);
            let len = responses.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(len > body);
        });
        assert_eq!(reallocs, 20 * SHRINKS, "async, {body} bytes");
    }
}
