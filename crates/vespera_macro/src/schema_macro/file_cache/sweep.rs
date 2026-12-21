//! Bounded memory for a long-lived proc-macro server.
//!
//! Every path-keyed cache of this module grew forever under rust-analyzer:
//! each partial path typed in the IDE left a struct-lookup entry, and deleted
//! or renamed files kept their fingerprints, contents, definitions and derived
//! values. Every [`SWEEP_EVERY`] epochs, [`sweep`] drops what no lookup has
//! confirmed for [`STALE_AFTER`] epochs. Dropping is always safe: a dropped
//! entry is recomputed (and revalidated) on its next use, exactly like a cold
//! cache. Under rustc ([`super::sources_stable`]) nothing is swept: one
//! compilation is bounded, and its stamps are not refreshed once trusted.

use super::{FILE_CACHE, derived};

/// How often (in epochs) [`sweep`] runs.
pub const SWEEP_EVERY: u64 = 256;
/// How many epochs an entry may go unconfirmed before it is dropped.
pub const STALE_AFTER: u64 = 256;

/// The oldest epoch an entry must have been confirmed in to survive, when
/// the current epoch is a sweep epoch not yet swept by the caller (`swept`:
/// the caller's last sweep epoch, updated); `None` otherwise and under rustc.
pub fn due(swept: &mut u64) -> Option<u64> {
    let (epoch, stable) = super::epoch_and_stability();
    if stable || *swept == epoch || !epoch.is_multiple_of(SWEEP_EVERY) {
        return None;
    }
    *swept = epoch;
    Some(epoch.saturating_sub(STALE_AFTER))
}

/// Drop the entries of every path-keyed cache not confirmed since
/// `epoch - STALE_AFTER`, when `epoch` is a sweep epoch.
pub fn sweep_if_due(epoch: u64, stable: bool) {
    if stable || !epoch.is_multiple_of(SWEEP_EVERY) {
        return;
    }
    let oldest = epoch.saturating_sub(STALE_AFTER);
    let kept = |at: u64| at >= oldest;
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let cache = &mut *cache;
        cache.mtime_epoch_cache.retain(|_, (at, _)| kept(*at));
        cache
            .missing_file_content_epoch
            .retain(|_, (at, _)| kept(*at));
        cache
            .file_lists
            .retain(|_, entry| kept(entry.last_epoch_validated));
        cache
            .struct_lookup
            .retain(|_, entry| kept(entry.last_epoch_validated));
        for by_rel in cache.fk_column_lookup.values_mut() {
            by_rel.retain(|_, entry| kept(entry.last_epoch_validated));
        }
        cache
            .fk_column_lookup
            .retain(|_, by_rel| !by_rel.is_empty());
        // A content / definition set is kept while its file's fingerprint is.
        let fingerprints = &cache.mtime_epoch_cache;
        cache
            .file_contents
            .retain(|path, _| fingerprints.contains_key(path));
        cache
            .struct_definitions
            .retain(|path, _| fingerprints.contains_key(path));
    });
    derived::sweep(oldest);
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::super::{FILE_CACHE, bump_epoch, get_fk_column, get_struct_from_schema_path};
    use super::*;

    /// 10,000 distinct bogus lookups (one per epoch, as an IDE typing paths
    /// would make) leave a bounded number of entries in every path-keyed
    /// cache, while a lookup still in use survives every sweep.
    #[test]
    fn distinct_bogus_lookups_leave_bounded_memory() {
        let temp = TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("src")).unwrap();
        std::fs::write(
            temp.path().join("src/lib.rs"),
            "pub struct Model { pub id: i32 }",
        )
        .unwrap();
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        let bound = usize::try_from(STALE_AFTER + SWEEP_EVERY).unwrap() + 8;
        for n in 0..10_000 {
            bump_epoch();
            assert!(get_struct_from_schema_path("crate::Model").is_some());
            assert!(get_struct_from_schema_path(&format!("crate::bogus{n}::Model")).is_none());
            assert!(get_fk_column(&format!("crate::bogus{n}::Schema"), "Rel").is_none());
            FILE_CACHE.with(|cache| {
                let cache = cache.borrow();
                assert!(
                    cache.struct_lookup.len() <= bound,
                    "{}",
                    cache.struct_lookup.len()
                );
                assert!(cache.mtime_epoch_cache.len() <= 4 * bound);
                assert!(cache.fk_column_lookup.len() <= bound);
                assert!(cache.missing_file_content_epoch.len() <= 4 * bound);
            });
        }
        let (entries, _) = derived::retained();
        assert!(entries <= 4 * bound, "{entries}");
        FILE_CACHE.with(|cache| assert!(cache.borrow().struct_lookup.contains_key("crate::Model")));
    }

    /// A [`TrackedMemo`](super::super::TrackedMemo) insert in a sweep epoch drops
    /// the entries not confirmed for `STALE_AFTER` epochs, once per epoch.
    #[test]
    fn tracked_memo_insert_sweeps_stale_entries_once_per_due_epoch() {
        use super::super::{Tracked, TrackedMemo};
        let set_epoch = |epoch: u64| FILE_CACHE.with(|cache| cache.borrow_mut().epoch = epoch);
        let base = (super::super::current_epoch() / SWEEP_EVERY + 1) * SWEEP_EVERY * 4;
        let mut memo = TrackedMemo::new();
        set_epoch(base + 1);
        memo.insert(1, Tracked::compute(|| 1));
        set_epoch(base + 3 * SWEEP_EVERY);
        memo.insert(2, Tracked::compute(|| 2));
        assert_eq!((memo.get(&1), memo.get(&2)), (None, Some(2)));
        memo.insert(3, Tracked::compute(|| 3));
        assert_eq!((memo.get(&2), memo.get(&3)), (Some(2), Some(3)));
    }

    /// Off-schedule epochs and stable sources sweep nothing.
    #[test]
    fn sweeps_only_on_schedule_and_never_under_rustc() {
        bump_epoch();
        FILE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            cache
                .mtime_epoch_cache
                .insert("/kept-off-schedule".into(), (0, None));
        });
        sweep_if_due(SWEEP_EVERY * 3 + 1, false);
        sweep_if_due(SWEEP_EVERY * 3, true);
        FILE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            assert!(
                cache
                    .mtime_epoch_cache
                    .contains_key(std::path::Path::new("/kept-off-schedule"))
            );
            cache
                .mtime_epoch_cache
                .remove(std::path::Path::new("/kept-off-schedule"));
        });
    }
}
