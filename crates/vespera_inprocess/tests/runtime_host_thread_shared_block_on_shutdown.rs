//! `shutdown_runtime` called by a host thread that stays entered in the
//! shared runtime's context (`RuntimeLease::block_on`) from inside Tokio's
//! own `Handle::block_on` of that same runtime.
//!
//! The thread is the host's, so it may wait for the drain, and its context
//! is the shared runtime's, so it does — but Tokio refuses to stop a runtime
//! from inside a `block_on` ("Cannot drop a runtime in a context where
//! blocking is not allowed"), which unwound out of `shutdown_runtime` with
//! the gate already closed.  The shutdown now leaves that section for its
//! duration (`block_in_place`) and stays synchronous.  Own process: shutdown
//! is irreversible.
#![cfg(feature = "runtime")]

use std::time::Duration;

use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    block_on_shared_runtime, is_shared_runtime, runtime, runtime_built, runtime_shut_down,
    shutdown_runtime,
};

#[test]
fn an_entered_host_thread_inside_the_shared_block_on_shuts_down_synchronously() {
    assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    let shared = runtime().expect("runtime").handle();
    assert!(is_shared_runtime(&Handle::current()), "entered for good");
    let detached = shared.spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });

    let accepted = shared.block_on(async {
        let accepted = shutdown_runtime(Duration::from_secs(5));
        // Synchronous: the runtime is gone before the call returns.
        assert!(!runtime_built(), "stopped before the return");
        // Back inside the `block_on` section the call left.
        assert!(Handle::try_current().is_ok());
        accepted
    });
    assert!(accepted, "the first shutdown");
    assert!(runtime_shut_down());
    assert!(detached.is_finished(), "its tasks were cancelled");
    assert!(block_on_shared_runtime(async { 1 }).is_none());
    assert!(!shutdown_runtime(Duration::ZERO));
    assert!(is_shared_runtime(&Handle::current()), "still entered");
}
