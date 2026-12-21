//! Recording and checking the metadata fingerprints the build records keep
//! (the trust rules of [`crate::trust`] applied to files read with plain
//! `std::fs`: route files, sidecars, the `openapi.json` outputs).
//!
//! A record stores a fingerprint only when the file's metadata may stand in
//! for its content ([`recordable_fingerprint`]); a later expansion compares
//! with [`fingerprint_holds`] and, when that fails, with the content hash the
//! record keeps beside it. Every such fallback is counted ([`note_fallback`]):
//! a hit that needed one rewrites its record with the fingerprints it could
//! not trust before, so the next hit is `stat`-only again.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use crate::file_utils::file_fingerprint;
use crate::schema_macro::file_cache;

thread_local! {
    static FALLBACKS: Cell<usize> = const { Cell::new(0) };
}

/// Count one check that had to read a file because its recorded fingerprint
/// was unknown or no longer its own.
pub(super) fn note_fallback() {
    super::profile::bump(super::profile::Counter::ContentVerify);
    FALLBACKS.with(|count| count.set(count.get() + 1));
}

/// The fallbacks counted since the last call (an expansion takes them once it
/// knows whether its record was a hit).
pub(super) fn take_fallbacks() -> usize {
    FALLBACKS.with(Cell::take)
}

/// Cheap metadata fingerprint of the file at `path` as it is now, for a
/// comparison with a recorded one.
///
/// Delegates to the canonical [`file_fingerprint`] mixing shared with
/// route-file and macro-source fingerprinting. `None` when the file is missing
/// OR its mtime is unavailable: a mtime-less fingerprint would compare file
/// sizes alone.
pub(super) fn path_fingerprint(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    meta.modified().ok()?;
    Some(file_fingerprint(&meta))
}

/// The fingerprint a record may keep for the file at `path`: `None` (unknown,
/// the content hash decides) when it is missing, when its mtime is racy for
/// this process's reads ([`crate::trust::racy`] against
/// [`file_cache::read_floor`]) and under `VESPERA_CACHE_VERIFY=content`.
pub(super) fn recordable_fingerprint(path: &Path) -> Option<u64> {
    recordable_if(path, file_cache::read_floor(), |_| true)
}

/// `floor` is the read floor the racy window is judged by: the floor of the
/// read that produced the content the record holds (see [`file_stamps`]), never
/// a later one. `keep` admits the fingerprint only when it is the one the
/// content was read under (a file that changed since is not recorded as the
/// one that was read).
fn recordable_if(path: &Path, floor: SystemTime, keep: impl FnOnce(u64) -> bool) -> Option<u64> {
    if crate::trust::verify_content() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let fingerprint = file_fingerprint(&meta);
    (!crate::trust::racy(modified, floor) && keep(fingerprint)).then_some(fingerprint)
}

/// Whether the file at `path` still carries the fingerprint `recorded` for it
/// (never under `VESPERA_CACHE_VERIFY=content`, never for an unknown one).
pub(super) fn fingerprint_holds(path: &Path, recorded: Option<u64>) -> bool {
    recorded.is_some_and(|recorded| {
        !crate::trust::verify_content() && path_fingerprint(path) == Some(recorded)
    })
}

/// What the route cache keeps per source file: the fingerprint its metadata
/// had when that could be trusted (`None`: unknown) and its content hash.
pub(super) type FileStamp = (Option<u64>, u64);

/// The stamps of the route files of a scan (`scanned`: path → fingerprint as
/// scanned), their content read through the file cache: the text this
/// expansion parsed. A file that cannot be read has no stamp, so the cache
/// written with them is never fresh.
pub(super) fn file_stamps(scanned: &HashMap<String, u64>) -> HashMap<String, FileStamp> {
    scanned
        .iter()
        .filter_map(|(file, fingerprint)| {
            let path = Path::new(file);
            // The hash and the racy judgement describe the same read: a text
            // served from the cache was read at its own floor, which may be
            // earlier than this epoch's (the fingerprint is judged by that).
            let (hash, read_floor) = match file_cache::get_file_content_source(path) {
                Some((content, source)) => (
                    crate::trust::content_hash(content.as_bytes()),
                    source.map(|(_, floor)| floor),
                ),
                None => (crate::trust::file_content_hash(path)?, None),
            };
            let now = file_cache::read_floor();
            let floor = read_floor.map_or(now, |floor| floor.min(now));
            Some((
                file.clone(),
                (recordable_if(path, floor, |fp| fp == *fingerprint), hash),
            ))
        })
        .collect()
}

