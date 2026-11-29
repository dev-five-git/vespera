//! R52-MR5-M1 end to end through rustc: a `#[vespera::cron]` function that a
//! `macro_rules!` invocation generates inside an inline module is placed in
//! that module, and a literal same-named job in a sibling inline module is not
//! confused with it. Before the fix `vespera!` emitted `crate::sweep()` (E0425)
//! or called `b::sweep` twice and never ran `a::sweep`.
//!
//! Lives in its own test binary: the cron scheduler is process-wide.

#![cfg(feature = "cron")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub static RUNS_A: AtomicUsize = AtomicUsize::new(0);
pub static RUNS_B: AtomicUsize = AtomicUsize::new(0);

macro_rules! job {
    ($name:ident, $counter:expr) => {
        #[allow(clippy::unused_async)]
        #[vespera::cron("* * * * * *")]
        pub async fn $name() {
            $counter.fetch_add(1, Ordering::SeqCst);
        }
    };
}

// Generated inside `mod a`: the job is `crate::a::sweep`.
pub mod a {
    use std::sync::atomic::Ordering;

    job!(sweep, crate::RUNS_A);
}

// A literal job with the same name in a sibling inline module.
pub mod b {
    use std::sync::atomic::Ordering;

    #[allow(clippy::unused_async)]
    #[vespera::cron("* * * * * *")]
    pub async fn sweep() {
        crate::RUNS_B.fetch_add(1, Ordering::SeqCst);
    }
}

fn create_app() -> vespera::axum::Router {
    // `dir` names a folder with no `#[route]` (the crate has no `src/routes`).
    vespera::vespera!(dir = "cron", title = "cron placement", version = "1.0.0")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn macro_generated_and_same_named_literal_jobs_both_run() {
    let _app = create_app();
    let deadline = Instant::now() + Duration::from_secs(10);
    while RUNS_A.load(Ordering::SeqCst) == 0 || RUNS_B.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "a runs = {}, b runs = {}",
            RUNS_A.load(Ordering::SeqCst),
            RUNS_B.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
