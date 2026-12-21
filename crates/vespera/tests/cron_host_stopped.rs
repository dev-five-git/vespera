//! Cron jobs started from a host thread that still sits in the shared host
//! runtime's context after that runtime was shut down.
//!
//! A host thread that drove a dispatch stays entered for the rest of its
//! life, so `Handle::try_current()` answers the stopped runtime there.  Jobs
//! must not be spawned onto it (they would be cancelled on the spot and
//! recorded as started): outside a host-loaded library they get the dedicated
//! scheduler thread, inside one they are refused and stay retryable.
//!
//! Own test binary: the shutdown and `mark_host_loaded` are permanent.

#![cfg(all(feature = "cron", any(feature = "jni", feature = "ffi")))]

use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use vespera::cron::{CronJob, JobFuture};
use vespera::inprocess::runtime;

static TICKS: AtomicUsize = AtomicUsize::new(0);

fn tick() -> JobFuture {
    Box::pin(async {
        TICKS.fetch_add(1, Ordering::SeqCst);
    })
}

fn jobs() -> [CronJob; 1] {
    [CronJob::new("* * * * * *", tick)]
}

#[test]
fn a_stopped_host_runtime_is_not_a_runtime_to_start_jobs_on() {
    static STANDALONE: Once = Once::new();
    static HOST_LOADED: Once = Once::new();

    // This thread drives a dispatch, stays entered, and the runtime stops.
    assert_eq!(runtime::block_on_shared_runtime(async { 1 }), Some(1));
    assert!(runtime::shutdown_runtime(Duration::from_secs(5)));
    let stale = Handle::try_current().expect("the thread stays entered");
    assert!(runtime::is_shared_runtime(&stale));

    // Not host-loaded: the jobs run on the dedicated scheduler thread.
    vespera::cron::start_once(&STANDALONE, jobs());
    assert!(STANDALONE.is_completed());
    // The job is due every second; the bound only ends a run in which it
    // never fires, so it is generous enough for a starved runner.
    let deadline = Instant::now() + Duration::from_secs(60);
    while TICKS.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the job never ran");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Host-loaded: refused like on a thread without any context, and the
    // guard stays unset so the start is not recorded as done.
    runtime::mark_host_loaded();
    vespera::cron::start_once(&HOST_LOADED, jobs());
    assert!(
        !HOST_LOADED.is_completed(),
        "the stopped runtime refused it"
    );
}
