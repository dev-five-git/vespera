//! `shutdown_runtime_then` at its edges: a runtime that was never built (the
//! cleanup runs bare, nothing is built for it) and — each in a child process,
//! because shutdown is irreversible — a cleanup that panics (the runtime is
//! stopped first, then the panic propagates) and a shutdown requested from
//! inside a host thread's own dispatch (finished in the background: the
//! drain waits for that very dispatch).
#![cfg(feature = "runtime")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use vespera_inprocess::runtime::{
    block_on_shared_runtime, runtime, runtime_built, shutdown_runtime_then,
};

const CHILD_ENV: &str = "VESPERA_SHUTDOWN_CLEANUP_CHILD";

/// Whether this process is the child re-run of one scenario.
fn in_child() -> bool {
    std::env::var_os(CHILD_ENV).is_some()
}

/// Re-run `test` alone in a child process (with [`CHILD_ENV`] set).
fn run_in_child(test: &str) {
    let exe = std::env::current_exe().unwrap();
    let status = std::process::Command::new(exe)
        .args([test, "--exact", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .status()
        .unwrap();
    assert!(status.success(), "the child scenario {test} failed");
}

static BARE: AtomicBool = AtomicBool::new(false);

fn bare_cleanup() {
    BARE.store(
        tokio::runtime::Handle::try_current().is_err(),
        Ordering::SeqCst,
    );
}

fn panicking_cleanup() {
    panic!("intentional cleanup panic");
}

static CLEANED: AtomicBool = AtomicBool::new(false);

fn mark_cleaned() {
    CLEANED.store(true, Ordering::SeqCst);
}

#[test]
fn cleanup_of_a_never_built_runtime_runs_bare() {
    if in_child() {
        return;
    }
    assert!(shutdown_runtime_then(Duration::from_secs(1), bare_cleanup));
    assert!(BARE.load(Ordering::SeqCst), "no runtime, no context");
    assert!(!runtime_built(), "the shutdown built no runtime");
}

#[test]
fn a_panicking_cleanup_still_stops_the_runtime() {
    if !in_child() {
        run_in_child("a_panicking_cleanup_still_stops_the_runtime");
        return;
    }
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

#[test]
fn a_shutdown_from_inside_a_host_dispatch_finishes_in_the_background() {
    if !in_child() {
        run_in_child("a_shutdown_from_inside_a_host_dispatch_finishes_in_the_background");
        return;
    }
    // The dispatch holds a lease while it asks for the shutdown: waiting for
    // the drain there would wait for itself until the timeout.
    let started = Instant::now();
    let accepted = block_on_shared_runtime(async {
        let accepted = shutdown_runtime_then(Duration::from_secs(30), mark_cleaned);
        assert!(!CLEANED.load(Ordering::SeqCst), "the drain cannot be over");
        accepted
    });
    assert_eq!(accepted, Some(true));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "returned at once"
    );
    while !CLEANED.load(Ordering::SeqCst) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the background shutdown never finished"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(runtime().is_none());
}
