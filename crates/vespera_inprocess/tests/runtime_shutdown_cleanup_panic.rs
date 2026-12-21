//! A `shutdown_runtime_then` cleanup that panics: the runtime is stopped
//! first, then the panic propagates to the caller.  Own process: shutdown is
//! irreversible.
#![cfg(feature = "runtime")]

use std::time::Duration;

use vespera_inprocess::runtime::{
    block_on_shared_runtime, runtime, runtime_built, shutdown_runtime_then,
};

fn panicking_cleanup() {
    panic!("intentional cleanup panic");
}

#[test]
fn a_panicking_cleanup_still_stops_the_runtime() {
    assert_eq!(block_on_shared_runtime(async { 1 }), Some(1));
    assert!(runtime_built());
    let detached = runtime().expect("runtime").handle().spawn(async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let outcome = std::panic::catch_unwind(|| {
        shutdown_runtime_then(Duration::from_secs(5), panicking_cleanup)
    });
    assert!(outcome.is_err(), "the cleanup panic propagates");
    assert!(detached.is_finished(), "the runtime was stopped first");
    assert!(!runtime_built());
    assert!(runtime().is_none());
}
