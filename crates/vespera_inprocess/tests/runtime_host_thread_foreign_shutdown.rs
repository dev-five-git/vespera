//! `shutdown_runtime` called by a host thread that stays entered in the
//! shared runtime's context (`RuntimeLease::block_on`) while ANOTHER
//! runtime's `block_on` is active on it.
//!
//! The thread must not run the shutdown itself there: Tokio refuses to stop
//! a runtime from inside an asynchronous context ("Cannot drop a runtime in a
//! context where blocking is not allowed"), which used to unwind out of
//! `shutdown_runtime` with the gate already closed.  Like any other thread
//! inside a Tokio context it hands the drain and the stop to the background
//! thread.  Own process: shutdown is irreversible.
#![cfg(feature = "runtime")]

use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    block_on_shared_runtime, is_shared_runtime, runtime, runtime_built, runtime_shut_down,
    shutdown_runtime,
};

#[test]
fn an_entered_host_thread_inside_another_runtime_shuts_down_in_the_background() {
    assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    assert!(is_shared_runtime(&Handle::current()), "entered for good");
    let detached = runtime().expect("runtime").handle().spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });

    let other = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let accepted = other.block_on(async { shutdown_runtime(Duration::from_secs(5)) });
    assert!(accepted, "the first shutdown");
    // Dispatches are refused at once, whatever the background thread does.
    assert!(runtime_shut_down());
    assert!(block_on_shared_runtime(async { 1 }).is_none());
    assert!(!other.block_on(async { shutdown_runtime(Duration::ZERO) }));

    // The background thread stops the runtime (bounded by a deadline that
    // only ends a run in which it never does).
    let deadline = Instant::now() + Duration::from_secs(60);
    while runtime_built() || !detached.is_finished() {
        assert!(Instant::now() < deadline, "the runtime was never stopped");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(other.block_on(detached).unwrap_err().is_cancelled());
}
