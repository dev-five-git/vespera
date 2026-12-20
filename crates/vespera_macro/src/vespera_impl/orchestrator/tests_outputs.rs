//! A warm `vespera!` cache hit trusts the recorded metadata fingerprints of its
//! `openapi.json` outputs: intact outputs (and the pretty sidecar they would be
//! restored from) are not read, while a deleted or edited output is rewritten.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::router_codegen::InfoArgs;

/// A one-route app writing `openapi.json` into its own temp manifest dir.
fn app(dir: &TempDir) -> (ProcessedVesperaInput, PathBuf) {
    fs::write(
        dir.path().join("users.rs"),
        "pub async fn list_users() -> String { \"users\".to_string() }\n",
    )
    .unwrap();
    let openapi = dir.path().join("openapi.json");
    let processed = ProcessedVesperaInput {
        folder_name: dir.path().to_string_lossy().to_string(),
        openapi_file_names: vec![openapi.to_string_lossy().to_string()],
        title: Some("Outputs".to_string()),
        version: Some("1.0.0".to_string()),
        info: InfoArgs::default(),
        ..ProcessedVesperaInput::default()
    };
    (processed, openapi)
}

fn expand(processed: &ProcessedVesperaInput) {
    process_vespera_macro(processed, &HashMap::new(), &[], Span::call_site())
        .expect("vespera! expands");
}

/// The route cache file, marked so that a miss (which rewrites it) is told apart
/// from a hit (which leaves it untouched).
fn mark_cache(manifest: &Path) -> PathBuf {
    let dir = crate::vespera_impl::path_utils::find_target_dir(manifest).join("vespera");
    let cache = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "cache"))
        .expect("the first expansion writes a route cache");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    json["hit_probe"] = serde_json::Value::Bool(true);
    fs::write(&cache, json.to_string()).unwrap();
    cache
}

fn pretty_sidecars(manifest: &Path) -> Vec<PathBuf> {
    let dir = crate::vespera_impl::path_utils::find_target_dir(manifest).join("vespera");
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("openapi_pretty-"))
        })
        .collect()
}

#[test]
fn intact_outputs_are_not_read_on_a_hit() {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, openapi) = app(&dir);
    expand(&processed);
    let written = fs::read_to_string(&openapi).unwrap();
    let cache = mark_cache(dir.path());
    // Without the pretty sidecar a hit that read it would fall back to a miss.
    for sidecar in pretty_sidecars(dir.path()) {
        fs::remove_file(sidecar).unwrap();
    }
    expand(&processed);
    assert!(
        fs::read_to_string(&cache).unwrap().contains("hit_probe"),
        "intact outputs keep the hit without the pretty sidecar"
    );
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
}

#[rstest::rstest]
#[case::deleted(None)]
#[case::edited(Some("{\"edited\": true}"))]
fn a_deleted_or_edited_output_is_rewritten_on_a_hit(#[case] replacement: Option<&str>) {
    let dir = TempDir::new().unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let (processed, openapi) = app(&dir);
    expand(&processed);
    let written = fs::read_to_string(&openapi).unwrap();
    let cache = mark_cache(dir.path());
    match replacement {
        None => fs::remove_file(&openapi).unwrap(),
        Some(text) => fs::write(&openapi, text).unwrap(),
    }
    expand(&processed);
    assert!(
        fs::read_to_string(&cache).unwrap().contains("hit_probe"),
        "the output is restored from the cache, not regenerated"
    );
    assert_eq!(fs::read_to_string(&openapi).unwrap(), written);
}
