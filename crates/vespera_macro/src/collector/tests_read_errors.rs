//! The collector's load errors name the file and tell an unreadable file from a
//! file that does not parse.

use std::{fs, path::PathBuf};

use tempfile::TempDir;

use super::*;

/// A route file that is a directory on disk cannot be read: the error says so
/// (with the I/O error), not that its syntax is wrong.
#[test]
fn unreadable_route_file_is_reported_as_unreadable() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    fs::create_dir(temp_dir.path().join("users.rs")).unwrap();
    let files: Vec<PathBuf> = vec![temp_dir.path().join("users.rs")];

    let error = collect_metadata_from_files(
        files.iter().map(PathBuf::as_path),
        temp_dir.path(),
        "routes",
        &[],
    )
    .expect_err("an unreadable route file must be rejected")
    .to_string();

    assert!(error.contains("cannot read '"), "{error}");
    assert!(error.contains("users.rs': "), "{error}");
    assert!(!error.contains("Fix the Rust syntax"), "{error}");
}

/// A route file that reads but does not parse keeps the syntax hint and gets
/// syn's error text.
#[test]
fn unparsable_route_file_is_reported_with_the_syntax_error() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    fs::write(temp_dir.path().join("users.rs"), "pub async fn list( {\n").unwrap();
    let files: Vec<PathBuf> = vec![temp_dir.path().join("users.rs")];

    let error = collect_metadata_from_files(
        files.iter().map(PathBuf::as_path),
        temp_dir.path(),
        "routes",
        &[],
    )
    .expect_err("an unparsable route file must be rejected")
    .to_string();

    assert!(error.contains("cannot parse '"), "{error}");
    assert!(error.contains("users.rs'"), "{error}");
    assert!(error.contains("Fix the Rust syntax errors"), "{error}");
    assert!(!error.contains("cannot read"), "{error}");
}
