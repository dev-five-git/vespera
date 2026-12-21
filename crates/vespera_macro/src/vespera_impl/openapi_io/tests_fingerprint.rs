//! Sidecar of `openapi_io.rs`: the fingerprint a sidecar write may record
//! ([`verified_fingerprint`]).

use std::fs;

use tempfile::TempDir;

use super::*;
use crate::trust::test_support::backdate;

/// A file just written is inside the racy window: nothing is recorded, and it
/// is not read for that.
#[test]
fn a_file_just_written_records_no_fingerprint() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("spec.json");
    fs::write(&path, "{}").unwrap();
    assert_eq!(verified_fingerprint(&path, b"{}"), None);
}

/// An aged file records its metadata fingerprint while it holds the content
/// asked for, and nothing when it holds other content (a writer replaced it).
#[test]
fn an_aged_file_records_its_fingerprint_only_with_its_content() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("spec.json");
    fs::write(&path, "{}").unwrap();
    backdate(&path);
    let fingerprint = path_fingerprint(&path);
    assert!(fingerprint.is_some());
    assert_eq!(verified_fingerprint(&path, b"{}"), fingerprint);
    assert_eq!(verified_fingerprint(&path, b"{\"other\":1}"), None);
    assert_eq!(verified_fingerprint(&temp.path().join("gone"), b"{}"), None);
}

/// A writer that replaces the file between the first stat and the re-check
/// (here: an aged file given a new mtime) is never recorded under the
/// fingerprint it was stat'ed with.
#[test]
fn a_file_replaced_between_the_stat_and_the_recheck_records_nothing() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("spec.json");
    fs::write(&path, "{}").unwrap();
    backdate(&path);
    let before = path_fingerprint(&path);
    assert!(before.is_some());
    // Unchanged: the same stat, so the content decides and it is recorded.
    assert_eq!(verified_fingerprint_between(&path, b"{}", || {}), before);

    // Replaced in the window: the new stat is not the one first taken.
    let replaced = || {
        fs::write(&path, "{}").unwrap();
        crate::trust::test_support::set_mtime(
            &path,
            std::time::SystemTime::now() - std::time::Duration::from_secs(7200),
        );
    };
    assert_eq!(verified_fingerprint_between(&path, b"{}", replaced), None);
}
