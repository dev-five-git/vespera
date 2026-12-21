//! A route file with a stored `#[route]` entry and a production `#[cfg(..)]`
//! gate (its module chain or a handler's own `cfg`) takes the slow path, so a
//! cache hit reads the same `cfg_routes` as a cache miss and documents nothing
//! the miss does not.

use std::fmt::Write as _;
use std::{fs, path::Path};

use tempfile::TempDir;

use super::*;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) -> std::path::PathBuf {
    let file_path = dir.path().join(filename);
    fs::write(&file_path, content).expect("Failed to write temp file");
    file_path
}

fn stored(file: &Path, fn_name: &str, method: &str) -> crate::route_impl::StoredRouteInfo {
    crate::route_impl::StoredRouteInfo {
        fn_name: fn_name.to_string(),
        method: Some(method.to_string()),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    }
}

/// One folder with a cfg-gated module (`admin`) and a file whose second
/// handler carries its own gate (`create`): with storage for every handler,
/// the fast-path reading equals the walked one, and no gated handler is in
/// `routes`.
#[test]
fn stored_gated_route_files_match_the_walked_slow_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "pub mod users;\n#[cfg(feature = \"admin\")]\npub mod admin;\n",
    );
    let users = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n#[cfg(feature = \"beta\")]\n#[route(post)] pub async fn create() {}\n",
    );
    let admin = create_temp_file(
        &temp_dir,
        "admin.rs",
        "#[route(get)] pub async fn panel() {}\n",
    );

    crate::schema_macro::file_cache::bump_epoch();
    let (walked, _) = collect_metadata(temp_dir.path(), "routes", &[])
        .expect("the walked slow path collects the folder");

    crate::schema_macro::file_cache::bump_epoch();
    let storage = [
        stored(&users, "list", "get"),
        stored(&users, "create", "post"),
        stored(&admin, "panel", "get"),
    ];
    let (cached, _) = collect_metadata(temp_dir.path(), "routes", &storage)
        .expect("the stored fast path collects the folder");

    assert_eq!(cached.cfg_routes, walked.cfg_routes);
    let keys =
        |routes: &[crate::metadata::RouteMetadata]| -> Vec<(String, String, String, String)> {
            routes
                .iter()
                .map(|route| {
                    (
                        route.method.clone(),
                        route.path.clone(),
                        route.module_path.clone(),
                        route.function_name.clone(),
                    )
                })
                .collect()
        };
    assert_eq!(keys(&cached.routes), keys(&walked.routes));

    let documented: Vec<&str> = cached
        .routes
        .iter()
        .map(|route| route.function_name.as_str())
        .collect();
    assert_eq!(documented, ["list"]);

    let mounted: Vec<(&str, &[String])> = cached
        .cfg_routes
        .iter()
        .map(|route| (route.function_name.as_str(), route.cfg.as_slice()))
        .collect();
    assert_eq!(
        mounted,
        [
            ("panel", &["feature = \"admin\"".to_string()][..]),
            ("create", &["feature = \"beta\"".to_string()][..]),
        ]
    );
}

/// What one collection documents, mounts under a gate and calls, in order.
type Collected = (
    Vec<(String, String, String)>,
    Vec<(String, Vec<String>)>,
    Vec<String>,
);

fn collected(dir: &TempDir, storage: &[crate::route_impl::StoredRouteInfo]) -> Collected {
    crate::schema_macro::file_cache::bump_epoch();
    let (metadata, _) =
        collect_metadata(dir.path(), "routes", storage).expect("the folder collects");
    (
        metadata
            .routes
            .iter()
            .map(|route| {
                (
                    route.method.clone(),
                    route.path.clone(),
                    route.function_name.clone(),
                )
            })
            .collect(),
        metadata
            .cfg_routes
            .iter()
            .map(|route| (route.function_name.clone(), route.cfg.clone()))
            .collect(),
        metadata
            .routes
            .iter()
            .map(|route| route.module_path.clone())
            .collect(),
    )
}

