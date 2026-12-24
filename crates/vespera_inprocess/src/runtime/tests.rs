use super::*;

/// A host thread that entered the shared context for good exits: Tokio's
/// per-thread context drops the handle the forgotten guard left there,
/// the thread-local parker goes with the thread, and a clone of the
/// driver's waker that outlived both is still safe to wake (Miri checks
/// the destructors and the late wake).
#[test]
fn an_entered_host_thread_exits_and_its_waker_outlives_it() {
    let (waker_tx, waker_rx) = std::sync::mpsc::channel();
    let host = std::thread::spawn(move || {
        let joined = block_on_shared_runtime(async move {
            std::future::poll_fn(|cx| {
                waker_tx.send(cx.waker().clone()).unwrap();
                std::task::Poll::Ready(())
            })
            .await;
            // A real wait: a worker wakes this thread through the waker.
            tokio::spawn(async { 5 }).await.unwrap()
        });
        assert_eq!(joined, Some(5));
        assert!(HOST_THREAD.get() == HostThread::Entered);
        let current = tokio::runtime::Handle::try_current().expect("entered");
        assert!(is_shared_runtime(&current));
        assert!(lease_for_test().enter_host().is_none(), "already entered");
    });
    host.join().unwrap();
    let waker = waker_rx.recv().unwrap();
    waker.wake_by_ref();
    waker.wake();
    let foreign = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    assert!(!is_shared_runtime(foreign.handle()));
    // Miri runs one process per test and refuses to exit while the
    // runtime's workers live; elsewhere the runtime is shared with the
    // other tests of this binary and must keep running.
    #[cfg(miri)]
    assert!(shutdown_runtime(Duration::from_secs(60)));
}

fn lease_for_test() -> RuntimeLease {
    runtime().expect("the shared runtime")
}

#[test]
fn drain_reports_timeout_while_a_claim_is_alive() {
    GATE.force_enter(0);
    let claim = Claim(0);
    assert!(!drain_in_flight(Instant::now() + Duration::from_millis(5)));
    drop(claim);
    // The gate is the process's: a test running beside this one may hold
    // a lease of its own at this instant (a dispatch through the shared
    // runtime), so the drain is given time to see it go.  It returns as
    // soon as the count is zero.
    assert!(drain_in_flight(Instant::now() + Duration::from_secs(60)));
}

/// Round 31: the closed check and the push are one step under the queue
/// lock, so a hook offered after the close is refused, never queued.  The
/// test drives the locked queue directly; no interleaving is needed.
#[test]
fn a_closed_hook_queue_refuses_pushes_and_flushes_nothing() {
    let mut queue = HookQueue::default();
    assert!(queue.push(Box::new(|_| {})));
    assert_eq!(queue.take_open().len(), 1);

    assert!(queue.push(Box::new(|_| {})));
    queue.close();
    assert!(
        !queue.push(Box::new(|_| {})),
        "a closed queue refuses hooks"
    );
    assert!(queue.take_open().is_empty(), "nothing flushes once closed");
    assert_eq!(queue.pending.len(), 1, "queued hooks wait to be dropped");
}

#[test]
fn deadline_saturates_instead_of_overflowing() {
    let now = Instant::now();
    let one = Duration::from_secs(1);
    assert_eq!(deadline_after(now, one), now + one);
    assert!(deadline_after(now, Duration::MAX) > now + Duration::from_secs(3600));
}

#[test]
fn worker_thread_env_parsing() {
    assert_eq!(parse_worker_threads(None), None);
    assert_eq!(parse_worker_threads(Some("nope")), None);
    assert_eq!(parse_worker_threads(Some(" 0 ")), Some(1));
    assert_eq!(parse_worker_threads(Some("4")), Some(4));
    assert_eq!(parse_worker_threads(Some("99999")), Some(1024));
}

