//! [`PerLayout`]: tracked values kept beside the crate layout they were read
//! in, not under a key that holds it.

use std::borrow::Borrow;
use std::hash::Hash;

use super::sweep;
use super::tracked::{Tracked, TrackedMemo};
use crate::schema_macro::crate_layout::CrateLayout;

/// One [`TrackedMemo`] per crate layout.
///
/// What a module path or a file stands for depends on the layout it is read
/// in, and one compilation has one layout, or one per target directory its
/// macros are written in. Kept beside the memo instead of inside its keys, a
/// lookup borrows what it asks for (a `[String]`, a `Path`): no key is built,
/// cloned and dropped to find a value that is there, and one `schema_type!`
/// call asks a few hundred times.
pub struct PerLayout<K, T> {
    memos: Vec<(Option<CrateLayout>, TrackedMemo<K, T>)>,
    swept: u64,
}

impl<K: Hash + Eq, T: Clone> PerLayout<K, T> {
    /// No layout, no value.
    pub const fn new() -> Self {
        Self {
            memos: Vec::new(),
            swept: 0,
        }
    }

    /// Where the memo of `layout` is, if it has one.
    fn position(&self, layout: Option<&CrateLayout>) -> Option<usize> {
        let mut kept = self.memos.iter();
        kept.position(|(kept, _)| kept.as_ref() == layout)
    }

    /// The value of `key` in `layout` while its inputs are unchanged
    /// ([`Tracked::get`]).
    pub fn get<Q>(&mut self, layout: Option<&CrateLayout>, key: &Q) -> Option<T>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let at = self.position(layout)?;
        self.memos[at].1.get(key)
    }

    /// Store `entry` for `key` in `layout`. In a sweep epoch the stale entries
    /// of every layout go first, and the layouts left without any.
    pub fn insert(&mut self, layout: Option<&CrateLayout>, key: K, entry: Tracked<T>) {
        if let Some(oldest) = sweep::due(&mut self.swept) {
            self.memos.retain_mut(|(_, memo)| {
                memo.drop_before(oldest);
                memo.count() > 0
            });
        }
        let at = self.position(layout).unwrap_or_else(|| {
            self.memos.push((layout.cloned(), TrackedMemo::new()));
            self.memos.len() - 1
        });
        self.memos[at].1.insert(key, entry);
    }

    /// How many entries are held, over every layout.
    pub fn count(&self) -> usize {
        self.memos.iter().map(|(_, memo)| memo.count()).sum()
    }

    /// The values held, as computed (unvalidated).
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.memos.iter().flat_map(|(_, memo)| memo.values())
    }

    /// The inputs the entry of `key` in `layout` was computed from.
    #[cfg(test)]
    pub fn inputs_of(&self, layout: Option<&CrateLayout>, key: &K) -> Option<Vec<String>> {
        let at = self.position(layout)?;
        self.memos[at].1.inputs_of(key)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::FILE_CACHE;
    use super::super::sweep::{STALE_AFTER, SWEEP_EVERY};
    use super::*;

    /// A value is found by a borrowed key in the layout it was stored for and
    /// in no other; equal layouts made apart are one.
    #[test]
    fn a_value_belongs_to_its_layout() {
        let layout = |dir: &str| CrateLayout::new(PathBuf::from(dir), Vec::new());
        let (src, tests) = (layout("src"), layout("tests"));
        let mut memo: PerLayout<Vec<String>, u8> = PerLayout::new();
        let key = [String::from("crate"), String::from("a")];
        assert_eq!(memo.get(Some(&src), &key[..]), None);
        memo.insert(Some(&src), key.to_vec(), Tracked::compute(|| 1));
        memo.insert(None, key.to_vec(), Tracked::compute(|| 2));
        assert_eq!(memo.get(Some(&layout("src")), &key[..]), Some(1));
        assert_eq!(memo.get(None, &key[..]), Some(2));
        assert_eq!(memo.get(Some(&tests), &key[..]), None);
        assert_eq!(memo.get(Some(&src), &key[..1]), None);
        assert_eq!((memo.count(), memo.values().sum::<u8>()), (2, 3));
        let inputs = |layout| memo.inputs_of(layout, &key.to_vec());
        assert_eq!(inputs(Some(&src)), Some(Vec::new()));
        assert_eq!(inputs(Some(&tests)), None);
    }

    /// A host that kept one thread for many crates holds nothing of a crate it
    /// has left behind: a sweep drops the layout with its last entry.
    #[test]
    fn a_sweep_drops_the_layouts_left_empty() {
        let set_epoch = |epoch: u64| FILE_CACHE.with(|cache| cache.borrow_mut().epoch = epoch);
        let layout = |at: u8| CrateLayout::new(PathBuf::from(at.to_string()), Vec::new());
        let mut memo: PerLayout<u8, u8> = PerLayout::new();
        let start = SWEEP_EVERY * 4;
        set_epoch(start + 1);
        for at in 0..3 {
            memo.insert(Some(&layout(at)), at, Tracked::compute(|| at));
        }
        set_epoch(start + STALE_AFTER);
        assert_eq!(memo.get(Some(&layout(1)), &1), Some(1), "in use");
        set_epoch(start + STALE_AFTER + SWEEP_EVERY);
        memo.insert(Some(&layout(9)), 9, Tracked::compute(|| 9));
        assert_eq!((memo.memos.len(), memo.count()), (2, 2));
        assert_eq!(memo.get(Some(&layout(1)), &1), Some(1));
        assert_eq!(memo.get(Some(&layout(0)), &0), None);
    }
}