/// Whether the files of the current scan are the ones `recorded` stamps:
/// the same set, each with its recorded fingerprint or, failing that, its
/// recorded content.
pub(super) fn files_unchanged(
    scanned: &HashMap<String, u64>,
    recorded: &HashMap<String, FileStamp>,
) -> bool {
    if scanned.len() != recorded.len() {
        return false;
    }
    let content = crate::trust::verify_content();
    scanned.iter().all(|(file, fingerprint)| {
        recorded.get(file).is_some_and(|(recorded, hash)| {
            (!content && *recorded == Some(*fingerprint)) || {
                note_fallback();
                crate::trust::file_content_hash(Path::new(file)) == Some(*hash)
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::test_support::{backdate, set_mtime};

    fn scan(path: &Path) -> HashMap<String, u64> {
        HashMap::from([(path.display().to_string(), path_fingerprint(path).unwrap())])
    }

    /// A file inside the racy window is recorded without a fingerprint and
    /// verified by content; an aged one is trusted by its metadata, until
    /// `VESPERA_CACHE_VERIFY=content` asks for the content every time.
    #[test]
    fn racy_files_are_recorded_unknown_and_checked_by_content() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        crate::trust::test_support::make_racy(&path);
        file_cache::bump_epoch();
        let _ = take_fallbacks();
        assert_eq!(recordable_fingerprint(&path), None, "just written: racy");
        assert_eq!(recordable_fingerprint(&temp.path().join("gone")), None);
        let stamps = file_stamps(&scan(&path));
        assert_eq!(stamps[&path.display().to_string()].0, None);
        assert!(files_unchanged(&scan(&path), &stamps));
        assert_eq!(take_fallbacks(), 1, "verified by content");

        // Rewritten with the same length and its mtime restored: the stat is
        // what it was, the content is not.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, "fn b() {}").unwrap();
        set_mtime(&path, modified);
        assert!(!files_unchanged(&scan(&path), &stamps));

        backdate(&path);
        file_cache::bump_epoch();
        let _ = take_fallbacks();
        let trusted = file_stamps(&scan(&path));
        assert_eq!(
            trusted[&path.display().to_string()].0,
            path_fingerprint(&path)
        );
        assert!(files_unchanged(&scan(&path), &trusted));
        assert_eq!(take_fallbacks(), 0, "stat only");
        assert!(fingerprint_holds(&path, path_fingerprint(&path)));
        assert!(!fingerprint_holds(&path, None));
        let now = file_cache::read_floor();
        assert_eq!(
            recordable_if(&path, now, |fingerprint| fingerprint == 7),
            None,
            "not the one that was read"
        );

        let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
        assert!(!fingerprint_holds(&path, path_fingerprint(&path)));
        assert_eq!(recordable_fingerprint(&path), None);
        assert!(files_unchanged(&scan(&path), &trusted));
        assert_eq!(take_fallbacks(), 1);
    }

    /// Another file set, a file without a stamp and an unreadable file are
    /// never unchanged.
    #[test]
    fn another_file_set_is_a_change() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        file_cache::bump_epoch();
        let stamps = file_stamps(&scan(&path));
        assert!(!files_unchanged(&HashMap::new(), &stamps));
        let other = HashMap::from([("other.rs".to_string(), 1)]);
        assert!(!files_unchanged(&other, &stamps));
        assert!(file_stamps(&other).is_empty(), "unreadable: no stamp");
    }
}
