//! `shutdown_runtime_then` requested from inside a host thread's own
//! dispatch (`RuntimeLease::block_on`): the dispatch holds a lease the drain
//! waits for, so the call refuses new dispatches, returns at once and the
//! drain + cleanup finish on a background thread.  Own process: shutdown is
//! irreversible.
#![cfg(feature = "runtime")]

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use vespera_inprocess::runtime::{block_on_shared_runtime, runtime, shutdown_runtime_then};

/// Set (and signalled) by the cleanup.
static CLEANED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn mark_cleaned() {
    *CLEANED.0.lock().unwrap() = true;
    CLEANED.1.notify_all();
}

#[test]
fn a_shutdown_from_inside_a_host_dispatch_finishes_in_the_background() {
    let started = Instant::now();
    let accepted = block_on_shared_runtime(async {
        // Waiting for the drain here would wait for this very dispatch
        // until the timeout.
        let accepted = shutdown_runtime_then(Duration::from_secs(30), mark_cleaned);
        assert!(!*CLEANED.0.lock().unwrap(), "the drain cannot be over");
        accepted
    });
    assert_eq!(accepted, Some(true));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "returned at once"
    );
    let (cleaned, timeout) = CLEANED
        .1
        .wait_timeout_while(
            CLEANED.0.lock().unwrap(),
            Duration::from_secs(20),
            |cleaned| !*cleaned,
        )
        .unwrap();
    assert!(
        *cleaned && !timeout.timed_out(),
        "the background shutdown never finished"
    );
    assert!(runtime().is_none());
}
