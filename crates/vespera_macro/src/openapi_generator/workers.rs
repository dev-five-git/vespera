//! `filter_map` over the jobs of a document on worker threads
//! ([`parallel_filter_map`]): its component schemas and its operations.
//!
//! A worker takes a few jobs at a time and comes back for more. What the types
//! of a crate cost differs by orders of magnitude, and neighbours cost alike:
//! of the 24 blocks a 500-route crate was cut into for 24 workers, three took
//! three times the average, and everybody waited for them. In small batches its
//! document takes a tenth (24 workers) to a quarter (4 workers) less time.
//!
//! What a worker built goes back in job order, whichever thread built it and
//! whatever else that thread built: the document does not depend on the number
//! of cores.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::ScopedJoinHandle;

use vespera_core::schema::Schema;

use crate::parser::schema::{generic_instances, merge_stopped, request_view, take_stopped};

/// Up to this many jobs run on the calling thread: starting threads costs more
/// than that many jobs do.
pub(super) const PARALLEL_THRESHOLD: usize = 16;

/// How many batches of jobs a worker takes when all of them cost the same.
const BATCHES_PER_WORKER: usize = 8;

/// The stack of a worker, as large as the one rustc gives the thread a macro
/// runs on (`std` gives a thread 2 MB): a type nests as deep in a document of
/// twenty routes as in one of two. It is reserved, not used.
const STACK: usize = 8 << 20;

/// One job: what it builds, `None` for nothing.
type Job<'a, T, R> = dyn Fn(&T) -> syn::Result<Option<R>> + Sync + 'a;

/// RAII hold on proc-macro2's fallback mode for a parallel section. The hold
/// is counted process-wide (`file_cache::force_fallback`), so a worker's own
/// nested hold never releases the force this section still needs; the force
/// is released even when a worker panics.
struct FallbackGuard {
    _hold: crate::schema_macro::file_cache::Forced,
}

