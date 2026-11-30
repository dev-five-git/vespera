//! ROUTE_STORAGE entries are matched to the walked route files by canonical
//! path, so a stored `#[route]` file path spelled through a symlink still
//! takes the storage fast path instead of silently re-parsing the file.

#![cfg(unix)]

use std::fs;

use tempfile::TempDir;

use super::*;

/// The stored entry names the file through a symlink. Matching on the raw
/// spelling would miss it and parse the file instead, which yields the route
/// at `/users`; the storage fast path yields the stored `path = "/from-storage"`.
#[cfg(unix)]
#[test]
fn stored_entry_matches_its_file_through_a_symlink() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let real = temp_dir.path().join("real");
    let routes = real.join("routes");
    fs::create_dir_all(&routes).expect("Failed to create route folder");
    fs::write(
        routes.join("users.rs"),
        "#[route(get)] pub async fn list() {}\n",
    )
    .expect("Failed to write route file");
    let link = temp_dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("Failed to create symlink");

    crate::schema_macro::file_cache::bump_epoch();
    let storage = [StoredRouteInfo {
        fn_name: "list".to_string(),
        method: Some("get".to_string()),
        custom_path: Some("/from-storage".to_string()),
        fn_sig_str: "async fn list()".to_string(),
        file_path: Some(link.join("routes").join("users.rs").display().to_string()),
        ..StoredRouteInfo::default()
    }];

    let (metadata, _) =
        collect_metadata(&routes, "routes", &storage).expect("route folder must collect");
    assert_eq!(metadata.routes.len(), 1, "{:?}", metadata.routes);
    assert_eq!(metadata.routes[0].path, "/users/from-storage");
}
