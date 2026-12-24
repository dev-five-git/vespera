use std::collections::BTreeSet;
use std::sync::Mutex;
use std::thread::ThreadId;

use super::*;
use crate::env_access::test_env;

/// `count` jobs: their own numbers.
fn numbers(count: usize) -> Vec<usize> {
    (0..count).collect()
}

fn failure(message: impl std::fmt::Display) -> syn::Error {
    syn::Error::new(proc_macro2::Span::call_site(), message)
}

/// Runs on threads of its own only, however many there are and whichever takes
/// which job: the results are those of the calling thread, in job order.
#[rstest::rstest]
#[case::two(2)]
#[case::three(3)]
#[case::more_than_there_is_work_for(64)]
fn what_the_workers_build_is_in_job_order(#[case] cores: usize) {
    let jobs = numbers(PARALLEL_THRESHOLD * 5 + 3);
    let threads: Mutex<Vec<ThreadId>> = Mutex::default();
    let build = |job: &usize| {
        threads.lock().unwrap().push(std::thread::current().id());
        // Every seventh costs a hundred times the others.
        if job.is_multiple_of(7) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(job.is_multiple_of(2).then_some(*job))
    };

    let built = parallel_filter_map_on(&jobs, &build, cores).expect("values");

    assert_eq!(built, jobs.iter().copied().step_by(2).collect::<Vec<_>>());
    let threads = threads.into_inner().unwrap();
    assert_eq!(threads.len(), jobs.len(), "each job runs once");
    assert!(!threads.contains(&std::thread::current().id()));
}

/// The public entry agrees, whatever the machine has.
#[test]
fn any_number_of_cores_builds_the_same() {
    let jobs = numbers(PARALLEL_THRESHOLD * 2);
    let odd = |job: &usize| Ok((job % 2 == 1).then_some(*job));
    let built = parallel_filter_map_on(&jobs, &odd, cores()).expect("values");
    assert_eq!(
        built,
        jobs.iter().copied().skip(1).step_by(2).collect::<Vec<_>>()
    );
}

/// What stands beside the jobs runs once and on the calling thread: while the
/// workers run (here each waits for it), or before the jobs without a worker.
#[rstest::rstest]
#[case::workers(3)]
#[case::no_worker(1)]
fn the_calling_thread_works_beside_the_workers(#[case] cores: usize) {
    let caller = std::thread::current().id();
    let ran = AtomicUsize::new(0);
    let build = |_: &usize| {
        let start = std::time::Instant::now();
        while ran.load(Ordering::Acquire) == 0 && start.elapsed().as_secs() < 30 {
            std::thread::yield_now();
        }
        Ok(Some(ran.load(Ordering::Acquire)))
    };
    let jobs = numbers(PARALLEL_THRESHOLD * 3);
    let built = parallel_filter_map(&jobs, &build, cores, || {
        assert_eq!(std::thread::current().id(), caller);
        ran.fetch_add(1, Ordering::Release);
    });
    assert_eq!(built.expect("values"), vec![1; jobs.len()]);
}

/// Few jobs run where they are asked for.
#[rstest::rstest]
#[case::at_the_threshold(PARALLEL_THRESHOLD, 8)]
#[case::one_core(PARALLEL_THRESHOLD * 4, 1)]
fn no_thread_is_started_for_these(#[case] count: usize, #[case] cores: usize) {
    let here = |_: &usize| Ok(Some(std::thread::current().id()));
    let threads = parallel_filter_map_on(&numbers(count), &here, cores).expect("threads");
    assert_eq!(threads, vec![std::thread::current().id(); count]);
}

/// Of several failures the first in job order is reported, an error or a panic,
/// also when a later one is known long before it.
#[rstest::rstest]
#[case::error(40, usize::MAX, "job 40 is wrong")]
#[case::panic(
    usize::MAX,
    40,
    "vespera: parallel OpenAPI worker failed: job 40 is broken"
)]
#[case::error_first(40, 41, "job 40 is wrong")]
#[case::panic_first(41, 40, "vespera: parallel OpenAPI worker failed: job 40 is broken")]
fn the_first_failure_is_reported(
    #[case] wrong_from: usize,
    #[case] broken_from: usize,
    #[case] expected: &str,
) {
    let jobs = numbers(PARALLEL_THRESHOLD * 8);
    let build = |job: &usize| {
        if *job == 40 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if *job >= wrong_from && *job < broken_from.max(wrong_from.saturating_add(1)) {
            return Err(failure(format!("job {job} is wrong")));
        }
        assert!(*job < broken_from, "job {job} is broken");
        Ok(Some(*job))
    };
    // (`worker_error` asserts that the fallback is no longer forced.)
    let error = parallel_filter_map_on(&jobs, &build, 4).expect_err("a failure");
    assert_eq!(error.to_string(), expected);
}

