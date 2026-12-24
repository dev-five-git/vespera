//! The read-only file substrate a parallel `vespera!` worker inherits.
//!
//! [`super::FILE_CACHE`] is thread-local (the `syn` values built from it are
//! not `Send`), so a worker spawned by `vespera!` started cold: it re-statted,
//! re-read and re-listed every file its caller had already read in the same
//! invocation, and each worker held its own copy of every file it touched.
//! [`snapshot`] takes the caller's plain, `Send` data — fingerprints, file
//! contents (`Arc<String>`, shared, not copied), directory listings, known
//! missing files and the manifest dir — and [`install`] seeds a worker with
//! it.
//!
//! **Validity.** Only what the caller validated in its CURRENT epoch is taken
//! (everything, when [`super::sources_stable`]), and the worker runs in that
//! same epoch: the workers are scoped threads joined before the caller's
//! macro invocation returns, so the snapshot is exactly what the caller would
//! read itself for the rest of the epoch. A worker never bumps the epoch, so
//! nothing installed is ever revalidated against a later state.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{ContentEntry, DirEntry, FILE_CACHE, FileFingerprint};
use crate::schema_macro::crate_layout::{CrateLayout, crate_layout, install_layout};

/// The caller's current-epoch file data, for [`install`] (see the module
/// docs).
pub struct Snapshot {
    epoch: u64,
    sources_stable: bool,
    read_floor: std::time::SystemTime,
    manifest_dir: Option<String>,
    current_dir: Arc<Path>,
    fingerprints: Vec<(PathBuf, Option<FileFingerprint>)>,
    contents: Vec<(PathBuf, ContentEntry)>,
    missing: Vec<(PathBuf, Option<FileFingerprint>)>,
    lists: Vec<(PathBuf, u64, Arc<[PathBuf]>)>,
    /// The canonical forms asked this epoch (`derived::canonical_snapshot`).
    canonical: Vec<(PathBuf, Option<PathBuf>)>,
    /// The layout the caller's call site resolves `crate::` paths in.
    layout: Option<CrateLayout>,
}

/// Snapshot this thread's file data validated in the current epoch.
pub fn snapshot() -> Arc<Snapshot> {
    let canonical = super::derived::canonical_snapshot();
    let layout = crate_layout();
    let current_dir = super::current_dir();
    FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        let (epoch, stable) = (cache.epoch, cache.sources_stable);
        let fresh = |at: u64| at == epoch || stable;
        let fingerprints: Vec<(PathBuf, Option<FileFingerprint>)> = cache
            .mtime_epoch_cache
            .iter()
            .filter(|(_, (at, _))| fresh(*at))
            .map(|(path, (_, fingerprint))| (path.clone(), *fingerprint))
            .collect();
        // A content is current when its fingerprint is this epoch's.
        let contents = cache
            .file_contents
            .iter()
            .filter(|(path, entry)| {
                cache
                    .mtime_epoch_cache
                    .get(*path)
                    .is_some_and(|(at, current)| fresh(*at) && *current == Some(entry.fingerprint))
            })
            .map(|(path, entry)| (path.clone(), entry.clone()))
            .collect();
        let missing = cache
            .missing_file_content_epoch
            .iter()
            .filter(|(_, (at, _))| fresh(*at))
            .map(|(path, (_, fingerprint))| (path.clone(), *fingerprint))
            .collect();
        let lists = cache
            .file_lists
            .iter()
            .filter(|(_, entry)| fresh(entry.last_epoch_validated))
            .map(|(dir, entry)| (dir.clone(), entry.fingerprint, Arc::clone(&entry.files)))
            .collect();
        let manifest_dir = cache
            .manifest_dir
            .clone()
            .filter(|_| cache.manifest_dir_epoch == epoch);
        Arc::new(Snapshot {
            epoch,
            sources_stable: stable,
            read_floor: cache.read_floor,
            manifest_dir,
            current_dir,
            fingerprints,
            contents,
            missing,
            lists,
            canonical,
            layout,
        })
    })
}

