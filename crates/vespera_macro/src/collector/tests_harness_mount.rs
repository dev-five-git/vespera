//! A test harness fn beside a `#[route]` is never mounted (R49-MR1-M1): `#[route]`
//! refuses it, and under `--test` `#[tokio::test]` leaves a sync wrapper that axum
//! rejects, while a non-test build drops it altogether.

use std::fs;

use tempfile::TempDir;

use super::*;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) {
    fs::write(dir.path().join(filename), content).expect("Failed to write temp file");
}

/// The slow path (no storage) skips a harness route and keeps the production
/// route beside it, in every build.
#[test]
fn slow_path_never_mounts_a_test_harness_route() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(&temp_dir, "mod.rs", "pub mod probe;\npub mod users;\n");
    create_temp_file(
        &temp_dir,
        "probe.rs",
        "#[route(get)] #[tokio::test] pub async fn probe() {}\n#[tokio::test] #[route(get)] pub async fn outer() {}\n",
    );
    create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[]).unwrap();

    let names: Vec<&str> = metadata
        .routes
        .iter()
        .map(|route| route.function_name.as_str())
        .collect();
    assert_eq!(names, ["list"]);
    assert!(
        metadata.cfg_routes.is_empty(),
        "{:?}",
        metadata.cfg_routes.len()
    );
}
