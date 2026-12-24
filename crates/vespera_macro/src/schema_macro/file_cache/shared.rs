//! Tracked results shared by every thread of the process.
//!
//! A [`super::Tracked`] memo is thread-local (its dependency record is
//! `Rc`-based), so each parallel `vespera!` worker recomputed what the main
//! thread had already computed while expanding the derives: module scopes and
//! the module a file is declared as, each a full parse of one or more module
//! files per worker. Such a result is plain data, and so are the inputs it was
//! computed from when they are files and listings ([`PlainDep`]): a [`Shared`]
//! table keeps both, and a thread that misses its own memo takes the shared
//! value once every input still reads the same on that thread (the per-epoch
//! fingerprints a worker inherits from its caller, or a fresh stat). A value
//! whose inputs are not plain (a group, a cut-off, a racy file read) is not
//! shared.
//!
//! Every input that is not a file read must be part of the key (the crate
//! layout, the cfg feature set, ...): two crates or configurations never share
//! a value.
//!
//! **Bounded.** An entry records the epoch it was last used in. A table is
//! swept at a sweep epoch ([`super::sweep::due`], never under rustc): entries
//! no lookup has used for `STALE_AFTER` epochs are dropped, and a table that
//! reaches [`CAP`] entries starts over.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use super::profile::{self, Counter};
use super::sweep;
use super::tracked::{PlainDep, plain_still_valid, tracked};

/// Entries one table keeps before it is cleared (a long-lived server may see
/// many crates and edits; under rustc one crate has far fewer keys).
const CAP: usize = 4096;

/// A shared value, the inputs it was computed from and the epoch it was last
/// used in.
type Entry<V> = (V, Arc<[PlainDep]>, u64);

/// One table's entries and the last sweep epoch it ran at.
struct Table<K, V> {
    entries: HashMap<K, Entry<V>>,
    swept: u64,
}

/// The process an entry belongs to: there is one, whose tables start empty.
/// A unit test that stands for several compiler processes one after the other
/// (`orchestrator::tests_edits`) names each: a source edited between two of them
/// may keep its time and length, which a compiler takes for the same file as
/// long as it runs.
#[cfg(not(test))]
type Process = ();
#[cfg(test)]
type Process = Option<String>;

#[cfg(not(test))]
const fn process() -> Process {}

#[cfg(test)]
fn process() -> Process {
    crate::env_access::var("VESPERA_TEST_PROCESS").ok()
}

/// A process-wide table of tracked values (see the module docs).
pub struct Shared<K, V>(LazyLock<Mutex<Table<(K, Process), V>>>);

impl<K: Hash + Eq, V: Clone> Shared<K, V> {
    /// An empty table.
    pub const fn new() -> Self {
        Self(LazyLock::new(|| {
            Mutex::new(Table {
                entries: HashMap::new(),
                swept: 0,
            })
        }))
    }

    fn table(&self) -> MutexGuard<'_, Table<(K, Process), V>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The value of `key`: the shared one while its inputs still read the
    /// same, else `compute` (run tracked, its inputs then shared with the
    /// result). Every input read here is recorded in the enclosing tracked
    /// computation, exactly as `compute` itself would record them.
    pub fn get_or_compute(&self, key: K, compute: impl FnOnce() -> V) -> V {
        let epoch = super::current_epoch();
        let key = (key, process());
        if let Some((value, deps)) = self.lookup(&key, epoch)
            && plain_still_valid(&deps)
        {
            profile::bump(Counter::SharedHit);
            return value;
        }
        profile::bump(Counter::SharedCompute);
        let (value, deps) = tracked(compute);
        if let Some(deps) = deps.plain_shareable() {
            insert(&mut self.table(), key, (value.clone(), deps.into(), epoch));
        }
        value
    }

    /// The stored value and inputs of `key`, marked as used at `epoch`, after the
    /// table's sweep when one is due (the lock is held only for this lookup).
    fn lookup(&self, key: &(K, Process), epoch: u64) -> Option<(V, Arc<[PlainDep]>)> {
        let mut table = self.table();
        if let Some(oldest) = sweep::due(&mut table.swept) {
            table.entries.retain(|_, (_, _, used)| *used >= oldest);
        }
        table.entries.get_mut(key).map(|entry| {
            entry.2 = epoch;
            (entry.0.clone(), Arc::clone(&entry.1))
        })
    }
}

/// Store `entry`, starting the table over when it is full.
fn insert<K: Hash + Eq, V>(table: &mut Table<K, V>, key: K, entry: Entry<V>) {
    if table.entries.len() >= CAP {
        table.entries.clear();
    }
    table.entries.insert(key, entry);
}

#[cfg(test)]
mod tests {
    use super::super::FILE_CACHE;
    use super::sweep::{STALE_AFTER, SWEEP_EVERY};
    use super::*;

    static TABLE: Shared<String, Option<usize>> = Shared::new();

    /// A value computed on one thread is served on another while its file is
    /// unchanged, recomputed there after an edit; a missing file is shared as
    /// missing.
    #[test]
    fn values_are_shared_across_threads_until_an_input_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("m.rs");
        std::fs::write(&file, "pub struct A;").unwrap();
        // Aged out of the racy window: a file written just now is read by its
        // content and not shared (see `Deps::plain`).
        crate::trust::test_support::backdate(&file);
        let key = temp.path().display().to_string();
        super::super::bump_epoch();
        let read = || super::super::get_file_content(&file).map(|content| content.len());
        assert_eq!(TABLE.get_or_compute(key.clone(), read), Some(13));

