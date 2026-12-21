//! Sidecar of `tests.rs`: the per-file scan-marker record (`marks`).

use super::tests::crate_with;
use super::*;

/// The record is written by a scan of a crate without markers, and an edit that
/// adds a marker is seen on the next scan: the file is re-read because its
/// content hash no longer matches the recorded one (a rewrite right after the
/// first scan is racy, so the content decides).
#[test]
fn an_edit_that_adds_a_marker_is_seen_by_the_recorded_scan() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    assert!(marks::record_path(&src).exists(), "the scan is recorded");

    std::fs::write(
        src.join("lib.rs"),
        "#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert!(has_scan_marker(&src));
}

/// A recorded file whose content is unchanged keeps its verdict: a second scan
/// of an aged, unmarked crate still answers no.
#[test]
fn an_unchanged_aged_file_keeps_its_recorded_verdict() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    crate::trust::test_support::backdate_tree(&src);
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    assert!(marks::record_path(&src).exists());
}

/// A listed file that cannot be read has no content hash and is skipped: the
/// scan goes on past it and still finds a marker in a later file. The list is
/// taken before the file goes, so the scan meets it listed but missing.
#[test]
fn an_unreadable_listed_file_is_skipped_and_the_scan_continues() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    std::fs::write(src.join("gone.rs"), "pub fn gone() {}\n").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        crate::schema_macro::file_cache::list_rs_files(&src).len(),
        2
    );
    std::fs::remove_file(src.join("gone.rs")).unwrap();
    assert!(!has_scan_marker(&src));

    std::fs::write(
        src.join("tick.rs"),
        "#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert!(has_scan_marker(&src));
}

/// A record path without a parent directory is not written, and nothing fails.
#[test]
fn a_record_without_a_parent_directory_is_not_written() {
    marks::write_record(Path::new(""), 1, &HashMap::new());
}

/// The record is written to its path and reads back: a second scan with the
/// same unchanged files answers from it (the record is the one written).
#[test]
fn the_record_is_written_and_reads_back() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    let path = marks::record_path(&src);
    assert!(!path.exists());
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("lib.rs"), "{written}");
    let record: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(record["format"], 1);
    // Read back: the recorded entry is what a second scan returns.
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
}
