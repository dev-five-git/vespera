//! The metadata fingerprint every file cache of this module compares.

use std::time::SystemTime;

/// Combined per-file fingerprint: modification time, byte length, the
/// platform's change stamp and whether the path is a regular file, all read
/// from a single `fs::metadata` call.
///
/// Pairing length with mtime catches a **timestamp-preserving edit that
/// changes the file size** — a `git checkout`, a `cp -p`, or a build-cache
/// restore that resets mtime — which a bare-`SystemTime` cache silently
/// served stale. The change stamp ([`crate::trust::change_stamp`]: change
/// time and inode on Unix, nothing elsewhere) catches the ones that keep the
/// size too. What is left — a same-mtime, same-size edit the platform cannot
/// tell — is the documented limit of metadata, which a record kept across
/// processes closes with a content hash (see [`crate::trust`]).
///
/// A directory (or any other non-file) has one fingerprint whatever its
/// times: nothing here reads content from one, only that it exists and is no
/// file, and its listing is an input of its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileFingerprint {
    mtime: SystemTime,
    len: u64,
    change: u64,
    file: bool,
}

/// A [`FileFingerprint`] as plain numbers, for a record kept on disk: the
/// mtime since the Unix epoch (seconds, nanoseconds), the length, the change
/// stamp and the file flag.
pub type Parts = (u64, u32, u64, u64, bool);

impl FileFingerprint {
    /// The fingerprint of the path `meta` describes; `None` when the platform
    /// gives a file no mtime.
    pub fn of(meta: &std::fs::Metadata) -> Option<Self> {
        if !meta.is_file() {
            return Some(Self {
                mtime: SystemTime::UNIX_EPOCH,
                len: 0,
                change: 0,
                file: false,
            });
        }
        Some(Self {
            mtime: meta.modified().ok()?,
            len: meta.len(),
            change: crate::trust::change_stamp(meta),
            file: true,
        })
    }

    /// Whether the path is a regular file (after symlinks).
    pub const fn is_file(self) -> bool {
        self.file
    }

    /// Whether the file may be rewritten without this fingerprint changing,
    /// for a reader that started at `floor` ([`crate::trust::racy`]). A
    /// directory never is: its fingerprint holds no time.
    pub fn racy(self, floor: SystemTime) -> bool {
        self.file && crate::trust::racy(self.mtime, floor)
    }

    /// The fingerprint as plain numbers. `None` for an mtime before the epoch.
    pub fn to_parts(self) -> Option<Parts> {
        let since = self.mtime.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some((
            since.as_secs(),
            since.subsec_nanos(),
            self.len,
            self.change,
            self.file,
        ))
    }

    /// The fingerprint [`Self::to_parts`] gave `parts` for; `None` for parts
    /// it never gives (a corrupt record).
    pub fn from_parts((secs, nanos, len, change, file): Parts) -> Option<Self> {
        let since = (nanos < 1_000_000_000).then(|| std::time::Duration::new(secs, nanos))?;
        Some(Self {
            mtime: SystemTime::UNIX_EPOCH.checked_add(since)?,
            len,
            change,
            file,
        })
    }

    /// A fingerprint no file has (tests seed stale cache entries with it).
    #[cfg(test)]
    pub const fn stale_for_test(len: u64) -> Self {
        Self {
            mtime: SystemTime::UNIX_EPOCH,
            len,
            change: 0,
            file: true,
        }
    }
}

/// Whether `path` is a regular file, read through the fingerprint cache: the
/// answer is an input of an enclosing tracked computation, like a read.
pub fn is_file(path: &std::path::Path) -> bool {
    super::get_file_fingerprint(path).is_some_and(FileFingerprint::is_file)
}

/// The content hash ([`crate::trust::content_hash`]) of `path` as this
/// invocation reads it: of the cached content when the file was read through
/// the cache (the very text a computation saw), else of the bytes on disk.
/// `None` when it cannot be read (a directory, a missing file).
pub fn content_hash(path: &std::path::Path) -> Option<u64> {
    super::get_file_content(path).map_or_else(
        || crate::trust::file_content_hash(path),
        |content| Some(crate::trust::content_hash(content.as_bytes())),
    )
}

/// The earliest moment a file read this thread still serves may have been
/// made at: the floor [`FileFingerprint::racy`] is asked with before a
/// fingerprint goes into a record kept across processes.
pub fn read_floor() -> SystemTime {
    super::FILE_CACHE.with(|cache| cache.borrow().read_floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `is_file` is a tracked read; the content hash is the cached text's, or
    /// the bytes' for a file the cache cannot hold (not UTF-8).
    #[test]
    fn probes_and_hashes_go_through_the_cache() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        let binary = temp.path().join("b.bin");
        std::fs::write(&path, "abc").unwrap();
        std::fs::write(&binary, [0xff, 0xfe]).unwrap();
        super::super::bump_epoch();
        let ((file, dir, gone), deps) = super::super::tracked(|| {
            (
                is_file(&path),
                is_file(temp.path()),
                is_file(&temp.path().join("gone.rs")),
            )
        });
        assert_eq!((file, dir, gone), (true, false, false));
        assert_eq!(deps.count(), 3, "each probe is an input");
        assert_eq!(
            content_hash(&path),
            Some(crate::trust::content_hash(b"abc"))
        );
        assert_eq!(
            content_hash(&binary),
            Some(crate::trust::content_hash(&[0xff, 0xfe]))
        );
        assert_eq!(content_hash(temp.path()), None);
        // The floor is this epoch's start: not later than now.
        assert!(read_floor() <= SystemTime::now());
    }

    #[test]
    fn parts_round_trip_and_reject_corrupt_records() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "abc").unwrap();
        let file = FileFingerprint::of(&std::fs::metadata(&path).unwrap()).unwrap();
        assert!(file.is_file());
        assert_eq!(
            FileFingerprint::from_parts(file.to_parts().unwrap()),
            Some(file)
        );
        assert_eq!(
            FileFingerprint::from_parts((0, 1_000_000_000, 0, 0, true)),
            None
        );
        assert_eq!(FileFingerprint::from_parts((u64::MAX, 0, 0, 0, true)), None);
        let before_epoch = FileFingerprint {
            mtime: SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(1),
            ..file
        };
        assert_eq!(before_epoch.to_parts(), None);
    }

    /// A directory's fingerprint says only that it is one: adding a file to
    /// it (a new mtime) changes nothing, and it is never racy.
    #[test]
    fn a_directory_has_one_fingerprint() {
        let temp = tempfile::TempDir::new().unwrap();
        let of = || FileFingerprint::of(&std::fs::metadata(temp.path()).unwrap()).unwrap();
        let before = of();
        std::fs::write(temp.path().join("new.rs"), "").unwrap();
        assert_eq!(of(), before);
        assert!(!before.is_file());
        assert!(!before.racy(SystemTime::now()));
        assert_eq!(before.to_parts(), Some((0, 0, 0, 0, false)));
    }

    #[test]
    fn a_fresh_file_is_racy_until_it_ages() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "abc").unwrap();
        let of = || FileFingerprint::of(&std::fs::metadata(&path).unwrap()).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert!(of().racy(modified), "read in the tick it was written in");
        assert!(of().racy(modified + std::time::Duration::from_secs(1)));
        assert!(!of().racy(modified + std::time::Duration::from_secs(3)));
        crate::trust::test_support::backdate(&path);
        assert!(!of().racy(SystemTime::now()));
        assert_ne!(FileFingerprint::stale_for_test(3), of());
    }
}
