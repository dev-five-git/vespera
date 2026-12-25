//! `collect` that is cheap to compile.
//!
//! Every application compiles this crate, unoptimised, and what `std` collects
//! with is compiled again for each iterator type, which is at each place that
//! collects: for a `Vec` up to two growing loops and the `size_hint` of every
//! adapter (150 lines of LLVM IR behind a `map`, 360 behind a `flat_map`), for a
//! `BTreeMap` a stable sort and a bulk build (2,000 lines). These are one loop
//! over `next`.
//!
//! Use them for every `Vec`, `BTreeMap` and `BTreeSet`; what becomes a hash map,
//! a `String`, tokens or a `Result` stays a `collect`.

use std::collections::{BTreeMap, BTreeSet};

#[expect(
    clippy::while_let_on_iterator,
    reason = "a `for` compiles an `into_iter` for each iterator too"
)]
pub trait Gather: Iterator + Sized {
    /// `collect::<Vec<_>>()`.
    fn into_list(mut self) -> Vec<Self::Item> {
        let mut list = Vec::new();
        while let Some(item) = self.next() {
            list.push(item);
        }
        list
    }

    /// `collect::<BTreeMap<_, _>>()`: the last value of a key counts.
    fn into_map<K: Ord, V>(mut self) -> BTreeMap<K, V>
    where
        Self: Iterator<Item = (K, V)>,
    {
        let mut map = BTreeMap::new();
        while let Some((key, value)) = self.next() {
            map.insert(key, value);
        }
        map
    }

    /// `collect::<BTreeSet<_>>()`: the last of equal items stays.
    fn into_set(mut self) -> BTreeSet<Self::Item>
    where
        Self::Item: Ord,
    {
        let mut set = BTreeSet::new();
        while let Some(item) = self.next() {
            set.replace(item);
        }
        set
    }
}

impl<I: Iterator> Gather for I {}

/// `BTreeMap::from([(key, value)])`.
pub fn entry<K: Ord, V>(key: K, value: V) -> BTreeMap<K, V> {
    let mut map = BTreeMap::new();
    map.insert(key, value);
    map
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use super::*;

    /// As written: a path equals its other spellings.
    fn spelled(set: BTreeSet<&Path>) -> Vec<&OsStr> {
        set.into_iter().map(Path::as_os_str).collect()
    }

    #[test]
    fn a_list_is_what_collect_makes() {
        let items = || (0..100).flat_map(|n| 0..n).chain([7]);
        assert_eq!(items().into_list(), items().collect::<Vec<_>>());
        assert_eq!(std::iter::empty::<u8>().into_list(), Vec::<u8>::new());
    }

    /// Of a repeated key the last value, and of equal items (one path spelled
    /// in two ways) the last spelling.
    #[test]
    fn a_map_and_a_set_are_what_collect_makes() {
        let entries = || [("b", 1), ("a", 2), ("b", 3)].into_iter();
        assert_eq!(entries().into_map(), entries().collect::<BTreeMap<_, _>>());
        assert_eq!(entry("b", 3), BTreeMap::from([("b", 3)]));

        let paths = || ["a//b", "c", "a/b"].map(Path::new).into_iter();
        assert_eq!(
            spelled(paths().into_set()),
            spelled(paths().collect::<BTreeSet<_>>())
        );
        assert_eq!(spelled(paths().into_set()), ["a/b", "c"]);
    }

    /// The spellings that are compiled again for each place, where the build of
    /// an application compiles them.
    #[test]
    fn no_other_file_writes_what_is_compiled_once_here() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in crate::file_utils::collect_files(&src).unwrap() {
            let name = file.strip_prefix(&src).unwrap().to_string_lossy();
            if name.contains("tests") || name == "gather.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let built = text.split("\nmod tests").next().unwrap_or_default();
            let code = |line: &&str| !line.trim_start().starts_with("//");
            for (spelling, instead) in [
                ("collect::<Vec", "gather::Gather"),
                ("collect::<BTree", "gather::Gather"),
                ("BTreeMap::from([", "gather::entry"),
                ("attr.parse_nested_meta(", "tree_walk::nested_meta"),
            ] {
                let found = built
                    .lines()
                    .filter(code)
                    .any(|line| line.contains(spelling));
                assert!(
                    !found || name == "tree_walk.rs",
                    "{name}: {instead} for `{spelling}`"
                );
            }
        }
    }
}
