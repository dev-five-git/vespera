//! A 64-bit FNV-1a hasher whose output is fixed by its specification, for the
//! hashes that name files on disk (`routes-<tag>.cache`,
//! `export-routes-<tag>-<app>-<hash>.cache`, the `<stem>-<hash>.json`
//! sidecars, the feature-set part of the build discriminator).
//!
//! `DefaultHasher`'s algorithm is not stable across Rust releases, so a
//! toolchain upgrade would name every such file differently and orphan the old
//! ones for good (R57-MR6-L1). Here the byte stream is fixed as well: integers
//! go in little-endian, and a string is written explicitly by [`feed_str`]: its
//! UTF-8 bytes followed by `0xff`, a byte UTF-8 never contains. Strings are not
//! fed through their `Hash` impl, whose byte stream (`Hasher::write_str`) is
//! std's to change, so a std change cannot rename these files (R90-MR6-L1).
//! One input is still std's: a merging `vespera!`'s call-site file goes in
//! through `Path`'s `Hash` (see `invocation_tag_at`), so a std change to that
//! stream renames the files of merging invocations only.
//! Hashes that only compare values within one build may keep `DefaultHasher`.

use std::hash::Hasher;

const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a over the bytes written to it (see the module docs).
#[derive(Clone)]
pub(super) struct StableHasher(u64);

impl StableHasher {
    pub(super) fn new() -> Self {
        Self(OFFSET_BASIS)
    }
}

impl Hasher for StableHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(PRIME);
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write(&[value]);
    }

    fn write_u16(&mut self, value: u16) {
        self.write(&value.to_le_bytes());
    }

    fn write_u32(&mut self, value: u32) {
        self.write(&value.to_le_bytes());
    }

    fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }

    fn write_u128(&mut self, value: u128) {
        self.write(&value.to_le_bytes());
    }

    fn write_usize(&mut self, value: usize) {
        self.write(&(value as u64).to_le_bytes());
    }
}

/// Feeds one string: its UTF-8 bytes, then `0xff` (see the module docs).
pub(super) fn feed_str(hasher: &mut impl Hasher, value: &str) {
    hasher.write(value.as_bytes());
    hasher.write_u8(0xff);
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

/// Hash of one string, the byte stream [`feed_str`] writes.
pub fn stable_str_hash(value: &str) -> u64 {
    let mut hasher = StableHasher::new();
    feed_str(&mut hasher, value);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published FNV-1a 64-bit test vectors: the algorithm is pinned, so a
    /// name derived from it cannot drift with the toolchain.
    #[test]
    fn fnv1a_matches_the_published_vectors() {
        let hash = |bytes: &[u8]| {
            let mut hasher = StableHasher::new();
            hasher.write(bytes);
            hasher.finish()
        };
        assert_eq!(hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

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

    /// The string helpers write exactly the bytes their docs name, so the
    /// digests built from them are the explicit streams.
    #[test]
    fn string_helpers_write_the_documented_bytes() {
        let bytes = |feed: &dyn Fn(&mut StableHasher)| {
            let mut hasher = StableHasher::new();
            feed(&mut hasher);
            hasher.finish()
        };
        let raw = |value: &[u8]| bytes(&|hasher| hasher.write(value));
        assert_eq!(bytes(&|h| feed_str(h, "a")), raw(&[b'a', 0xff]));
        assert_eq!(bytes(&|h| feed_opt_str(h, None)), raw(&[0; 8]));
        assert_eq!(
            bytes(&|h| feed_opt_str(h, Some("a"))),
            raw(&[1, 0, 0, 0, 0, 0, 0, 0, b'a', 0xff])
        );
        assert_eq!(
            bytes(&|h| feed_strs(h, ["a", "b"].into_iter())),
            raw(&[2, 0, 0, 0, 0, 0, 0, 0, b'a', 0xff, b'b', 0xff])
        );
    }

    /// `stable_str_hash` is pinned to the UTF-8 bytes followed by `0xff`
    /// (R90-MR6-L1): a std change to `str`'s `Hash` must not rename files.
    #[test]
    fn stable_str_hash_is_pinned() {
        assert_eq!(stable_str_hash("ab"), 0xe720_2e19_0542_452f);
    }

    #[test]
    fn integers_are_fed_little_endian() {
        let feed = |write: &dyn Fn(&mut StableHasher)| {
            let mut hasher = StableHasher::new();
            write(&mut hasher);
            hasher.finish()
        };
        let bytes = |value: &[u8]| feed(&|hasher| hasher.write(value));
        assert_eq!(feed(&|hasher| hasher.write_u8(0x7f)), bytes(&[0x7f]));
        assert_eq!(
            feed(&|hasher| hasher.write_u16(0x0102)),
            bytes(&[0x02, 0x01])
        );
        assert_eq!(
            feed(&|hasher| hasher.write_u32(0x0102_0304)),
            bytes(&[0x04, 0x03, 0x02, 0x01])
        );
        assert_eq!(
            feed(&|hasher| hasher.write_u64(0x0102_0304_0506_0708)),
            bytes(&[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01])
        );
        assert_eq!(
            feed(&|hasher| hasher.write_u128(1)),
            bytes(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        );
        assert_eq!(
            feed(&|hasher| hasher.write_usize(3)),
            bytes(&[3, 0, 0, 0, 0, 0, 0, 0])
        );
    }
}