/// rustc's arguments with `features` enabled: the feature set `cfg_eval` reads.
fn rustc_with(features: &[&str]) -> crate::env_access::test_env::EnvGuard {
    let mut args = String::from("rustc\n--crate-name\napp");
    for feature in features {
        let _ = write!(args, "\n--cfg\nfeature=\"{feature}\"");
    }
    crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args)
}

/// Inside rustc the feature set is known, so a gate on an enabled feature is
/// no gate: the module and the handler behind one are documented and mounted
/// like ungated ones, with stored entries (`#[route]` ran before `vespera!`)
/// and without (it ran after). A disabled feature's handler is compiled out:
/// mounted under its gate, never documented, on both paths.
#[test]
fn an_enabled_feature_gate_documents_the_route_on_both_paths() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "pub mod users;\n#[cfg(feature = \"admin\")]\npub mod admin;\n",
    );
    let users = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n\
         #[cfg(feature = \"beta\")]\n#[route(post)] pub async fn create() {}\n\
         #[cfg(feature = \"off\")]\n#[route(put)] pub async fn replace() {}\n",
    );
    let admin = create_temp_file(
        &temp_dir,
        "admin.rs",
        "#[route(get)] pub async fn panel() {}\n",
    );
    let _args = rustc_with(&["admin", "beta"]);

    let walked = collected(&temp_dir, &[]);
    // What the build registers: every handler but the compiled-out `replace`.
    let stored = collected(
        &temp_dir,
        &[
            stored(&users, "list", "get"),
            stored(&users, "create", "post"),
            stored(&admin, "panel", "get"),
        ],
    );

    assert_eq!(stored, walked);
    let documented: Vec<&str> = walked.0.iter().map(|route| route.2.as_str()).collect();
    assert_eq!(documented, ["panel", "list", "create"]);
    assert_eq!(
        walked.1,
        [("replace".to_string(), vec!["feature = \"off\"".to_string()])]
    );
}

/// Feature twins of one handler name: the build compiles exactly one. With the
/// feature set known the compiled twin is documented and the other is mounted
/// under its (false) gate, whichever path collects the file; the twin a stored
/// entry names is never documented on its own account.
#[rstest::rstest]
#[case::feature_on(&["fast"], "get", "post")]
#[case::feature_off(&[], "post", "get")]
fn feature_twins_document_the_compiled_twin_on_both_paths(
    #[case] features: &[&str],
    #[case] compiled: &str,
    #[case] dropped: &str,
) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "sync.rs",
        "#[cfg(feature = \"fast\")]\n#[route(get)] pub async fn run() {}\n\
         #[cfg(not(feature = \"fast\"))]\n#[route(post)] pub async fn run() {}\n",
    );
    let _args = rustc_with(features);

    let walked = collected(&temp_dir, &[]);
    let stored = collected(&temp_dir, &[stored(&file, "run", compiled)]);

    assert_eq!(stored, walked);
    assert_eq!(
        walked.0,
        [(compiled.to_string(), "/sync".to_string(), "run".to_string())]
    );
    assert_eq!(walked.1.len(), 1, "the other twin stays behind its gate");
    let gate = &walked.1[0].1[0];
    assert_eq!(
        gate.contains("not"),
        dropped == "post",
        "the gate of the `{dropped}` twin: {gate}"
    );
}

/// A gate the macro cannot decide (`unix`) keeps both twins behind their gates
/// on both paths: neither is documented, the compiler mounts the one it keeps.
#[test]
fn undecided_twins_stay_gated_on_both_paths() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "sync.rs",
        "#[cfg(unix)]\n#[route(get)] pub async fn run() {}\n\
         #[cfg(not(unix))]\n#[route(post)] pub async fn run() {}\n",
    );
    let _args = rustc_with(&[]);

    let walked = collected(&temp_dir, &[]);
    let stored = collected(&temp_dir, &[stored(&file, "run", "get")]);

    assert_eq!(stored, walked);
    assert_eq!(walked.0, []);
    assert_eq!(walked.1.len(), 2);
}
