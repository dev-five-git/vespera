//! A 64-bit hasher whose output is fixed by this crate
//! ([`crate::trust::hash_bytes`]), for the hashes that name files on disk
//! (`routes-<tag>.cache`, `export-routes-<tag>-<app>-<hash>.cache`, the
//! `<stem>-<hash>.json` sidecars, the feature-set part of the build
//! discriminator).
//!
//! `DefaultHasher`'s algorithm is not stable across Rust releases, so a
//! toolchain upgrade would name every such file differently and orphan the old
//! ones for good (R57-MR6-L1). Here what is hashed is fixed as well: an integer
//! is one word, and a string is written explicitly by [`feed_str`], as its UTF-8
//! bytes. Strings are not fed through their `Hash` impl, whose byte stream
//! (`Hasher::write_str`) is std's to change, so a std change cannot rename these
//! files (R90-MR6-L1).
//! One input is still std's: a merging `vespera!`'s call-site file goes in
//! through `Path`'s `Hash` (see `invocation_tag_at`), so a std change to that
//! stream renames the files of merging invocations only.
//! Hashes that only compare values may use `DefaultHasher`, which costs several
//! times as much in a macro built without optimisation.

use std::hash::Hasher;

use crate::trust::{HASH_SEED, hash_bytes, hash_word};

/// The hash of what is written to it (see the module docs).
#[derive(Clone)]
pub(super) struct StableHasher(u64);

impl StableHasher {
    pub(super) fn new() -> Self {
        Self(HASH_SEED)
    }
}

impl Hasher for StableHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0 = hash_bytes(self.0, bytes);
    }

    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    fn write_u16(&mut self, value: u16) {
        self.write_u64(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = hash_word(self.0, value);
    }

    fn write_u128(&mut self, value: u128) {
        self.write(&value.to_le_bytes());
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

/// Feeds one string: its UTF-8 bytes, in one call (each ends with their number,
/// see [`hash_bytes`], so two strings are not their concatenation).
pub(super) fn feed_str(hasher: &mut impl Hasher, value: &str) {
    hasher.write(value.as_bytes());
}

/// Feeds an optional string: a `usize` tag (`0` = `None`, `1` = `Some`), then
/// the string when present.
pub(super) fn feed_opt_str(hasher: &mut impl Hasher, value: Option<&str>) {
    match value {
        None => hasher.write_usize(0),
        Some(value) => {
            hasher.write_usize(1);
            feed_str(hasher, value);
        }
    }
}

/// Feeds a string list: its length as a `usize`, then each string.
pub(super) fn feed_strs<'a>(
    hasher: &mut impl Hasher,
    values: impl ExactSizeIterator<Item = &'a str>,
) {
    hasher.write_usize(values.len());
    for value in values {
        feed_str(hasher, value);
    }
}

/// Hash of one string, as [`feed_str`] feeds it.
pub fn stable_str_hash(value: &str) -> u64 {
    let mut hasher = StableHasher::new();
    feed_str(&mut hasher, value);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_terminated_so_splits_differ() {
        let joined = |parts: &[&str]| {
            let mut hasher = StableHasher::new();
            for part in parts {
                feed_str(&mut hasher, part);
            }
            hasher.finish()
        };
        assert_ne!(joined(&["ab", "c"]), joined(&["a", "bc"]));
        assert_eq!(stable_str_hash("ab"), joined(&["ab"]));
    }

    /// The string helpers feed exactly what their docs name, so the digests built
    /// from them are the explicit streams.
    #[test]
    fn string_helpers_feed_what_is_documented() {
        let digest = |feed: &dyn Fn(&mut StableHasher)| {
            let mut hasher = StableHasher::new();
            feed(&mut hasher);
            hasher.finish()
        };
        assert_eq!(digest(&|h| feed_str(h, "a")), digest(&|h| h.write(b"a")));
        assert_eq!(
            digest(&|h| feed_opt_str(h, None)),
            digest(&|h| h.write_u64(0))
        );
        assert_eq!(
            digest(&|h| feed_opt_str(h, Some("a"))),
            digest(&|h| {
                h.write_u64(1);
                h.write(b"a");
            })
        );
        assert_eq!(
            digest(&|h| feed_strs(h, ["a", "b"].into_iter())),
            digest(&|h| {
                h.write_u64(2);
                h.write(b"a");
                h.write(b"b");
            })
        );
    }

    /// `stable_str_hash` is pinned to the UTF-8 bytes of the string
    /// (R90-MR6-L1): a std change to `str`'s `Hash` must not rename files.
    #[test]
    fn stable_str_hash_is_pinned() {
        assert_eq!(stable_str_hash("ab"), 0x2b23_ed71_381a_81b6);
    }

    #[test]
    fn an_integer_is_one_word() {
        let digest = |write: &dyn Fn(&mut StableHasher)| {
            let mut hasher = StableHasher::new();
            write(&mut hasher);
            hasher.finish()
        };
        let word = |value| digest(&|hasher| hasher.write_u64(value));
        assert_eq!(digest(&|hasher| hasher.write_u8(0x7f)), word(0x7f));
        assert_eq!(digest(&|hasher| hasher.write_u16(0x0102)), word(0x0102));
        assert_eq!(
            digest(&|hasher| hasher.write_u32(0x0102_0304)),
            word(0x0102_0304)
        );
        assert_eq!(digest(&|hasher| hasher.write_usize(3)), word(3));
        assert_eq!(word(3), hash_word(HASH_SEED, 3));
        assert_eq!(
            digest(&|hasher| hasher.write_u128(1)),
            hash_bytes(HASH_SEED, &1u128.to_le_bytes())
        );
    }
}
