//! When a file's metadata may stand in for its content.
//!
//! Every build cache of this crate skips reading a file whose metadata still
//! matches what a record holds for it. Metadata is trusted on three conditions,
//! each closing one way an edit could hide behind an unchanged mtime and
//! length; when one fails, the record's **content hash** decides instead, so a
//! record is never served for other content and never discarded for a mere
//! metadata change.
//!
//! 1. **Racy timestamps** ([`racy`], git's rule for its index). A file modified
//!    within [`RACY_WINDOW`] of the moment its reader started (or later, or in
//!    the future) can be rewritten once more inside the same timestamp tick
//!    (FAT stores 2 s ticks, some network mounts 1 s), leaving mtime and length
//!    as they were. Such a file's metadata is never recorded as trusted: its
//!    fingerprint is stored as unknown and every later check hashes it, until a
//!    check finds it old enough and records the fingerprint.
//! 2. **Change time and identity** ([`change_stamp`]). `cp -p`, `rsync -t`,
//!    `touch -r`, tar and mtime-normalising checkouts restore the mtime, but
//!    cannot restore the inode's change time (Unix; and they usually replace
//!    the inode). Both are part of every fingerprint there. Windows has no
//!    std-visible change time, so it uses the creation time, which a new file
//!    gets (NTFS may keep it for a name recreated within ~15 s); an in-place
//!    rewrite that restores the mtime and keeps the length is caught by
//!    condition 1 or 3 only. Other targets use `0`.
//! 3. **`VESPERA_CACHE_VERIFY=content`** ([`verify_content`]). Opt-in for CI and
//!    build sandboxes that pin every mtime to a constant: no metadata is
//!    trusted, every record is verified by content hash.
//!
//! The change stamp and the content hash are FNV-1a 64 (see [`fnv1a`]), not
//! `DefaultHasher`: both are persisted, and std does not fix that algorithm.

use std::time::{Duration, SystemTime};