#[cfg(test)]
thread_local! {
    static FALLBACK_FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl FallbackGuard {
    fn force() -> Self {
        let hold = crate::schema_macro::file_cache::force_fallback();
        #[cfg(test)]
        FALLBACK_FORCED.with(|forced| forced.set(true));
        Self { _hold: hold }
    }

    #[cfg(test)]
    fn is_forced() -> bool {
        FALLBACK_FORCED.with(std::cell::Cell::get)
    }
}

#[cfg(test)]
impl Drop for FallbackGuard {
    fn drop(&mut self) {
        FALLBACK_FORCED.with(|forced| forced.set(false));
    }
}

/// The threads the jobs of a document may run on.
pub(super) fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

/// How many of `cores` threads `jobs` jobs are worth; the calling thread runs
/// them itself when it is one.
pub(super) fn workers_for(jobs: usize, cores: usize) -> usize {
    cores.min(jobs.div_ceil(PARALLEL_THRESHOLD))
}

/// [`parallel_filter_map`] with nothing beside the jobs.
pub(super) fn parallel_filter_map_on<T: Sync, R: Send>(
    jobs: &[T],
    f: &Job<'_, T, R>,
    cores: usize,
) -> syn::Result<Vec<R>> {
    parallel_filter_map(jobs, f, cores, || ())
}

/// `filter_map` across worker threads for compile-time job fan-out, on `cores`
/// available threads (tests pass a fixed count, so a 1-vCPU runner still covers
/// the parallel path).
///
/// Sequential up to [`PARALLEL_THRESHOLD`] jobs, scoped `std` threads
/// otherwise — zero new dependencies.  `f` typically parses source *strings*
/// with `syn` and must return only plain `Send` data: proc-macro2 caches
/// "the compiler bridge works" in a global once it has been used on
/// the macro thread, and worker threads would then take the
/// real-bridge path and panic ("procedural macro API is used outside
/// of a procedural macro") — so the thread-safe fallback
/// implementation is forced for the duration of the parallel section.
/// Workers only ever create fallback tokens, so no compiler/fallback
/// token mixing can occur; the guard restores normal mode even if a
/// worker panics.
///
/// `beside` runs on the calling thread, which has nothing to do while the
/// workers run (without workers: before the jobs). The fallback is forced
/// around it too, so it may hand on no token and no span it makes.
pub(super) fn parallel_filter_map<T: Sync, R: Send>(
    jobs: &[T],
    f: &Job<'_, T, R>,
    cores: usize,
    beside: impl FnOnce(),
) -> syn::Result<Vec<R>> {
    let workers = workers_for(jobs.len(), cores);
    let ran = if workers > 1 {
        run(jobs, f, workers, beside)
    } else {
        beside();
        Ran::NotAll
    };
    // An error is built only here, once `run` has restored normal mode: a
    // `syn::Error` created on this thread keeps its span, and a fallback span
    // would make `to_compile_error()` (run in compiler mode) panic with
    // "compiler/fallback mismatch", hiding the worker's message.
    match ran {
        Ran::All(results) => Ok(results),
        Ran::Failed(message) => Err(worker_error(&message)),
        Ran::NotAll => jobs.iter().filter_map(|job| f(job).transpose()).collect(),
    }
}

/// How [`run`] ended.
enum Ran<R> {
    /// What the jobs built, in their order.
    All(Vec<R>),
    /// The message of the first job that failed.
    Failed(String),
    /// Some jobs were not run: no thread could be started.
    NotAll,
}

/// What one batch of jobs built, and what its conversions left on the worker:
/// the recursive generic components they materialised and the types they
/// stopped at.
struct Outcome<R> {
    index: usize,
    built: Result<Vec<R>, String>,
    materialized: BTreeMap<String, Schema>,
    stopped: BTreeSet<String>,
}

/// The parallel section of [`parallel_filter_map`]; runs with the fallback
/// forced until it returns, so it makes no span: a job's own error carries a
/// fallback span its worker created, and is handed back as its message.
fn run<T: Sync, R: Send>(
    jobs: &[T],
    f: &Job<'_, T, R>,
    workers: usize,
    beside: impl FnOnce(),
) -> Ran<R> {
    // The call-site module is read on the caller's thread BEFORE the fallback
    // is forced: once forced, `Span::call_site()` is a fallback span with no
    // file, so a snapshot taken afterwards is always `None` and every worker
    // would resolve types at the crate root.
    let call_site = crate::schema_macro::call_site_module_snapshot();
    // So is the call-site FILE the crate layout is derived from: without it a
    // worker resolved every `crate::` path in the `src/lib.rs` layout, whatever
    // target the macro was invoked from.
    let call_site_file = crate::schema_macro::crate_layout::call_site_file();
    let _guard = FallbackGuard::force();
    // Workers do not inherit the caller's thread-locals.
    let input_names = request_view::snapshot();
    let test_env = crate::env_access::test_env::snapshot();
    let stored_defaults = super::snapshot_stored_defaults();
    // The caller's current-epoch file reads (contents, fingerprints, listings).
    let files = crate::schema_macro::file_cache::share::snapshot();

    let batches: Vec<&[T]> = jobs
        .chunks(jobs.len().div_ceil(workers * BATCHES_PER_WORKER))
        .collect();
    let next = AtomicUsize::new(0);
    let work = || {
        request_view::install(Arc::clone(&input_names));
        crate::env_access::test_env::install(Arc::clone(&test_env));
        super::install_stored_defaults(Arc::clone(&stored_defaults));
        crate::schema_macro::install_call_site_module(call_site.clone());
        crate::schema_macro::crate_layout::install_call_site(call_site_file.clone());
        crate::schema_macro::file_cache::share::install(&files);
        let mut outcomes: Vec<Outcome<R>> = Vec::with_capacity(BATCHES_PER_WORKER);
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(batch) = batches.get(index) else {
                return outcomes;
            };
            let run_batch = || batch.iter().filter_map(|job| f(job).transpose()).collect();
            let built = catch_unwind(AssertUnwindSafe(run_batch)).map_or_else(
                |panic| Err(worker_panic(panic.as_ref())),
                |built: syn::Result<Vec<R>>| built.map_err(|error| error.to_string()),
            );
            // Nobody takes a batch any more. Those before this one are all
            // taken and will be finished: the first failure in job order is
            // among the outcomes, however the threads ran.
            if built.is_err() {
                next.store(batches.len(), Ordering::Relaxed);
            }
            outcomes.push(Outcome {
                index,
                built,
                materialized: generic_instances::take_materialized(),
                stopped: take_stopped(),
            });
        }
    };
    let mut outcomes: Vec<Outcome<R>> = std::thread::scope(|scope| {
        // Fewer threads than asked for run the same jobs.
        let threads: Vec<_> = (0..workers)
            .map_while(|_| {
                let thread = std::thread::Builder::new().stack_size(stack_size());
                thread.spawn_scoped(scope, work).ok()
            })
            .collect();
        beside();
        let outcomes = threads.into_iter().map(ScopedJoinHandle::join);
        outcomes.flat_map(Result::unwrap_or_default).collect()
    });

    outcomes.sort_unstable_by_key(|outcome| outcome.index);
    let failure = outcomes.iter_mut().find_map(|outcome| {
        let message = outcome.built.as_mut().err()?;
        Some(std::mem::take(message))
    });
    if let Some(message) = failure {
        return Ran::Failed(message);
    }
    if outcomes.len() < batches.len() {
        return Ran::NotAll;
    }
    let mut results = Vec::with_capacity(jobs.len());
    for outcome in outcomes {
        generic_instances::merge_materialized(outcome.materialized);
        merge_stopped(outcome.stopped);
        results.extend(outcome.built.into_iter().flatten());
    }
    Ran::All(results)
}

/// [`STACK`], or what `RUST_MIN_STACK` asks for: rustc raises its own threads'
/// stack to it, and says so when one overflows.
fn stack_size() -> usize {
    let asked = crate::env_access::var("RUST_MIN_STACK").ok();
    let bytes: Option<usize> = asked.and_then(|bytes| bytes.parse().ok());
    bytes.unwrap_or_default().max(STACK)
}

/// What a worker says of the job that panicked.
fn worker_panic(panic: &(dyn Any + Send)) -> String {
    format!(
        "vespera: parallel OpenAPI worker failed: {}",
        panic_message(panic)
    )
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic.downcast_ref::<&str>().map_or_else(
        || {
            panic.downcast_ref::<String>().map_or_else(
                || "parallel macro worker panicked".to_string(),
                std::clone::Clone::clone,
            )
        },
        |message| (*message).to_string(),
    )
}

/// A worker's `message` as an error at the call site. Must run with the
/// fallback no longer forced (see [`parallel_filter_map`]).
fn worker_error(message: &str) -> syn::Error {
    #[cfg(test)]
    assert!(
        !FallbackGuard::is_forced(),
        "worker error built while the fallback is forced"
    );
    syn::Error::new(proc_macro2::Span::call_site(), message)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_call_site;
