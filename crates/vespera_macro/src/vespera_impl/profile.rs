//! Work counters for `VESPERA_PROFILE=1`.
//!
//! The stage timers in `orchestrator` say where an expansion's time goes; these
//! counters say what it did there (files read, specs serialised, child specs
//! parsed, ...), so a cache hit can be checked to read nothing it need not.
//! Counting is one thread-local increment, cheap enough to stay unconditional:
//! only the report is gated on the profile switch.

use crate::gather::Gather as _;
use std::cell::Cell;

/// One kind of work an expansion counts.
#[derive(Clone, Copy)]
pub(super) enum Counter {
    /// A merged child resolved to its export sidecar.
    MergeResolve,
    /// A merged child's sidecar parsed (typed or as markers).
    MergeParse,
    /// An OpenAPI document (or cache) serialised to text.
    SpecSerialize,
    /// A full content-hash pass over a spec text.
    SpecHash,
    /// A whole file read into memory.
    FileRead,
    /// A file compared with content about to be written.
    FileCompare,
    /// A file (re)written.
    FileWrite,
    /// A `read_dir` scan of the build directory.
    ReadDir,
    /// A per-entry `metadata()` call during such a scan.
    EntryStat,
    /// A file the cron module-tree walk parsed.
    CronParse,
    /// An `is_file` probe of the cron module-tree walk.
    CronProbe,
    /// A recorded file verified by its content hash (its metadata was not
    /// trusted or no longer matched).
    ContentVerify,
}

const NAMES: [&str; 12] = [
    "merge_resolve",
    "merge_parse",
    "spec_serialize",
    "spec_hash",
    "file_read",
    "file_compare",
    "file_write",
    "read_dir",
    "entry_stat",
    "cron_parse",
    "cron_probe",
    "content_verify",
];

thread_local! {
    static COUNTS: [Cell<u64>; NAMES.len()] = const { [const { Cell::new(0) }; NAMES.len()] };
}

/// Count one unit of `counter`.
pub(super) fn bump(counter: Counter) {
    COUNTS.with(|counts| {
        let cell = &counts[counter as usize];
        cell.set(cell.get() + 1);
    });
}

/// `name=count` of every counter, in declaration order, and reset them all.
pub(super) fn take_summary() -> String {
    COUNTS.with(|counts| {
        NAMES
            .iter()
            .zip(counts)
            .map(|(name, count)| format!("{name}={}", count.replace(0)))
            .into_list()
            .join(" ")
    })
}

/// Print the counters (and reset them) when profiling is on. Otherwise they
/// are kept until the next expansion starts ([`start`]), so a test can read
/// what one expansion did.
pub(super) fn report(enabled: bool, macro_label: &str) {
    if enabled {
        eprintln!(
            "[vespera-profile] {macro_label} counters: {}",
            take_summary()
        );
    }
}

/// Reset the counters at the start of an expansion.
pub(super) fn start() {
    let _ = take_summary();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_resets() {
        let _ = take_summary();
        bump(Counter::FileRead);
        bump(Counter::FileRead);
        bump(Counter::CronProbe);
        let summary = take_summary();
        assert!(summary.contains("file_read=2"), "{summary}");
        assert!(summary.contains("cron_probe=1"), "{summary}");
        assert!(summary.starts_with("merge_resolve=0 "), "{summary}");
        assert!(take_summary().contains("file_read=0"));
        bump(Counter::FileRead);
        report(false, "test");
        assert!(take_summary().contains("file_read=1"), "kept while off");
        bump(Counter::FileRead);
        report(true, "test");
        assert!(
            take_summary().contains("file_read=0"),
            "reset once reported"
        );
        bump(Counter::FileRead);
        start();
        assert!(take_summary().contains("file_read=0"));
    }
}