/// After a failure nobody takes another batch.
#[test]
fn a_failure_ends_the_work() {
    let jobs = numbers(10_000);
    let ran = AtomicUsize::new(0);
    let build = |_: &usize| -> syn::Result<Option<()>> {
        ran.fetch_add(1, Ordering::Relaxed);
        Err(failure("no"))
    };
    parallel_filter_map_on(&jobs, &build, 2).expect_err("a failure");
    // The first job of a batch ends it, and each worker ends at its first.
    assert!(ran.into_inner() <= 2);
}

/// What a conversion leaves on its thread, the generic instances and the types
/// it stopped at, reaches the caller; the first instance of a name in job order
/// stays.
#[test]
fn what_conversions_leave_on_a_worker_reaches_the_caller() {
    generic_instances::take_materialized();
    take_stopped();
    let jobs = numbers(PARALLEL_THRESHOLD * 4);
    let build = |job: &usize| -> syn::Result<Option<()>> {
        let schema = Schema {
            title: Some(job.to_string()),
            ..Schema::default()
        };
        let name = format!("Page_{}", job % 10);
        generic_instances::merge_materialized(BTreeMap::from([(name, schema)]));
        merge_stopped(BTreeSet::from([format!("Deep{:02}", job % 10)]));
        Ok(None)
    };

    parallel_filter_map_on(&jobs, &build, 3).expect("no values");

    let instances = generic_instances::take_materialized();
    let titles: Vec<String> = instances.into_values().filter_map(|it| it.title).collect();
    assert_eq!(
        titles,
        numbers(10)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    let stopped: Vec<String> = numbers(10)
        .iter()
        .map(|job| format!("Deep{job:02}"))
        .collect();
    assert_eq!(take_stopped().into_iter().collect::<Vec<_>>(), stopped);
}

/// A machine that has no thread left (a limit of its user, of its container)
/// builds the document on the thread it has.
#[test]
fn without_a_thread_the_jobs_run_here() {
    // More address space than there is: no thread can have it as its stack.
    let _stack = test_env::set_var("RUST_MIN_STACK", (usize::MAX / 4 + 1).to_string());
    let here = |_: &usize| Ok(Some(std::thread::current().id()));
    let jobs = numbers(PARALLEL_THRESHOLD * 4);
    let threads = parallel_filter_map_on(&jobs, &here, 4).expect("threads");
    assert_eq!(threads, vec![std::thread::current().id(); jobs.len()]);
}

/// A worker has the stack of a thread of rustc, or the larger one it is told to
/// give its own.
#[rstest::rstest]
#[case::unset(None, STACK)]
#[case::larger(Some("16777216"), 16 << 20)]
#[case::smaller(Some("65536"), STACK)]
#[case::no_number(Some("large"), STACK)]
fn a_worker_nests_as_deep_as_the_thread_of_a_macro(
    #[case] asked: Option<&str>,
    #[case] expected: usize,
) {
    /// Uses 4 KB of stack for each level.
    fn nest(level: usize) -> usize {
        let used = [level; 512];
        let used = std::hint::black_box(&used);
        if level == 0 {
            used[0]
        } else {
            nest(level - 1) + used[1] / level
        }
    }
    let _stack = asked.map_or_else(
        || test_env::remove_var("RUST_MIN_STACK"),
        |bytes| test_env::set_var("RUST_MIN_STACK", bytes),
    );
    assert_eq!(stack_size(), expected);
    // Five of the eight megabytes, where a thread of `std` has two.
    let deep = |_: &usize| Ok(Some(nest(1_280)));
    let jobs = numbers(PARALLEL_THRESHOLD * 2);
    let built = parallel_filter_map_on(&jobs, &deep, 2).expect("no overflow");
    assert_eq!(built, vec![1_280; jobs.len()]);
}

/// R32-MR3-01: a parallel worker reads the call-site module its caller read
/// (a worker's own span has no file), so the parallel and the sequential path
/// resolve an ecosystem-named type at the same module.
#[test]
fn parallel_workers_see_the_callers_call_site_module() {
    let _call_site = crate::schema_macro::set_test_call_site_module("crate::routes::money");
    let jobs = numbers(PARALLEL_THRESHOLD * 2);
    let probe = |_: &usize| -> syn::Result<Option<Option<Vec<String>>>> {
        Ok(Some(crate::schema_macro::call_site_module()))
    };
    let module = ["crate", "routes", "money"].map(str::to_string).to_vec();
    let expected = vec![Some(module); jobs.len()];
    let sequential = parallel_filter_map_on(&jobs, &probe, 1).expect("sequential");
    let parallel = parallel_filter_map_on(&jobs, &probe, 2).expect("parallel");
    assert_eq!(sequential, expected);
    assert_eq!(parallel, expected);
}

#[rstest::rstest]
#[case::borrowed(&"borrowed panic", "borrowed panic")]
#[case::owned(&String::from("owned panic"), "owned panic")]
#[case::opaque(&17usize, "parallel macro worker panicked")]
fn panic_message_extracts_supported_payloads(
    #[case] panic: &(dyn Any + Send),
    #[case] expected: &str,
) {
    assert_eq!(panic_message(panic), expected);
}
