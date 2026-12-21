//! `RuntimeLease::block_on` on host threads (`feature = "runtime"`): a thread
//! that drove a dispatch stays entered in the shared runtime's context, a
//! thread already inside a Tokio context does not, a dispatch nested in a
//! drive runs on Tokio's own `block_on`, the driver polls without a
//! cooperative budget, and a streamed upload past the inline budget takes
//! the spinning wait, and a future may hold another runtime's `EnterGuard`
//! across its awaits.  The last test shuts the runtime down from an entered,
//! idle host thread, which must still drain synchronously.
//!
//! One sequential scenario (the runtime is process-global and the last step
//! shuts it down); every step runs on a thread of its own, because the state
//! under test is per-thread.
#![cfg(feature = "runtime")]

use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread::ThreadId;
use std::time::Duration;

use axum::Router;
use axum::routing::post;
use bytes::Bytes;
use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    FOREIGN_CONTEXT_PATIENCE, block_on_shared_runtime, runtime, shutdown_runtime,
};
use vespera_inprocess::{RequestChunk, dispatch_bidirectional_streaming, register_app_named};

/// Run `body` on a fresh thread (its per-thread state starts clean).
fn on_fresh_thread(body: impl FnOnce() + Send + 'static) {
    std::thread::spawn(body).join().unwrap();
}

#[test]
fn host_thread_scenario() {
    a_host_thread_stays_entered_after_its_first_drive();
    a_thread_inside_a_tokio_context_is_not_entered_for_good();
    a_dispatch_nested_in_a_drive_completes();
    the_driver_polls_without_a_cooperative_budget();
    an_upload_past_the_inline_budget_is_driven_to_completion();
    the_poll_first_entry_enters_a_fresh_thread_once();
    the_poll_first_entry_guards_a_thread_inside_another_context();
    a_foreign_guard_held_across_an_await_in_a_drive();
    an_entered_idle_host_thread_shuts_down_synchronously();
}

/// The poll-first entry (`RuntimeLease::enter_host`) takes the shared
/// context once for a fresh thread and then returns no guard: later calls
/// neither clone the handle nor change the context.
fn the_poll_first_entry_enters_a_fresh_thread_once() {
    on_fresh_thread(|| {
        let lease = runtime().expect("runtime");
        assert!(
            Handle::try_current().is_err(),
            "a fresh thread has no context"
        );
        assert!(lease.enter_host().is_none(), "first call enters for good");
        let shared = lease.handle().id();
        for _ in 0..3 {
            assert!(lease.enter_host().is_none(), "entered: no guard, no clone");
        }
        assert_eq!(Handle::current().id(), shared);
        // The driver still drives futures on this thread afterwards.
        assert_eq!(block_on_shared_runtime(async { 9 }), Some(9));
    });
}

/// A thread already inside another runtime's context gets a guard that
/// restores that context when dropped, as before.
fn the_poll_first_entry_guards_a_thread_inside_another_context() {
    on_fresh_thread(|| {
        let other = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let other_id = other.handle().id();
        let _outer = other.enter();
        let lease = runtime().expect("runtime");
        let shared = lease.handle().id();
        {
            let guard = lease.enter_host();
            assert!(guard.is_some(), "a foreign context gets a guard");
            assert_eq!(Handle::current().id(), shared);
        }
        assert_eq!(Handle::current().id(), other_id, "restored on drop");
    });
}

fn a_host_thread_stays_entered_after_its_first_drive() {
    on_fresh_thread(|| {
        assert!(
            Handle::try_current().is_err(),
            "a fresh thread has no context"
        );
        let inside = block_on_shared_runtime(async { Handle::try_current().is_ok() });
        assert_eq!(inside, Some(true));
        // Still entered between dispatches: Tokio code on this thread finds
        // the shared runtime…
        let handle = Handle::try_current().expect("the thread stays entered");
        let spawned = handle.spawn(async { 7 });
        // …and a second drive (no re-entry) still runs in its context.
        let joined = block_on_shared_runtime(async { spawned.await.unwrap() });
        assert_eq!(joined, Some(7));
        // Another runtime stacks on top and restores the shared context.
        let other = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let other_id = other.handle().id();
        assert_eq!(other.block_on(async { Handle::current().id() }), other_id);
        assert_eq!(Handle::current().id(), handle.id());
        // Other threads are unaffected.
        let elsewhere = std::thread::spawn(|| Handle::try_current().is_err());
        assert!(elsewhere.join().unwrap());
    });
}