/// FNV-1a 64 offset basis and prime (the published constants).
pub const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64 of `bytes`, continuing from `state`. The algorithm is fixed by
/// its specification, so a value stored in a record means the same on every
/// toolchain (`DefaultHasher`'s algorithm is unspecified across Rust releases).
pub fn fnv1a(state: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(state, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// How close to its reader's start a modification must be for a later rewrite
/// to be able to keep the mtime: the coarsest timestamp tick in common use
/// (FAT, 2 s).
pub const RACY_WINDOW: Duration = Duration::from_secs(2);

/// Whether a file last modified at `modified` may be rewritten after a reader
/// that started at `floor` saw it without its mtime changing (see the module
/// docs). `floor` must not be later than the read: a later rewrite then has
/// an mtime of at least `floor` less one tick.
pub fn racy(modified: SystemTime, floor: SystemTime) -> bool {
    modified
        .checked_add(RACY_WINDOW)
        .is_none_or(|limit| limit >= floor)
}

/// What a timestamp-preserving rewrite cannot keep: the change time, the
/// inode and its device (Unix; `0` elsewhere, see the module docs). Compared
/// for equality only.
#[cfg(unix)]
pub fn change_stamp(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut hash = fnv1a(FNV_OFFSET, &meta.ctime().to_le_bytes());
    hash = fnv1a(hash, &meta.ctime_nsec().to_le_bytes());
    hash = fnv1a(hash, &meta.ino().to_le_bytes());
    hash = fnv1a(hash, &meta.dev().to_le_bytes());
    // `0` is "no stamp": never the stamp of a real file.
    hash | 1
}

/// Windows: the creation time, which a file replaced by a new one (an editor's
/// save-by-rename, `rm` + write) gets afresh even when a tool restores its
/// mtime. An in-place rewrite keeps it, so that case stays with conditions 1
/// and 3 (std exposes no change time there). NTFS tunnelling keeps the
/// creation time of a name recreated within about 15 s of its deletion, so a
/// quick replacement is not told apart there: conditions 1 and 3 cover it.
#[cfg(windows)]
pub fn change_stamp(meta: &std::fs::Metadata) -> u64 {
    use std::os::windows::fs::MetadataExt;
    // `| 1`: never the "no stamp" value `0`.
    fnv1a(FNV_OFFSET, &meta.creation_time().to_le_bytes()) | 1
}

/// Other platforms: nothing a restore cannot keep is readable here.
#[cfg(not(any(unix, windows)))]
pub const fn change_stamp(_meta: &std::fs::Metadata) -> u64 {
    0
}

/// Whether `VESPERA_CACHE_VERIFY=content` asks for every persisted record to
/// be verified by content hash (see the module docs). Any other value, or
/// none, keeps the metadata fast path.
pub fn verify_content() -> bool {
    crate::env_access::var("VESPERA_CACHE_VERIFY").is_ok_and(|value| value == "content")
}

/// The content hash a record keeps beside a file's metadata: FNV-1a 64 of the
/// bytes. It is persisted (route, verdict, cron and sidecar records), so it
/// must be the same algorithm on every toolchain.
pub fn content_hash(bytes: &[u8]) -> u64 {
    fnv1a(FNV_OFFSET, bytes)
}

/// [`content_hash`] of the file at `path` as it reads now; `None` when it
/// cannot be read.
pub fn file_content_hash(path: &std::path::Path) -> Option<u64> {
    std::fs::read(path).ok().map(|bytes| content_hash(&bytes))
}

#[cfg(test)]
pub mod test_support {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    /// Set the mtime of `path` (tests place a file outside or inside the racy
    /// window, or restore a timestamp after a rewrite).
    pub fn set_mtime(path: &Path, modified: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(modified))
            .unwrap();
    }

    /// Date `path` an hour back: its metadata is then trusted by a record
    /// written now.
    pub fn backdate(path: &Path) {
        set_mtime(path, SystemTime::now() - Duration::from_secs(3600));
    }

    /// Date `path` a minute ahead: inside the racy window of whatever reads
    /// it next, however long the test is stalled before that read.
    pub fn make_racy(path: &Path) {
        set_mtime(path, SystemTime::now() + Duration::from_secs(60));
    }

    /// [`backdate`] every file below `dir`: a build tree as a later build
    /// finds it, long after it was written.
    pub fn backdate_tree(dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                backdate_tree(&path);
            } else {
                backdate(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn racy_within_the_window_later_and_in_the_future() {
        let floor = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        assert!(!racy(floor - Duration::from_secs(3), floor));
        assert!(racy(floor - RACY_WINDOW, floor), "the window is inclusive");
        assert!(racy(floor - Duration::from_millis(1), floor));
        assert!(racy(floor + Duration::from_secs(60), floor), "the future");
    }

    #[test]
    fn content_mode_is_opt_in() {
        assert!(!verify_content());
        let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
        assert!(verify_content());
        let _other = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "1");
        assert!(!verify_content());
    }

    /// The persisted hashes are pinned to the published FNV-1a 64 vectors, so
    /// a toolchain change cannot make every stored record a miss.
    #[test]
    fn content_hash_is_pinned_to_fnv1a() {
        assert_eq!(content_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(content_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(content_hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn hashes_follow_the_content() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "abc").unwrap();
        assert_eq!(file_content_hash(&path), Some(content_hash(b"abc")));
        assert_ne!(content_hash(b"abc"), content_hash(b"abd"));
        assert_eq!(file_content_hash(&temp.path().join("gone")), None);
    }

    /// A file replaced by a new one, with the mtime restored and the length
    /// kept, still changes the stamp on Unix (change time / inode). Windows is
    /// not asserted: NTFS tunnelling keeps the creation time of a quickly
    /// recreated name (see the Windows [`change_stamp`]).
    #[test]
    fn change_stamp_survives_no_timestamp_restore() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "abc").unwrap();
        let before = std::fs::metadata(&path).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "abd").unwrap();
        test_support::set_mtime(&path, before.modified().unwrap());
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(before.len(), after.len());
        assert_eq!(
            change_stamp(&before) != change_stamp(&after),
            cfg!(unix),
            "the change time moved"
        );
    }
}
