//! A 64-bit FNV-1a hasher whose output is fixed by its specification, for the
//! hashes that name files on disk (`routes-<tag>.cache`,
//! `export-routes-<tag>-<app>-<hash>.cache`, the `<stem>-<hash>.json`
//! sidecars, the feature-set part of the build discriminator).
//!
//! `DefaultHasher`'s algorithm is not stable across Rust releases, so a
//! toolchain upgrade would name every such file differently and orphan the old
//! ones for good (R57-MR6-L1). Here the byte stream is fixed as well: integers
//! go in little-endian, and a `str` (through its `Hash` impl, which ends in a
//! `write_u8`) is its UTF-8 bytes followed by `0xff`, a byte UTF-8 never
//! contains. Hashes that only compare values within one build may keep
//! `DefaultHasher`.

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

/// Hash of one string, the same byte stream `str::hash` feeds a hasher.
pub(super) fn stable_str_hash(value: &str) -> u64 {
    use std::hash::Hash as _;
    let mut hasher = StableHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use std::hash::Hash as _;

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
                part.hash(&mut hasher);
            }
            hasher.finish()
        };
        assert_ne!(joined(&["ab", "c"]), joined(&["a", "bc"]));
        assert_eq!(stable_str_hash("ab"), joined(&["ab"]));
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