fn a_thread_inside_a_tokio_context_is_not_entered_for_good() {
    on_fresh_thread(|| {
        let other = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let shared_id = runtime().expect("runtime").handle().id();
        {
            // A first dispatch under a foreign guard takes `Handle::block_on`
            // (the shared runtime's context for the future, as before)…
            let _guard = other.enter();
            let inside = block_on_shared_runtime(async { Handle::current().id() });
            assert_eq!(inside, Some(shared_id));
            assert_eq!(Handle::current().id(), other.handle().id());
        }
        // …and leaves the thread as it found it.
        assert!(Handle::try_current().is_err());
    });
}

fn a_dispatch_nested_in_a_drive_completes() {
    on_fresh_thread(|| {
        let nested = block_on_shared_runtime(async {
            // The outer future holds a wake-up of its own while the nested
            // drive waits on a timer.
            let outer = tokio::spawn(async { 1 });
            let inner = block_on_shared_runtime(async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                2
            });
            outer.await.unwrap() + inner.expect("runtime")
        });
        assert_eq!(nested, Some(3));
        // The drive ended: the thread dispatches directly again.
        assert_eq!(block_on_shared_runtime(async { 4 }), Some(4));
    });
}

/// Counts how often the wrapped future is polled.
struct CountPolls<F>(Pin<Box<F>>, Arc<AtomicUsize>);

impl<F: Future> Future for CountPolls<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.as_mut().poll(cx)
    }
}