/// Seed this (worker) thread's file cache with `snapshot`, in its epoch.
pub fn install(snapshot: &Snapshot) {
    super::derived::install_canonical(snapshot.epoch, &snapshot.canonical);
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let epoch = snapshot.epoch;
        cache.epoch = epoch;
        cache.sources_stable = snapshot.sources_stable;
        cache.read_floor = snapshot.read_floor;
        if let Some(dir) = &snapshot.manifest_dir {
            cache.manifest_dir = Some(dir.clone());
            cache.manifest_dir_epoch = epoch;
        }
        cache.current_dir = Some((epoch, Arc::clone(&snapshot.current_dir)));
        for (path, fingerprint) in &snapshot.fingerprints {
            cache
                .mtime_epoch_cache
                .insert(path.clone(), (epoch, *fingerprint));
        }
        // Entries keep their own confirmation epoch: the worker runs in the
        // caller's epoch, so a racy one is re-read here exactly when it would
        // be on the caller.
        for (path, entry) in &snapshot.contents {
            cache.file_contents.insert(path.clone(), entry.clone());
        }
        for (path, fingerprint) in &snapshot.missing {
            cache
                .missing_file_content_epoch
                .insert(path.clone(), (epoch, *fingerprint));
        }
        for (dir, fingerprint, files) in &snapshot.lists {
            cache.file_lists.insert(
                dir.clone(),
                DirEntry {
                    fingerprint: *fingerprint,
                    last_epoch_validated: epoch,
                    files: Arc::clone(files),
                },
            );
        }
    });
    // Of the epoch installed above, for the call site the worker was given.
    install_layout(snapshot.epoch, snapshot.layout.clone());
}

#[cfg(test)]
mod tests {
    use super::super::{
        bump_epoch, get_file_content, get_manifest_dir, list_rs_files, metadata_call_count,
        read_attempt_count,
    };
    use super::*;

    /// A worker seeded with its caller's snapshot reads, stats and lists
    /// nothing its caller already did this epoch, and shares the content
    /// allocation; a file the caller did not read is still read.
    #[test]
    fn a_seeded_worker_reuses_the_callers_reads() {
        let temp = tempfile::TempDir::new().unwrap();
        let read = temp.path().join("read.rs");
        let unread = temp.path().join("unread.rs");
        let missing = temp.path().join("missing.rs");
        std::fs::write(&read, "pub struct A;").unwrap();
        std::fs::write(&unread, "pub struct B;").unwrap();
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
        bump_epoch();
        let content = get_file_content(&read).unwrap();
        assert!(get_file_content(&missing).is_none());
        let listed = list_rs_files(temp.path());
        let canonical = super::super::canonicalize_cached(&missing);
        let floor = super::super::read_floor();
        assert!(get_manifest_dir().is_some());
        let snapshot = snapshot();
        let test_env = crate::env_access::test_env::snapshot();

        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    crate::env_access::test_env::install(test_env);
                    install(&snapshot);
                    let shared = get_file_content(&read).unwrap();
                    assert!(Arc::ptr_eq(&shared, &content));
                    assert!(get_file_content(&missing).is_none());
                    assert!(Arc::ptr_eq(&list_rs_files(temp.path()), &listed));
                    assert_eq!(get_manifest_dir().as_deref(), temp.path().to_str());
                    assert_eq!(super::super::read_floor(), floor);
                    std::fs::write(&missing, "").unwrap();
                    // Served from the snapshot: the file system is not asked.
                    assert_eq!(super::super::canonicalize_cached(&missing), canonical);
                    std::fs::remove_file(&missing).unwrap();
                    assert_eq!((metadata_call_count(), read_attempt_count()), (0, 0));
                    assert!(get_file_content(&unread).is_some());
                    // Listing it read no fingerprint: the stat and the read are new.
                    assert_eq!((metadata_call_count(), read_attempt_count()), (1, 1));
                })
                .join()
                .unwrap();
        });
    }

    /// Data validated in an earlier epoch (and not stable) stays behind.
    #[test]
    fn stale_epoch_data_is_not_shared() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("a.rs");
        std::fs::write(&path, "x").unwrap();
        bump_epoch();
        assert!(get_file_content(&path).is_some());
        assert!(get_file_content(&temp.path().join("gone.rs")).is_none());
        bump_epoch();
        let snapshot = snapshot();
        assert!(!snapshot.fingerprints.iter().any(|(p, _)| *p == path));
        assert!(!snapshot.contents.iter().any(|(p, _)| *p == path));
        // The absent file was recorded in the first epoch: it must not be shared.
        let gone_path = temp.path().join("gone.rs");
        assert!(!snapshot.missing.iter().any(|(p, _)| *p == gone_path));
    }
}
