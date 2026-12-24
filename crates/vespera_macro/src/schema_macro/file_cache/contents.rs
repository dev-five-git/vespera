//! The file content cache: one content version per path, read through the
//! per-epoch fingerprint and trusted by its metadata only outside the racy
//! window ([`crate::trust::racy`]).
//!
//! A content read at read floor `F` under a fingerprint whose mtime `M` is
//! racy for `F` (`M + 2 s >= F`) may have been rewritten to the same length
//! within the same timestamp tick, with the mtime restored: the fingerprint then
//! says nothing about the bytes. Such an entry is marked racy. Within the epoch
//! it was confirmed in it is served as before (the epoch's snapshot semantics);
//! in a later epoch, while the fingerprint still matches, the file is read
//! again and compared with the cached text. An unchanged text keeps its
//! allocation and is stamped with the new floor, so once the mtime has aged out
//! of the window the entry is trusted by metadata again. Under rustc
//! ([`super::sources_stable`]) nothing changes, so no entry is ever racy-checked.
//!
//! Paths that cannot be read as content (a directory, a non-UTF-8 file, a
//! missing file) are negative-cached per epoch, keyed by the fingerprint they
//! were refused under (`missing_file_content_epoch`).
//!
//! A relative path (the call-site file as the compiler spells it) shares the
//! text of its absolute name: one read and one allocation per file, so what is
//! derived from the text under one name serves the other too.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use super::tracked;
use super::{FILE_CACHE, FileCache, FileFingerprint, absolute_name, profile};
use super::{get_fingerprint_cached, lookup_fingerprint};

/// One cached content version: the text, the fingerprint it was read under and
/// the racy-window state of that read (see the module docs).
#[derive(Clone)]
pub(super) struct ContentEntry {
    /// The fingerprint the text was read under.
    pub(super) fingerprint: FileFingerprint,
    /// The text.
    pub(super) content: Arc<String>,
    /// The read floor of the read that produced `content` (see
    /// [`super::read_floor`]): no time later than the read itself.
    floor: SystemTime,
    /// Whether the fingerprint is racy for `floor`: then the entry is checked by
    /// content once per epoch (never under rustc).
    racy: bool,
    /// The epoch the text was last confirmed in.
    confirmed: u64,
}

/// [`get_file_content`](super::get_file_content) against an already-borrowed
/// cache: the cached text while it is trustworthy, else read (see the module
/// docs). A racy file's text is recorded as an input of the enclosing tracked
/// computation ([`tracked::attach_content`]) so the computation is checked
/// against that text, not the fingerprint alone.
pub(super) fn get_file_content_inner(cache: &mut FileCache, path: &Path) -> Option<Arc<String>> {
    let fingerprint = get_fingerprint_cached(cache, path);
    let (content, racy_input) = content_under(cache, path, fingerprint)?;
    if racy_input {
        tracked::attach_content(path, &content);
    }
    Some(content)
}

/// The text of `path`, whose fingerprint is `current_fp` in this epoch, and
/// whether that fingerprint says too little about it (see the module docs).
/// Records nothing.
fn content_under(
    cache: &mut FileCache,
    path: &Path,
    current_fp: Option<FileFingerprint>,
) -> Option<(Arc<String>, bool)> {
    let epoch = cache.epoch;
    let stable = cache.sources_stable;
    let hit = current_fp.and_then(|fp| {
        let entry = cache.file_contents.get(path)?;
        let trusted =
            entry.fingerprint == fp && (!entry.racy || stable || entry.confirmed == epoch);
        trusted.then(|| (Arc::clone(&entry.content), entry.racy && !stable))
    });
    if hit.is_some() {
        cache.content_cache_hits += 1;
        return hit;
    }

    if let Some(&(at, recorded)) = cache.missing_file_content_epoch.get(path)
        && recorded == current_fp
        && (at == epoch || stable)
    {
        return None;
    }

    if let Some(absolute) = absolute_name(cache, path) {
        let fingerprint = lookup_fingerprint(cache, &absolute);
        let content = content_under(cache, &absolute, fingerprint)?;
        if let Some(entry) = cache.file_contents.get(&absolute).cloned() {
            cache.file_contents.insert(path.to_path_buf(), entry);
        }
        return Some(content);
    }

    #[cfg(test)]
    super::READ_ATTEMPT_COUNT.with(|c| c.set(c.get() + 1));
    profile::bump(profile::Counter::Read);
    let Ok(text) = std::fs::read_to_string(path) else {
        cache
            .missing_file_content_epoch
            .insert(path.to_path_buf(), (epoch, current_fp));
        return None;
    };
    cache.file_disk_reads += 1;

    let Some(fp) = current_fp else {
        return Some((Arc::new(text), false));
    };
    cache.missing_file_content_epoch.remove(path);
    // A text unchanged since a racy read keeps its allocation: derived values
    // are keyed by it.
    let content = match cache.file_contents.get(path) {
        Some(entry) if entry.fingerprint == fp && *entry.content == text => {
            Arc::clone(&entry.content)
        }
        _ => Arc::new(text),
    };
    let floor = cache.read_floor;
    let racy = fp.racy(floor);
    cache.file_contents.insert(
        path.to_path_buf(),
        ContentEntry {
            fingerprint: fp,
            content: Arc::clone(&content),
            floor,
            racy,
            confirmed: epoch,
        },
    );
    Some((content, racy && !stable))
}