/// The gate and the hook list are process-global and shutdown is
/// irreversible, so the check runs in a child process.
#[test]
#[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
fn hooks_are_refused_once_the_runtime_is_shut_down() {
    static RAN: AtomicBool = AtomicBool::new(false);
    const CHILD_ENV: &str = "VESPERA_RUNTIME_HOOK_REFUSED_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        crate::test_child::run_isolated(
            "runtime::tests::hooks_are_refused_once_the_runtime_is_shut_down",
            CHILD_ENV,
            &[],
            &[],
        );
        return;
    }
    // Accepted while the runtime is open (it is never built here).
    assert!(try_on_shared_runtime(Box::new(
        |_| RAN.store(true, Ordering::SeqCst)
    )));
    assert!(shutdown_runtime(Duration::from_millis(10)));
    // Refused after shutdown: reported as such, dropped, never run.
    assert!(!try_on_shared_runtime(Box::new(
        |_| RAN.store(true, Ordering::SeqCst)
    )));
    on_shared_runtime(Box::new(|_| RAN.store(true, Ordering::SeqCst)));
    assert!(!start_runtime_for_hooks());
    assert!(!RAN.load(Ordering::SeqCst), "a refused hook never runs");
}

/// R41-IP1-L1.  A runtime build that failed (`RUNTIME` settled as `None`
/// while the gate stays open) refuses a hook: nothing would ever flush it,
/// so the caller (cron) must take its error path, not report it accepted.
/// Child process: it settles the process-global runtime slot.
#[test]
#[cfg_attr(miri, ignore = "re-executes the test binary as a child process")]
fn hooks_are_refused_after_a_failed_build() {
    static RAN: AtomicBool = AtomicBool::new(false);
    const CHILD_ENV: &str = "VESPERA_RUNTIME_BUILD_FAILED_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        crate::test_child::run_isolated(
            "runtime::tests::hooks_are_refused_after_a_failed_build",
            CHILD_ENV,
            &[],
            &[],
        );
        return;
    }
    // The build failed: the slot is settled as unbuilt, the gate is open.
    assert!(
        RUNTIME.set(None).is_ok(),
        "fresh process: nothing was built"
    );
    assert!(
        !try_on_shared_runtime(Box::new(|_| RAN.store(true, Ordering::SeqCst))),
        "a failed build refuses the hook"
    );
    assert!(
        lock_hooks().pending.is_empty(),
        "no hook is queued that no flush would take"
    );
    assert!(!start_runtime_for_hooks());
    assert!(runtime().is_none());
    assert!(!RAN.load(Ordering::SeqCst), "a refused hook never runs");
}

/// The discarded Tokio build error is reported with its cause, so a
/// refused host runtime is not mistaken for a shut-down one.
#[test]
fn a_build_failure_is_reported_with_its_cause() {
    let err = std::io::Error::other("no threads left");
    assert_eq!(
        build_failure_message(&err),
        "vespera: the shared runtime could not be built: no threads left"
    );
    report_build_failure(&err);
}

/// Shuts the runtime down from a thread-local destructor that runs after
/// Tokio's own: the state a main thread that used the library is in when the
/// destructor of a C++ host's static object (or its `atexit` handler) runs.
struct ShutdownAtExit;

impl Drop for ShutdownAtExit {
    fn drop(&mut self) {
        // A failed assertion aborts the process here.
        assert!(tokio_state_is_gone(), "registered first, destroyed last");
        assert!(shutdown_runtime(Duration::from_secs(60)));
    }
}

