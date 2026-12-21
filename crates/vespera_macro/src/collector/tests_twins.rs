//! Collector tests for twin `mod` declarations that load one route folder file
//! under more than one name (round-37 MR0-M1).

use std::fs;

use tempfile::TempDir;

use super::*;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) {
    let file_path = dir.path().join(filename);
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent).expect("Failed to create parent directory");
    }
    fs::write(&file_path, content).expect("Failed to write temp file");
}

/// A route-free helper loaded by two ungated `mod` declarations (`pub mod
/// shared;` beside a `#[path]` alias) is no conflict: the folder still
/// collects, and the route beside it keeps its call path (round-37 MR0-M1).
#[test]
fn ungated_twin_helper_file_does_not_fail_collection() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "pub mod shared;\n#[path = \"shared.rs\"]\npub mod shared_alias;\npub mod users;\n",
    );
    create_temp_file(&temp_dir, "shared.rs", "pub fn helper() {}\n");
    create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[]).unwrap();

    let modules: Vec<&str> = metadata
        .routes
        .iter()
        .map(|route| route.module_path.as_str())
        .collect();
    assert_eq!(modules, ["routes::users"]);
}

/// The same helper pair declared with the alias first: the ungated twins keep
/// the first declared name, so the alias (declared first) is the call path
/// (round-37 MR0-M1).
#[test]
fn ungated_twin_helper_file_keeps_the_first_declared_name() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "#[path = \"shared.rs\"]\npub mod shared_alias;\npub mod shared;\n",
    );
    create_temp_file(
        &temp_dir,
        "shared.rs",
        "#[route(get)] pub async fn list() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[]).unwrap();

    let modules: Vec<&str> = metadata
        .routes
        .iter()
        .map(|route| route.module_path.as_str())
        .collect();
    assert_eq!(modules, ["routes::shared_alias"]);
}

/// A feature-gated fn is no production twin of a stored `#[cfg(test)]` route
/// when it is the sole candidate: this build may not compile it, so the
/// document must not list a route the plain build does not have (round-85
/// MR0-L1).
#[test]
fn feature_gated_sole_candidate_is_not_the_production_twin() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = temp_dir.path().join("ping.rs");
    fs::write(
        &file,
        "#[cfg(test)]\n\
         #[route(get, path = \"/x\")]\n\
         pub async fn ping() {}\n\
         #[cfg(feature = \"extra\")]\n\
         #[route(get, path = \"/x\")]\n\
         pub async fn ping() {}\n",
    )
    .expect("Failed to write temp file");
    crate::schema_macro::file_cache::bump_epoch();
    let stored = StoredRouteInfo {
        fn_name: "ping".to_string(),
        method: Some("get".to_string()),
        file_path: Some(file.display().to_string()),
        own_test_only: true,
        ..Default::default()
    };

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap();

    assert!(metadata.documented_twins.is_empty());
}

/// The `fn_sig_str` a stored route of `src`'s fn carries: what `production_route`
/// compares a candidate's signature against.
fn stored_sig(src: &str, file: &std::path::Path) -> String {
    let item: syn::ItemFn = syn::parse_str(src).expect("parse fn");
    let sig = crate::route_impl::stored_signature(&item.sig, Some(file));
    quote::quote!(#sig).to_string()
}

/// `ping.rs`: a `#[cfg(test)]` route and a feature-gated production route of
/// the same name, method and signature. The stored entries are the test twin,
/// plus the compiled production twin when `compiled_production` holds.
fn same_signature_feature_twin(compiled_production: bool) -> CollectedMetadata {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = temp_dir.path().join("ping.rs");
    fs::write(
        &file,
        "#[cfg(test)]\n\
         #[route(get, path = \"/x\")]\n\
         pub async fn ping() {}\n\
         #[cfg(feature = \"extra\")]\n\
         #[route(get, path = \"/x\")]\n\
         pub async fn ping() {}\n",
    )
    .expect("Failed to write temp file");
    crate::schema_macro::file_cache::bump_epoch();
    let sig = stored_sig("pub async fn ping() {}", &file);
    let stored = |own_test_only: bool| StoredRouteInfo {
        fn_name: "ping".to_string(),
        method: Some("get".to_string()),
        file_path: Some(file.display().to_string()),
        fn_sig_str: sig.clone(),
        own_test_only,
        ..Default::default()
    };
    let mut storage = vec![stored(true)];
    if compiled_production {
        storage.push(stored(false));
    }

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &storage).unwrap();
    metadata
}

/// The feature-gated production twin with the stored test twin's exact
/// signature is not in this build (feature off), and nothing compiled it: the
/// document must not list it (round-86 MR1-M1). The exact-match branch needs
/// the same refusal the sole-candidate branch has.
#[test]
fn same_signature_feature_twin_without_compiled_twin_is_not_documented() {
    let metadata = same_signature_feature_twin(false);

    assert!(metadata.documented_twins.is_empty());
}

/// With the production twin compiled and stored too (feature on, which the
/// compiler arguments say), the exact twin is documented in place of the
/// test-only route.
#[test]
fn same_signature_feature_twin_with_compiled_twin_is_documented() {
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--cfg\nfeature=\"extra\"",
    );
    let metadata = same_signature_feature_twin(true);

    assert_eq!(metadata.documented_twins.len(), 1);
    assert_eq!(metadata.documented_twins[0].function_name, "ping");
}

/// Where the feature set is unknown (rust-analyzer, no rustc arguments) the
/// gate cannot be decided, so the file is walked like one `#[route]` never
/// registered: the stored production twin documents nothing the walk does not.
#[test]
fn same_signature_feature_twin_is_undecided_without_a_feature_set() {
    let metadata = same_signature_feature_twin(true);

    assert!(metadata.documented_twins.is_empty());
    assert!(metadata.routes.is_empty());
    let gates: Vec<&[String]> = metadata
        .cfg_routes
        .iter()
        .map(|route| route.cfg.as_slice())
        .collect();
    assert_eq!(
        gates,
        [
            &["test".to_string()][..],
            &["feature = \"extra\"".to_string()][..]
        ]
    );
}