/// The documented caveat: no cooperative budget, so an always-ready Tokio
/// source never forces a yield (one poll drains all of it), while a loop that
/// yields itself lets a timer fire.
fn the_driver_polls_without_a_cooperative_budget() {
    on_fresh_thread(|| {
        const READY: usize = 1_000;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for item in 0..READY {
            tx.send(item).unwrap();
        }
        drop(tx);
        let polls = Arc::new(AtomicUsize::new(0));
        let drained = block_on_shared_runtime(CountPolls(
            Box::pin(async move {
                let mut seen = 0;
                while rx.recv().await.is_some() {
                    seen += 1;
                }
                seen
            }),
            Arc::clone(&polls),
        ));
        assert_eq!(drained, Some(READY));
        assert_eq!(
            polls.load(Ordering::Relaxed),
            1,
            "1000 ready receives never returned Pending (a budget would after 128)"
        );

        let timed_out = block_on_shared_runtime(async {
            tokio::time::timeout(Duration::from_millis(20), async {
                loop {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .is_err()
        });
        assert_eq!(timed_out, Some(true), "a yielding loop lets the timer fire");
    });
}

/// A 6-chunk upload: three pulls inline, the rest through the producer while
/// the host thread waits for each chunk — first a fast producer (a chunk
/// arrives within the spin), then a slow one (the spin runs out and the
/// thread parks).
fn an_upload_past_the_inline_budget_is_driven_to_completion() {
    const CHUNK: usize = 1024;
    const CHUNKS: usize = 6;
    on_fresh_thread(|| {
        register_app_named("host_thread", || {
            Router::new().route(
                "/len",
                post(|body: Bytes| async move { body.len().to_string() }),
            )
        });
        let header = br#"{"v":1,"method":"POST","path":"/len","app":"host_thread"}"#;
        let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        wire.extend_from_slice(header);
        for delay in [Duration::ZERO, Duration::from_millis(3)] {
            let threads: Arc<Mutex<Vec<ThreadId>>> = Arc::default();
            let pull = {
                let threads = Arc::clone(&threads);
                let mut left = CHUNKS;
                move || {
                    let mut threads = threads.lock().unwrap();
                    threads.push(std::thread::current().id());
                    if threads.len() > 3 {
                        std::thread::sleep(delay);
                    }
                    drop(threads);
                    if left == 0 {
                        return RequestChunk::End;
                    }
                    left -= 1;
                    RequestChunk::Data(vec![b'x'; CHUNK])
                }
            };
            let mut body = Vec::new();
            let response = block_on_shared_runtime(dispatch_bidirectional_streaming(
                wire.clone(),
                pull,
                |chunk: &[u8]| {
                    body.extend_from_slice(chunk);
                    ControlFlow::Continue(())
                },
            ))
            .expect("runtime");
            assert!(response.len() > 4);
            assert_eq!(body, (CHUNKS * CHUNK).to_string().as_bytes());
            let caller = std::thread::current().id();
            let threads = threads.lock().unwrap();
            assert_eq!(threads.len(), CHUNKS + 1);
            assert_eq!(
                threads.iter().filter(|t| **t == caller).count(),
                3,
                "the default budget pulls three times on the host thread"
            );
        }
    });
}

/// A future driven on a host thread takes ANOTHER runtime's `EnterGuard`
/// and holds it across an await (a handler cannot — the guard is not `Send`
/// — but a future handed to the driver can).  The waits of the drive then
/// find that runtime as the thread's context, for longer than the patience:
/// what the future creates under the guard belongs to the guard's runtime
/// and completes when that runtime is driven elsewhere, a guard of a runtime
/// nobody drives does not get a wait on the shared runtime refused, and the
/// shared context is back when the guard goes — dropped by the future, with
/// the future, or by an unwind through the drive.
fn a_foreign_guard_held_across_an_await_in_a_drive() {
    fn current_thread() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }
    on_fresh_thread(|| {
        assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
        let shared = Handle::current().id();

        let driven = current_thread();
        let multi = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(|| driven.block_on(stop_rx).unwrap());
            for foreign in [&driven, &multi] {
                let seen = block_on_shared_runtime(async {
                    let before = Handle::current().id();
                    let guard = foreign.enter();
                    // This timer is the guard's runtime's.
                    tokio::time::sleep(FOREIGN_CONTEXT_PATIENCE * 2).await;
                    let during = Handle::current().id();
                    drop(guard);
                    // …and this one the shared runtime's again.
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    (before, during, Handle::current().id())
                });
                assert_eq!(seen, Some((shared, foreign.handle().id(), shared)));
                assert_eq!(Handle::current().id(), shared);
            }
            stop_tx.send(()).unwrap();
        });

        // A current-thread runtime nobody drives, entered across a wait on a
        // task of the shared runtime that outlasts the patience: the guard
        // blocks nothing, so the dispatch is not refused.  The guard is
        // dropped with the future here.
        let idle = current_thread();
        let joined = block_on_shared_runtime(async {
            let task = tokio::spawn(async {
                tokio::time::sleep(FOREIGN_CONTEXT_PATIENCE * 2).await;
                5
            });
            let _guard = idle.enter();
            task.await.unwrap()
        });
        assert_eq!(joined, Some(5));
        assert_eq!(Handle::current().id(), shared);

        // A panic of the future while it holds the guard unwinds through the
        // drive: the guard goes with the future, the thread is an entered
        // host thread again.
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            block_on_shared_runtime(async {
                let _guard = idle.enter();
                tokio::task::yield_now().await;
                panic!("the future panics under a foreign guard");
            })
        }));
        assert!(unwound.is_err());
        assert_eq!(Handle::current().id(), shared);
        assert_eq!(block_on_shared_runtime(async { 6 }), Some(6));
    });
}

/// Runs last: a host thread that dispatched earlier (and so stays entered)
/// still shuts the runtime down synchronously — `shutdown_runtime` returns
/// only once the runtime is gone.
fn an_entered_idle_host_thread_shuts_down_synchronously() {
    on_fresh_thread(|| {
        assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
        assert!(Handle::try_current().is_ok());
        let detached = runtime().expect("runtime").handle().spawn(async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        });
        assert!(shutdown_runtime(Duration::from_secs(5)));
        // Synchronous: the runtime is down already, its tasks cancelled.
        assert!(
            detached.is_finished(),
            "the runtime was stopped before the return"
        );
        assert!(block_on_shared_runtime(async { 1 }).is_none());
    });
}
