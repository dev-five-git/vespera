//! Claim-lifecycle tests: a dropped runtime releases its jobs, a finished or
//! exhausted job keeps its claim, and an unpolled job releases on drop.

use super::*;

static REVIVED_TICKS: AtomicUsize = AtomicUsize::new(0);
static REVIVE_SHADOW_TICKS: AtomicUsize = AtomicUsize::new(0);

fn revived_tick() -> JobFuture {
    Box::pin(async {
        REVIVED_TICKS.fetch_add(1, Ordering::SeqCst);
    })
}

fn revive_shadow_tick() -> JobFuture {
    Box::pin(async {
        REVIVE_SHADOW_TICKS.fetch_add(1, Ordering::SeqCst);
    })
}

/// Waits (bounded) until the claim of `(krate, name)` is released: the
/// runtime's task drop, not the `block_on` return, is what clears it.
fn wait_for_claim_release(krate: &'static str, name: &'static str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let released = STARTED_JOBS
            .lock()
            .unwrap()
            .get(&(krate, name))
            .is_some_and(|flag| !flag.load(Ordering::SeqCst));
        if released {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// A job whose scheduler died with its runtime (the end of a temporary
/// `Runtime`) is started again by a later factory call on a live runtime,
/// while a repeat call with a scheduler alive still dedups.
#[test]
fn a_job_is_started_again_once_its_runtime_is_dropped() {
    static ONCE: Once = Once::new();
    let job = |run| CronJob::new("* * * * * *", run).with_name("jobs::__revive_probe");
    let first = tokio::runtime::Runtime::new().unwrap();
    first.block_on(async { start_once_for_crate(&ONCE, "revive_crate", [job(revived_tick)]) });
    assert!(wait_for(&REVIVED_TICKS, 1), "first scheduler never fired");
    drop(first);
    assert!(
        wait_for_claim_release("revive_crate", "jobs::__revive_probe"),
        "a dropped runtime must release the job's claim"
    );

    let before = REVIVED_TICKS.load(Ordering::SeqCst);
    let second = tokio::runtime::Runtime::new().unwrap();
    second.block_on(async { start_once_for_crate(&ONCE, "revive_crate", [job(revived_tick)]) });
    assert!(
        wait_for(&REVIVED_TICKS, before + 1),
        "the job was not started again on the live runtime"
    );
    second.block_on(async {
        start_once_for_crate(&ONCE, "revive_crate", [job(revive_shadow_tick)]);
    });
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(REVIVE_SHADOW_TICKS.load(Ordering::SeqCst), 0);
}

/// A finished job keeps its claim: after a process-wide shutdown, and also
/// when the scheduler ended on its own (no occurrence left), so a later factory
/// call does not start it again. A future dropped unpolled releases the claim
/// only while the controller is live.
#[tokio::test]
async fn a_finished_job_keeps_its_claim() {
    let leak = |value| -> &'static AtomicBool { Box::leak(Box::new(AtomicBool::new(value))) };
    let job_with = |flag, expr| CronJob {
        claim: Some(flag),
        ..CronJob::new(expr, tick)
    };
    let stopped = controller();
    stopped.shutdown();
    let kept = leak(true);
    drop(run_job(job_with(kept, "* * * * * *"), stopped));
    assert!(kept.load(Ordering::SeqCst), "a shutdown keeps the claim");

    let released = leak(true);
    drop(run_job(job_with(released, "* * * * * *"), controller()));
    assert!(
        !released.load(Ordering::SeqCst),
        "a dropped live job releases its claim"
    );

    let finished = leak(true);
    run_job(job_with(finished, "0 0 0 1 1 * 1970"), controller()).await;
    assert!(
        finished.load(Ordering::SeqCst),
        "an exhausted job keeps its claim"
    );
}

static EXHAUSTED_RESTARTS: AtomicUsize = AtomicUsize::new(0);

/// An exhausted job (no occurrence left) started by one factory call is not
/// started again by a later call on the same live runtime: its claim survives
/// the natural end of its scheduler.
#[tokio::test]
async fn an_exhausted_job_is_not_restarted_by_a_later_factory_call() {
    static ONCE: Once = Once::new();
    let job = || CronJob::new("0 0 0 1 1 * 1970", tick).with_name("jobs::__exhausted_keep_probe");
    start_once_for_crate(&ONCE, "exhausted_keep_crate", [job()]);
    // The scheduler has no occurrence to wait for: it ends on its first poll.
    tokio::time::sleep(Duration::from_millis(50)).await;
    start_crate_jobs(&STARTED_JOBS, "exhausted_keep_crate", vec![job()], |_| {
        EXHAUSTED_RESTARTS.fetch_add(1, Ordering::SeqCst);
        true
    });
    assert_eq!(
        EXHAUSTED_RESTARTS.load(Ordering::SeqCst),
        0,
        "a later call must not restart an exhausted job"
    );
    let claim = STARTED_JOBS
        .lock()
        .unwrap()
        .get(&("exhausted_keep_crate", "jobs::__exhausted_keep_probe"))
        .map(|flag| flag.load(Ordering::SeqCst));
    assert_eq!(claim, Some(true), "the exhausted job keeps its claim");
}

static UNPOLLED_TICKS: AtomicUsize = AtomicUsize::new(0);

fn unpolled_tick() -> JobFuture {
    Box::pin(async {
        UNPOLLED_TICKS.fetch_add(1, Ordering::SeqCst);
    })
}

/// A runtime that is dropped before it ever polls the spawned scheduler (a
/// current-thread `block_on` that returns right after `start`) must still
/// release the claim, so a later call on a live runtime starts the job again.
#[test]
fn a_claim_is_released_when_the_runtime_drops_the_job_before_its_first_poll() {
    static ONCE: Once = Once::new();
    let job = |run| CronJob::new("* * * * * *", run).with_name("jobs::__unpolled_probe");
    let first = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    first.block_on(async { start_once_for_crate(&ONCE, "unpolled_crate", [job(unpolled_tick)]) });
    let claimed = STARTED_JOBS
        .lock()
        .unwrap()
        .get(&("unpolled_crate", "jobs::__unpolled_probe"))
        .is_some_and(|flag| flag.load(Ordering::SeqCst));
    assert!(claimed, "the spawn must have claimed the job");
    drop(first);
    assert!(
        wait_for_claim_release("unpolled_crate", "jobs::__unpolled_probe"),
        "an unpolled job dropped with its runtime must release its claim"
    );

    let second = tokio::runtime::Runtime::new().unwrap();
    second.block_on(async { start_once_for_crate(&ONCE, "unpolled_crate", [job(unpolled_tick)]) });
    assert!(
        wait_for(&UNPOLLED_TICKS, 1),
        "the job was not started again on the live runtime"
    );
}
