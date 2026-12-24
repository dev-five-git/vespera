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

/// What `has_scan_marker` answers for each of `dirs` in a later rustc process
/// (a thread of its own has read nothing), and how many files it reads for it.
fn later_scan(dirs: &[&Path]) -> (Vec<bool>, usize) {
    let scan = || {
        crate::schema_macro::file_cache::bump_epoch();
        let found = dirs.iter().map(|dir| has_scan_marker(dir)).collect();
        (found, crate::schema_macro::file_cache::read_attempt_count())
    };
    std::thread::scope(|scope| scope.spawn(scan).join().unwrap())
}

/// A crate whose jobs `vespera!` finds by the scan is recorded like one without
/// any: its next scan reads none of the files before the marked one.
#[test]
fn a_scan_that_finds_a_marker_is_recorded() {
    let krate = crate_with(&[
        ("a.rs", "pub fn a() {}\n"),
        ("b.rs", "pub fn b() {}\n"),
        (
            "jobs.rs",
            "#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
        ),
        ("later.rs", "pub fn later() {}\n"),
    ]);
    let src = krate.path().join("src");
    crate::trust::test_support::backdate_tree(&src);
    assert_eq!(later_scan(&[&src]), (vec![true], 3));
    assert_eq!(later_scan(&[&src]), (vec![true], 0));
    // Without its marker the scan goes on past it.
    std::fs::write(src.join("jobs.rs"), "pub async fn tick() {}\n").unwrap();
    assert_eq!(later_scan(&[&src]), (vec![false], 2));
}

/// The directory of a call site outside `src/` is scanned after `src/` into the
/// same record: neither scan drops what the other one recorded.
#[test]
fn two_directories_share_the_record() {
    let krate = crate_with(&[("lib.rs", "pub fn a() {}\n")]);
    let src = krate.path().join("src");
    let tests = krate.path().join("tests");
    std::fs::create_dir(&tests).unwrap();
    std::fs::write(tests.join("api.rs"), "fn b() {}\n").unwrap();
    crate::trust::test_support::backdate_tree(krate.path());
    assert_eq!(later_scan(&[&src, &tests]), (vec![false, false], 2));
    assert_eq!(later_scan(&[&src, &tests]), (vec![false, false], 0));
    // What is gone leaves the record.
    std::fs::remove_dir_all(&tests).unwrap();
    assert_eq!(later_scan(&[&src]), (vec![false], 0));
    let record = std::fs::read_to_string(marks::record_path(&src)).unwrap();
    assert!(
        record.contains("lib.rs") && !record.contains("api.rs"),
        "{record}"
    );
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

/// Rewrites the recorded entries of `src`'s marks record through `edit`, the way
/// a record from an older scan (or a damaged one) would read.
fn edit_record(src: &Path, edit: impl Fn(&mut serde_json::Value)) {
    let path = marks::record_path(src);
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for mark in record["entries"].as_object_mut().unwrap().values_mut() {
        edit(mark);
    }
    std::fs::write(&path, record.to_string()).unwrap();
}

/// A stored entry whose fingerprint is unknown (`parts` null) is verified by its
/// content hash, not trusted: the unchanged file keeps its verdict, and the scan
/// records the fingerprint again.
#[test]
fn a_stored_entry_without_a_fingerprint_is_verified_by_content() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    crate::trust::test_support::backdate_tree(&src);
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    edit_record(&src, |mark| mark[0] = serde_json::Value::Null);

    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(marks::record_path(&src)).unwrap()).unwrap();
    let mark = record["entries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert!(!mark[0].is_null(), "the fingerprint is recorded again");
    assert_eq!(mark[2], false);
}

/// A stored entry whose fingerprint no longer matches the file (the file was
/// edited) is verified by its content: the new content is read, its verdict is
/// computed and recorded in place of the old one.
#[test]
fn an_edited_file_is_read_and_its_verdict_recorded() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    crate::trust::test_support::backdate_tree(&src);
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    let before = std::fs::read_to_string(marks::record_path(&src)).unwrap();

    std::fs::write(src.join("lib.rs"), "pub fn create_app() { let _ = 1; }\n").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src), "an edit without a marker");
    let after = std::fs::read_to_string(marks::record_path(&src)).unwrap();
    assert_ne!(before, after, "the new verdict and hash are recorded");
    let record: serde_json::Value = serde_json::from_str(&after).unwrap();
    let mark = record["entries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(mark[2], false);
}

/// A stored entry whose fingerprint matches the file is trusted: its recorded
/// verdict is returned without reading the file, which here has no marker.
#[test]
fn a_trusted_record_answers_without_reading_the_file() {
    let krate = crate_with(&[("lib.rs", "pub fn create_app() {}\n")]);
    let src = krate.path().join("src");
    crate::trust::test_support::backdate_tree(&src);
    crate::schema_macro::file_cache::bump_epoch();
    assert!(!has_scan_marker(&src));
    edit_record(&src, |mark| mark[2] = serde_json::Value::Bool(true));

    crate::schema_macro::file_cache::bump_epoch();
    assert!(has_scan_marker(&src), "the recorded verdict stands");
}