/// Runs `use_runtime` (which builds the runtime) on a host thread and lets
/// that thread exit through [`ShutdownAtExit`] while a dispatch of another
/// thread is in flight: the shutdown waits for it and stops the runtime.
/// In a child process, or under Miri in the process nextest gives each test.
fn shut_down_from_an_exiting_thread(test: &str, use_runtime: fn()) {
    static FINISHED: AtomicBool = AtomicBool::new(false);
    const CHILD_ENV: &str = "VESPERA_RUNTIME_EXITING_THREAD_CHILD";
    thread_local! {
        static AT_EXIT: std::cell::Cell<Option<ShutdownAtExit>> =
            const { std::cell::Cell::new(None) };
    }
    if !cfg!(miri) && std::env::var_os(CHILD_ENV).is_none() {
        return crate::test_child::run_isolated(test, CHILD_ENV, &[], &[]);
    }
    let host = std::thread::spawn(move || {
        AT_EXIT.set(Some(ShutdownAtExit));
        use_runtime();
        let (started, in_flight) = std::sync::mpsc::channel();
        let dispatch = std::thread::spawn(move || {
            block_on_shared_runtime(async move {
                started.send(()).unwrap();
                tokio::time::sleep(Duration::from_millis(200)).await;
                FINISHED.store(true, Ordering::SeqCst);
            })
        });
        in_flight.recv().unwrap();
        dispatch
    });
    // The join returns once the destructors have run.
    let dispatch = host.join().unwrap();
    // Windows runs them under the loader lock, where nothing can be waited
    // for: the shutdown goes on without the exiting thread.
    while cfg!(windows) && runtime_built() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(FINISHED.load(Ordering::SeqCst), "the dispatch was awaited");
    assert!(!runtime_built(), "the runtime was stopped");
    assert!(runtime_shut_down());
    dispatch.join().unwrap();
}

#[test]
fn an_exiting_thread_that_built_the_runtime_shuts_it_down() {
    shut_down_from_an_exiting_thread(
        "runtime::tests::an_exiting_thread_that_built_the_runtime_shuts_it_down",
        || drop(runtime().expect("the shared runtime")),
    );
}

#[test]
fn an_exiting_thread_that_dispatched_shuts_the_runtime_down() {
    shut_down_from_an_exiting_thread(
        "runtime::tests::an_exiting_thread_that_dispatched_shuts_the_runtime_down",
        || assert_eq!(block_on_shared_runtime(async { 1 }), Some(1)),
    );
}

/// A dispatch made on a thread of the shared runtime itself (a handler's
/// `spawn_blocking`) takes Tokio's own `block_on`, and that thread never
/// becomes a host thread.
#[test]
fn a_dispatch_from_the_blocking_pool_nests() {
    let nested = block_on_shared_runtime(async {
        tokio::task::spawn_blocking(|| {
            assert!(HOST_THREAD.get() == HostThread::Driving);
            assert!(must_not_block_here());
            let value = block_on_shared_runtime(async {
                tokio::task::yield_now().await;
                7
            });
            assert!(HOST_THREAD.get() == HostThread::Driving);
            value
        })
        .await
        .unwrap()
    });
    assert_eq!(nested, Some(Some(7)));
    #[cfg(miri)]
    assert!(shutdown_runtime(Duration::from_secs(60)));
}

/// A hook that panics with a payload whose own `Drop` panics too is reported,
/// and the dispatch that ran it goes on (as does the next hook).
#[test]
fn a_hook_panic_with_a_panicking_payload_is_contained() {
    static NEXT_RAN: AtomicBool = AtomicBool::new(false);
    struct Bomb;
    impl Drop for Bomb {
        fn drop(&mut self) {
            // Leaked where it is caught: without a size Miri has no complaint.
            std::panic::panic_any(());
        }
    }
    let lease = lease_for_test();
    assert!(try_on_shared_runtime(Box::new(|_| {
        std::panic::panic_any(Bomb)
    })));
    assert!(try_on_shared_runtime(Box::new(
        |_| NEXT_RAN.store(true, Ordering::SeqCst)
    )));
    // A dispatch of another test may be the one that runs them.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !NEXT_RAN.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the next hook never ran");
        std::thread::yield_now();
    }
    drop(lease);
    #[cfg(miri)]
    assert!(shutdown_runtime(Duration::from_secs(60)));
}
