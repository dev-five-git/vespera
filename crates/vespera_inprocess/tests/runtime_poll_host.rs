//! `RuntimeLease::poll_host` and `poll_idle_host`, the one poll a host thread
//! gives a dispatch before a worker takes it over (the poll-first entries of a
//! parked virtual thread and of an event loop), up to a handler that shuts the
//! runtime down in that poll.
//! Own process: shutdown is irreversible.
#![cfg(feature = "runtime")]

use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    RuntimeLease, block_on_shared_runtime, runtime, runtime_shut_down, shutdown_runtime,
};

/// `poll_idle_host`: a poll on an idle thread, and none inside a dispatch of
/// this thread or inside another runtime; the thread is as before afterwards.
fn an_event_loop_polls_nothing_inside_a_dispatch(lease: &RuntimeLease) {
    let mut cx = Context::from_waker(Waker::noop());
    let current = || Handle::try_current().map(|handle| handle.id()).ok();
    let shared = Some(lease.handle().id());

    let mut polls = 0;
    let mut nested = pin!(async { polls += 1 });
    let outer = pin!(async {
        let mut cx = Context::from_waker(Waker::noop());
        assert!(lease.poll_idle_host(nested.as_mut(), &mut cx).is_pending());
        current()
    });
    assert_eq!(lease.poll_idle_host(outer, &mut cx), Poll::Ready(shared));
    // Another runtime's context, on this thread, which stays inside the shared
    // one, and on a thread that never was.
    let other = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("another runtime");
    let inside_another = || {
        let _inside = other.enter();
        let mut cx = Context::from_waker(Waker::noop());
        let ran = pin!(async { current() });
        assert_eq!(lease.poll_idle_host(ran, &mut cx), Poll::Pending);
        assert_eq!(current(), Some(other.handle().id()));
    };
    inside_another();
    std::thread::scope(|scope| {
        scope.spawn(inside_another);
    });
    assert_eq!(current(), shared);
    // The caller polls it elsewhere.
    assert_eq!(lease.poll_idle_host(nested, &mut cx), Poll::Ready(()));
    assert_eq!(polls, 1);
}

#[test]
fn a_handler_polled_on_a_host_thread_does_not_wait_for_its_own_lease() {
    const TIMEOUT: Duration = Duration::from_secs(60);
    let lease = runtime().expect("runtime");
    let shared = lease.handle();
    let mut cx = Context::from_waker(Waker::noop());

    // Inside the shared runtime's context; one that waits is handed back.
    let mut waits = pin!(async {
        assert_eq!(Handle::current().id(), shared.id());
        tokio::task::yield_now().await;
        1
    });
    assert!(lease.poll_host(waits.as_mut(), &mut cx).is_pending());
    assert_eq!(lease.poll_host(waits, &mut cx), Poll::Ready(1));
    // A handler that dispatches again waits for that one.
    let nested = pin!(async {
        block_on_shared_runtime(async {
            tokio::task::yield_now().await;
            2
        })
    });
    assert_eq!(lease.poll_host(nested, &mut cx), Poll::Ready(Some(2)));

    an_event_loop_polls_nothing_inside_a_dispatch(&lease);

    let started = Instant::now();
    let stops = pin!(async { shutdown_runtime(TIMEOUT) });
    assert_eq!(lease.poll_host(stops, &mut cx), Poll::Ready(true));
    assert!(started.elapsed() < TIMEOUT / 2, "waited for its own lease");
    assert!(runtime_shut_down());
    drop(lease);
    assert!(runtime().is_none());
}
