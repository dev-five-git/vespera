//! A route file the crate root loads through `#[path]`
//! (`#[path = "routes/admin.rs"] mod admin;` in `src/lib.rs`) is the module
//! `crate::admin`: the router calls it there, not below the folder module
//! (which does not declare it, so `crate::routes::admin` does not resolve).

use std::fs;

use tempfile::TempDir;

use super::*;

/// `src/lib.rs` with `root`, a folder module declaring `users`, and the route
/// files `users.rs` / `admin.rs`; the crate being expanded.
fn krate(root: &str) -> (TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = TempDir::new().expect("Failed to create temp dir");
    let routes = dir.path().join("src").join("routes");
    fs::create_dir_all(&routes).expect("Failed to create route folder");
    for (file, content) in [
        ("src/lib.rs", root),
        ("src/routes/mod.rs", "pub mod users;\n"),
        (
            "src/routes/users.rs",
            "#[route(get)] pub async fn list() {}\n",
        ),
        (
            "src/routes/admin.rs",
            "#[route(get)] pub async fn panel() {}\n",
        ),
    ] {
        fs::write(dir.path().join(file), content).expect("Failed to write file");
    }
    let manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    (dir, manifest)
}

fn stored(file: &Path, fn_name: &str) -> StoredRouteInfo {
    StoredRouteInfo {
        fn_name: fn_name.to_string(),
        method: Some("get".to_string()),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    }
}

/// `(function, call module, url)` of every documented route.
fn calls(metadata: &CollectedMetadata) -> Vec<(&str, &str, &str)> {
    metadata
        .routes
        .iter()
        .map(|route| {
            (
                route.function_name.as_str(),
                route.module_path.as_str(),
                route.path.as_str(),
            )
        })
        .collect()
}

/// The file keeps its URL (`/admin`, by its place in the folder) and is called
/// through the module that declares it, with stored entries and without.
#[test]
fn a_crate_root_path_module_is_called_from_the_crate_root() {
    let (dir, _manifest) = krate("mod routes;\n#[path = \"routes/admin.rs\"]\nmod admin;\n");
    let routes = dir.path().join("src").join("routes");
    let expected = [
        ("panel", "admin", "/admin"),
        ("list", "routes::users", "/users"),
    ];

    crate::schema_macro::file_cache::bump_epoch();
    let (walked, _) = collect_metadata(&routes, "routes", &[]).expect("the folder collects");
    assert_eq!(calls(&walked), expected);

    crate::schema_macro::file_cache::bump_epoch();
    let storage = [
        stored(&routes.join("admin.rs"), "panel"),
        stored(&routes.join("users.rs"), "list"),
    ];
    let (fast, _) = collect_metadata(&routes, "routes", &storage).expect("the folder collects");
    assert_eq!(calls(&fast), expected);
    assert!(walked.cfg_routes.is_empty() && fast.cfg_routes.is_empty());
}

/// A gated declaration in the crate root gates the file's routes like a gated
/// `mod` of the folder: mounted under the gate from the declaring module.
#[test]
fn a_gated_crate_root_path_module_mounts_under_its_gate() {
    let (dir, _manifest) =
        krate("mod routes;\n#[cfg(unix)]\n#[path = \"routes/admin.rs\"]\nmod panel;\n");
    let routes = dir.path().join("src").join("routes");

    crate::schema_macro::file_cache::bump_epoch();
    let (metadata, _) = collect_metadata(&routes, "routes", &[]).expect("the folder collects");

    assert_eq!(calls(&metadata), [("list", "routes::users", "/users")]);
    let gated: Vec<(&str, &str, &[String])> = metadata
        .cfg_routes
        .iter()
        .map(|route| {
            (
                route.function_name.as_str(),
                route.module_path.as_str(),
                route.cfg.as_slice(),
            )
        })
        .collect();
    assert_eq!(gated, [("panel", "panel", &["unix".to_string()][..])]);
}
