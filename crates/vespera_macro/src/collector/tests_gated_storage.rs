//! A route file with a stored `#[route]` entry and a production `#[cfg(..)]`
//! gate (its module chain or a handler's own `cfg`) takes the slow path, so a
//! cache hit reads the same `cfg_routes` as a cache miss and documents nothing
//! the miss does not.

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