/// A text together with the read it came from: the fingerprint it was cached
/// under and the read floor (see [`get_file_content_source`]).
pub type ReadSource = (Arc<String>, Option<(FileFingerprint, SystemTime)>);

/// The content of `path` together with the read it came from: the fingerprint
/// it was cached under and the read floor, `None` when the text is not cached
/// (read directly). A caller that records a fingerprint next to this text
/// judges its racy window by that floor, the one of the read that produced the
/// text (not of the current epoch, which may be later).
pub fn get_file_content_source(path: &Path) -> Option<ReadSource> {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let content = get_file_content_inner(&mut cache, path)?;
        let source = cache
            .file_contents
            .get(path)
            .filter(|entry| Arc::ptr_eq(&entry.content, &content))
            .map(|entry| (entry.fingerprint, entry.floor));
        Some((content, source))
    })
}

#[cfg(test)]
mod tests {
    use super::super::{FILE_CACHE, bump_epoch, get_file_content, read_attempt_count};
    use crate::trust::test_support::{backdate, make_racy, set_mtime};

    /// A file whose fingerprint is racy is read again in a later epoch, so an
    /// same-length rewrite with the mtime restored is seen (it is served stale
    /// by the fingerprint alone otherwise).
    #[test]
    fn racy_content_is_reverified_in_later_epochs() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        make_racy(&path);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        bump_epoch();
        let first = get_file_content(&path).unwrap();
        assert_eq!(first.as_str(), "fn a() {}");

        std::fs::write(&path, "fn b() {}").unwrap();
        set_mtime(&path, modified);
        bump_epoch();
        assert_eq!(get_file_content(&path).unwrap().as_str(), "fn b() {}");
    }

    /// The same epoch is served from the first read, and an unchanged re-read
    /// keeps the allocation; an aged file is trusted without any further read.
    #[test]
    fn racy_entries_are_read_once_per_epoch_and_age_out() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        make_racy(&path);
        bump_epoch();
        let first = get_file_content(&path).unwrap();
        let reads = read_attempt_count();
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &get_file_content(&path).unwrap()
        ));
        assert_eq!(read_attempt_count(), reads, "same epoch: no read");

        bump_epoch();
        let again = get_file_content(&path).unwrap();
        assert_eq!(read_attempt_count(), reads + 1, "racy: one re-read");
        assert!(std::sync::Arc::ptr_eq(&first, &again), "unchanged text");

        backdate(&path);
        bump_epoch();
        let _ = get_file_content(&path);
        let reads = read_attempt_count();
        bump_epoch();
        let _ = get_file_content(&path);
        assert_eq!(read_attempt_count(), reads, "aged: trusted by metadata");
    }

    /// A directory is not readable as text: it is refused once per epoch, and
    /// read again only in a later one.
    #[test]
    fn unreadable_paths_are_negative_cached_per_epoch() {
        let temp = tempfile::TempDir::new().unwrap();
        bump_epoch();
        let reads = read_attempt_count();
        assert!(get_file_content(temp.path()).is_none());
        assert!(get_file_content(temp.path()).is_none());
        assert_eq!(read_attempt_count() - reads, 1, "refused once this epoch");
        bump_epoch();
        assert!(get_file_content(temp.path()).is_none());
        assert_eq!(read_attempt_count() - reads, 2, "a new epoch asks again");
    }

    /// A file read under an earlier read floor is judged racy by that floor,
    /// not by the current one; a directory is negative-cached per epoch.
    #[test]
    fn source_reports_the_floor_of_its_read() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("users.rs");
        std::fs::write(&path, "fn a() {}").unwrap();
        bump_epoch();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let early = modified - std::time::Duration::from_secs(10);
        FILE_CACHE.with(|cache| cache.borrow_mut().read_floor = early);
        let (_, source) = super::get_file_content_source(&path).unwrap();
        let (_, floor) = source.expect("cached");
        assert_eq!(floor, early, "the read's own floor, not the epoch's");
    }
}
