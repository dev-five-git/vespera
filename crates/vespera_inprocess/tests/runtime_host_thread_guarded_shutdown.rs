//! `shutdown_runtime` called by a host thread that stays entered in the
//! shared runtime's context (`RuntimeLease::block_on`) from inside ANOTHER
//! runtime's `block_on`, with a guard of the shared runtime held on top.
//!
//! The thread's current context is the shared runtime again, as between two
//! dispatches, but it is inside a section that must not block: running the
//! shutdown there unwound out of `shutdown_runtime` ("Cannot drop a runtime
//! in a context where blocking is not allowed") with the gate already
//! closed.  Like any other thread inside a runtime it hands the drain and
//! the stop to the background thread.  Own process: shutdown is
//! irreversible.
#![cfg(feature = "runtime")]

use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use vespera_inprocess::runtime::{
    block_on_shared_runtime, is_shared_runtime, runtime, runtime_built, runtime_shut_down,
    shutdown_runtime,
};

#[test]
fn an_entered_host_thread_guarded_inside_another_block_on_shuts_down_in_the_background() {
    assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    let shared = runtime().expect("runtime").handle();
    let detached = shared.spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });

    let other = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let accepted = other.block_on(async {
        let _guard = shared.enter();
        assert!(is_shared_runtime(&Handle::current()));
        shutdown_runtime(Duration::from_secs(5))
    });
    assert!(accepted, "the first shutdown");
    assert!(runtime_shut_down());
    assert!(block_on_shared_runtime(async { 1 }).is_none());

    // The background thread stops the runtime (bounded by a deadline that
    // only ends a run in which it never does).
    let deadline = Instant::now() + Duration::from_secs(60);
    while runtime_built() || !detached.is_finished() {
        assert!(Instant::now() < deadline, "the runtime was never stopped");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(other.block_on(detached).unwrap_err().is_cancelled());
}
