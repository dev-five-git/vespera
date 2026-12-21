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
//! whose inputs are not plain (a group, a cut-off) is not shared.
//!
//! Every input that is not a file read must be part of the key (the crate
//! layout, the cfg feature set, ...): two crates or configurations never share
//! a value.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use super::profile::{self, Counter};
use super::tracked::{PlainDep, plain_still_valid, tracked};

/// Entries one table keeps before it is cleared (a long-lived server may see
/// many crates and edits; under rustc one crate has far fewer keys).
const CAP: usize = 4096;

/// A shared value and the inputs it was computed from.
type Entry<V> = (V, Arc<[PlainDep]>);

type Table<K, V> = Mutex<HashMap<K, Entry<V>>>;

/// A process-wide table of tracked values (see the module docs).
pub struct Shared<K, V>(LazyLock<Table<K, V>>);

impl<K: Hash + Eq, V: Clone> Shared<K, V> {
    /// An empty table.
    pub const fn new() -> Self {
        Self(LazyLock::new(|| Mutex::new(HashMap::new())))
    }

    fn table(&self) -> MutexGuard<'_, HashMap<K, Entry<V>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The value of `key`: the shared one while its inputs still read the
    /// same, else `compute` (run tracked, its inputs then shared with the
    /// result). Every input read here is recorded in the enclosing tracked
    /// computation, exactly as `compute` itself would record them.
    pub fn get_or_compute(&self, key: K, compute: impl FnOnce() -> V) -> V {
        let shared = self.table().get(&key).cloned();
        if let Some((value, deps)) = shared
            && plain_still_valid(&deps)
        {
            profile::bump(Counter::SharedHit);
            return value;
        }
        profile::bump(Counter::SharedCompute);
        let (value, deps) = tracked(compute);
        if let Some(deps) = deps.plain() {
            insert(&mut self.table(), key, (value.clone(), deps.into()));
        }
        value
    }
}

/// Store `entry`, starting the table over when it is full.
fn insert<K: Hash + Eq, V>(table: &mut HashMap<K, Entry<V>>, key: K, entry: Entry<V>) {
    if table.len() >= CAP {
        table.clear();
    }
    table.insert(key, entry);
}

#[cfg(test)]
mod tests {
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
        let mut table = HashMap::new();
        for index in 0..=CAP {
            insert(&mut table, index, ((), Arc::from([])));
        }
        assert_eq!(table.len(), 1, "cleared when full, then inserted");
    }
}
