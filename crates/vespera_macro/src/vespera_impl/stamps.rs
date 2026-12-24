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
/// had when that could be trusted (`None`: unknown), its content hash, and the
/// hash of what the document and the router may read off that content
/// (`collector::document_hash`).
pub(super) type FileStamp = (Option<u64>, u64, u64);

/// The route files whose content is no longer the recorded one while nothing
/// the document may read off it changed, each with the hash of its content now.
pub(super) type EditedFiles = HashMap<String, u64>;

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
            let source = file_cache::get_file_content_source(path);
            let (hash, document, read_floor) = if let Some((content, source)) = source {
                (
                    crate::trust::content_hash(content.as_bytes()),
                    crate::collector::document_hash(&content),
                    source.map(|(_, floor)| floor),
                )
            } else {
                // No text: any other content is a change.
                let hash = crate::trust::file_content_hash(path)?;
                (hash, hash, None)
            };
            let now = file_cache::read_floor();
            let floor = read_floor.map_or(now, |floor| floor.min(now));
            Some((
                file.clone(),
                (
                    recordable_if(path, floor, |fp| fp == *fingerprint),
                    hash,
                    document,
                ),
            ))
        })
        .collect()
}

/// Whether the files of the current scan give the document the ones `recorded`
/// stamps gave it: the same set, each with its recorded fingerprint or, failing
/// that, its recorded content, or else a content that differs only in what the
/// document cannot show (the body of a handler, a comment). `None` when not,
/// else the files of the last kind.
pub(super) fn edited_files(
    scanned: &HashMap<String, u64>,
    recorded: &HashMap<String, FileStamp>,
) -> Option<EditedFiles> {
    if scanned.len() != recorded.len() {
        return None;
    }
    let by_content = crate::trust::verify_content();
    let mut edited = EditedFiles::new();
    for (file, fingerprint) in scanned {
        let (recorded, hash, document) = recorded.get(file)?;
        if !by_content && *recorded == Some(*fingerprint) {
            continue;
        }
        note_fallback();
        // One read: the text compared is the one the new hash is of.
        let bytes = std::fs::read(file).ok()?;
        let now = crate::trust::content_hash(&bytes);
        if now != *hash {
            let text = std::str::from_utf8(&bytes).ok()?;
            if crate::collector::document_hash(text) != *document {
                return None;
            }
            edited.insert(file.clone(), now);
        }
    }
    Some(edited)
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
        let unchanged = Some(EditedFiles::new());
        assert_eq!(edited_files(&scan(&path), &stamps), unchanged);
        assert_eq!(take_fallbacks(), 1, "verified by content");

        // Rewritten with the same length and its mtime restored: the stat is
        // what it was, the content is not.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, "fn b() {}").unwrap();
        set_mtime(&path, modified);
        assert_eq!(edited_files(&scan(&path), &stamps), None);

        backdate(&path);
        file_cache::bump_epoch();
        let _ = take_fallbacks();
        let trusted = file_stamps(&scan(&path));
        assert_eq!(
            trusted[&path.display().to_string()].0,
            path_fingerprint(&path)
        );
        assert_eq!(edited_files(&scan(&path), &trusted), unchanged);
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
        assert_eq!(edited_files(&scan(&path), &trusted), unchanged);
        assert_eq!(take_fallbacks(), 1);
    }

    /// An edit of a handler's body is told from one the document shows, by the
    /// text that is hashed for the new stamp; a file that is no text any more
    /// is a change.
    #[test]
    fn an_edit_the_document_cannot_show_keeps_the_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        let name = path.display().to_string();
        let write = |content: &[u8]| {
            std::fs::write(&path, content).unwrap();
            file_cache::bump_epoch();
        };
        write(b"#[route(get)]\npub async fn a() -> u8 { 1 }\n");
        let stamps = file_stamps(&scan(&path));

        let body = b"#[route(get)]\npub async fn a() -> u8 {\n    // Two.\n    2\n}\n";
        write(body);
        assert_eq!(
            edited_files(&scan(&path), &stamps),
            Some(HashMap::from([(name, crate::trust::content_hash(body))]))
        );
        write(b"#[route(get)]\npub async fn a() -> u16 { 1 }\n");
        assert_eq!(edited_files(&scan(&path), &stamps), None);
        write(b"#[route(get)]\npub async fn a() -> u8 { \"\xff\" }\n");
        assert_eq!(edited_files(&scan(&path), &stamps), None);
        // Recorded as it is: the same bytes are the same file, others are not.
        let stamps = file_stamps(&scan(&path));
        assert_eq!(
            edited_files(&scan(&path), &stamps),
            Some(EditedFiles::new())
        );
        write(b"#[route(get)]\npub async fn a() -> u8 { \"\xfe\" }\n");
        assert_eq!(edited_files(&scan(&path), &stamps), None);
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
        assert_eq!(edited_files(&HashMap::new(), &stamps), None);
        let other = HashMap::from([("other.rs".to_string(), 1)]);
        assert_eq!(edited_files(&other, &stamps), None);
        assert!(file_stamps(&other).is_empty(), "unreadable: no stamp");
    }
}