        std::thread::scope(|threads| {
            threads
                .spawn(|| {
                    super::super::bump_epoch();
                    let served = TABLE.get_or_compute(key.clone(), || panic!("served"));
                    assert_eq!(served, Some(13));
                    let (again, deps) =
                        tracked(|| TABLE.get_or_compute(key.clone(), || panic!("served")));
                    assert_eq!(again, Some(13));
                    assert_eq!(
                        deps.plain().map(|deps| deps.len()),
                        Some(1),
                        "the file is recorded"
                    );
                })
                .join()
                .unwrap();
        });

        std::fs::write(&file, "pub struct AB;").unwrap();
        super::super::bump_epoch();
        assert_eq!(TABLE.get_or_compute(key.clone(), read), Some(14));

        let gone = temp.path().join("gone.rs");
        let missing = format!("{key}/gone");
        let read_gone = || super::super::get_file_content(&gone).map(|content| content.len());
        assert_eq!(TABLE.get_or_compute(missing.clone(), read_gone), None);
        assert_eq!(
            TABLE.get_or_compute(missing, || panic!("shared as missing")),
            None
        );
    }

    /// A value whose inputs are not plain (a cut-off) is not shared, and a full
    /// table starts over.
    #[test]
    fn unshareable_inputs_and_a_full_table() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("c.rs");
        std::fs::write(&file, "type A = u8;").unwrap();
        let key = file.display().to_string();
        super::super::bump_epoch();
        let names = |content: &str| content.len();
        let cut = || super::super::derived_cutoff(&file, names).map(|len| *len);
        assert_eq!(TABLE.get_or_compute(key.clone(), cut), Some(12));
        assert_eq!(
            TABLE.get_or_compute(key, || Some(7)),
            Some(7),
            "not shared: recomputed"
        );

        // A table built at run time (the statics are built at compile time).
        let runtime: Shared<u8, u8> = Shared::new();
        assert_eq!(runtime.get_or_compute(1, || 2), 2);
        let mut table = Table {
            entries: HashMap::new(),
            swept: 0,
        };
        for index in 0..=CAP {
            insert(&mut table, index, ((), Arc::from([]), 0));
        }
        assert_eq!(table.entries.len(), 1, "cleared when full, then inserted");
    }

    /// An entry no lookup used for `STALE_AFTER` epochs is dropped by the
    /// first lookup of a sweep epoch; one used since survives. Off-schedule
    /// epochs sweep nothing.
    #[test]
    fn unused_entries_are_swept_by_epoch() {
        let set_epoch = |epoch: u64| FILE_CACHE.with(|cache| cache.borrow_mut().epoch = epoch);
        let table: Shared<u32, u32> = Shared::new();
        let start = SWEEP_EVERY * 4;
        set_epoch(start + 1);
        table.get_or_compute(1, || 1);
        set_epoch(start + 2);
        table.get_or_compute(2, || 2);
        set_epoch(start + 300);
        table.get_or_compute(4, || 4);
        assert_eq!(table.table().entries.len(), 3, "no sweep off schedule");

        set_epoch(start + STALE_AFTER + SWEEP_EVERY);
        assert_eq!(table.get_or_compute(3, || 3), 3);
        let mut keys: Vec<u32> = table.table().entries.keys().map(|(key, _)| *key).collect();
        keys.sort_unstable();
        assert_eq!(keys, [3, 4], "the stale ones are gone, the used one stays");
    }

    /// At a sweep epoch a stale entry is dropped and its key is recomputed on its
    /// next lookup; a second lookup in that epoch sweeps nothing more.
    #[test]
    fn a_stale_entry_is_dropped_at_a_sweep_epoch_and_recomputed() {
        let set_epoch = |epoch: u64| FILE_CACHE.with(|cache| cache.borrow_mut().epoch = epoch);
        let table: Shared<u32, u32> = Shared::new();
        let start = SWEEP_EVERY * 4;
        set_epoch(start + 1);
        assert_eq!(table.get_or_compute(1, || 10), 10);

        let sweep_epoch = start + STALE_AFTER + SWEEP_EVERY;
        set_epoch(sweep_epoch);
        let mut computed = 0;
        assert_eq!(
            table.get_or_compute(2, || {
                computed += 1;
                20
            }),
            20
        );
        assert!(
            !table.table().entries.contains_key(&(1, None)),
            "stale, so swept"
        );
        assert_eq!(
            table.get_or_compute(1, || {
                computed += 1;
                11
            }),
            11,
            "recomputed, not served"
        );
        assert_eq!(computed, 2);

        // The sweep of this epoch has run: an entry that is already stale is kept
        // by a second lookup in the same epoch.
        table
            .table()
            .entries
            .insert((5, None), (7, Arc::from([]), start));
        assert_eq!(table.get_or_compute(6, || 0), 0);
        assert!(
            table.table().entries.contains_key(&(5, None)),
            "no second sweep"
        );
    }

    /// What one process computed is not there for the next.
    #[test]
    fn a_process_starts_with_an_empty_table() {
        use crate::env_access::test_env::set_var;
        let table: Shared<u8, u8> = Shared::new();
        let first = set_var("VESPERA_TEST_PROCESS", "first");
        assert_eq!(table.get_or_compute(1, || 10), 10);
        assert_eq!(table.get_or_compute(1, || 11), 10, "kept while it runs");
        drop(first);
        let _second = set_var("VESPERA_TEST_PROCESS", "second");
        assert_eq!(table.get_or_compute(1, || 12), 12);
    }
}
