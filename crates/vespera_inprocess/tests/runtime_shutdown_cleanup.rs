//! `shutdown_runtime_then` with a runtime that was never built: the cleanup
//! runs bare (there is no context to give) and nothing is built for it.  Own
//! process: shutdown is irreversible.
#![cfg(feature = "runtime")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vespera_inprocess::runtime::{runtime_built, shutdown_runtime_then};

static BARE: AtomicBool = AtomicBool::new(false);

fn bare_cleanup() {
    BARE.store(
        tokio::runtime::Handle::try_current().is_err(),
        Ordering::SeqCst,
    );
}

#[test]
fn cleanup_of_a_never_built_runtime_runs_bare() {
    assert!(shutdown_runtime_then(Duration::from_secs(1), bare_cleanup));
    assert!(BARE.load(Ordering::SeqCst), "no runtime, no context");
    assert!(!runtime_built(), "the shutdown built no runtime");
}
