//! `RuntimeLease::poll_host`, the one poll a host thread gives a dispatch
//! before a worker takes it over (the poll-first entry of a parked virtual
//! thread), up to a handler that shuts the runtime down in that poll.
//! Own process: shutdown is irreversible.
#![cfg(feature = "runtime")]

use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    block_on_shared_runtime, runtime, runtime_shut_down, shutdown_runtime,
};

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

    let started = Instant::now();
    let stops = pin!(async { shutdown_runtime(TIMEOUT) });
    assert_eq!(lease.poll_host(stops, &mut cx), Poll::Ready(true));
    assert!(started.elapsed() < TIMEOUT / 2, "waited for its own lease");
    assert!(runtime_shut_down());
    drop(lease);
    assert!(runtime().is_none());
}
