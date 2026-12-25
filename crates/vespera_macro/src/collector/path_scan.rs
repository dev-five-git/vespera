//! Route-folder scanning and the path-normalization key that makes
//! `#[route]`'s cwd-relative span paths comparable with the
//! collector's absolute walk paths (the fast-path match).

use std::collections::HashMap;
use std::path::Path;

use crate::error::{MacroResult, err_call_site};

/// Single directory walk returning `(path, mtime)` pairs — the shared
/// scan that both cache fingerprinting and route collection consume.
pub fn scan_route_folder(folder_path: &Path) -> MacroResult<Vec<(std::path::PathBuf, u64)>> {
    crate::file_utils::collect_files_with_mtimes(folder_path).map_err(|e| err_call_site(format!("vespera! macro: failed to scan route folder '{}': {}. Verify the folder exists and is readable.", folder_path.display(), e)))
}

/// Build the cache fingerprint map (`.rs` files only) from a scan of
/// `folder_path`.
///
/// Also fingerprints `<folder>.rs` (non-`mod.rs` layout), which lives OUTSIDE
/// the route folder yet declares its first-level modules: a `#[cfg(..)]` added
/// to (or removed from) a `mod admin;` there changes which routes are gated,
/// so it must invalidate the cached router like a route-file edit does.
pub fn fingerprints_from_scan(
    folder_path: &Path,
    scanned: &[(std::path::PathBuf, u64)],
) -> HashMap<String, u64> {
    let mut fingerprints: HashMap<String, u64> = scanned
        .iter()
        .filter(|(file, _)| file.extension().is_some_and(|e| e == "rs"))
        .map(|(file, mtime)| (file.display().to_string(), *mtime))
        .collect();
    // `with_extension` would turn `api.v2` into `api.rs`; append `.rs` instead.
    let declarer = super::module_scope::sibling_rs_file(folder_path);
    if let Ok(meta) = std::fs::metadata(&declarer) {
        fingerprints.insert(
            declarer.display().to_string(),
            crate::file_utils::file_fingerprint(&meta),
        );
    }
    fingerprints
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;
    use crate::collector::collect_metadata;
    use crate::file_utils::normalize_path_key;
    use crate::route_impl::StoredRouteInfo;

    fn create_temp_file(dir: &TempDir, filename: &str, content: &str) -> std::path::PathBuf {
        let file_path = dir.path().join(filename);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent).expect("Failed to create parent directory");
        }
        fs::write(&file_path, content).expect("Failed to write temp file");
        file_path
    }

    //
    // The fast path matches `#[route]`'s `Span::local_file()` strings
    // (cwd-relative) against the collector's absolute walk paths.
    // Before normalization existed the keys NEVER matched and the
    // fast path was silently dead — every route file was re-parsed on
    // every cache miss with zero test failures.  These tests pin the
    // matching semantics so a regression is loud.

    #[rstest]
    // Relative path resolves against cwd → equals the absolute form.
    #[case("src/routes/users.rs", "/work/src/routes/users.rs", "/work")]
    // Separator style must not matter.
    #[case("src\\routes\\users.rs", "/work/src/routes/users.rs", "/work")]
    // `.` and `..` components fold on either side.
    #[case(
        "src/./routes/../routes/users.rs",
        "/work/src/routes/users.rs",
        "/work"
    )]
    #[case("src/routes/users.rs", "/work/extra/../src/routes/users.rs", "/work")]
    fn normalize_path_key_matches_equivalent_paths(
        #[case] stored: &str,
        #[case] walked: &str,
        #[case] cwd: &str,
    ) {
        let cwd = Path::new(cwd);
        assert_eq!(
            normalize_path_key(stored, cwd),
            normalize_path_key(walked, cwd),
            "stored={stored:?} and walked={walked:?} must produce the same key"
        );
    }

    #[test]
    fn normalize_path_key_distinguishes_different_files() {
        let cwd = Path::new("/work");
        assert_ne!(
            normalize_path_key("src/routes/users.rs", cwd),
            normalize_path_key("src/routes/posts.rs", cwd),
        );
    }

    #[cfg(windows)]
    #[test]
    fn normalize_path_key_windows_verbatim_prefix_and_case() {
        let cwd = Path::new("C:\\work");
        // `fs::canonicalize` output style (\\?\ verbatim prefix) must
        // match plain absolute paths, and drive/file case must fold.
        assert_eq!(
            normalize_path_key("\\\\?\\C:\\Work\\Src\\Users.RS", cwd),
            normalize_path_key("c:/work/src/users.rs", cwd),
        );
    }

    /// END-TO-END lock for the fast-path activation bug: storage
    /// carries a **cwd-relative** path (exactly what
    /// `Span::local_file()` yields) while the collector walks an
    /// absolute folder.  The route file is deliberately INVALID Rust —
    /// the slow path would fail with a parse error, so a successful
    /// collect proves the fast path matched without parsing.
    #[test]
    fn fast_path_matches_cwd_relative_storage_paths_without_parsing() {
        // cargo runs tests with cwd = this crate's manifest dir, so a
        // path under the workspace `target/` dir has a stable relative
        // form mirroring rustc's span paths.
        let unique = format!("vespera_fastpath_lock_{}", std::process::id());
        let abs_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(&unique);
        fs::create_dir_all(&abs_dir).expect("create test route dir");
        fs::write(
            abs_dir.join("users.rs"),
            "this is deliberately not rust {{{",
        )
        .expect("write route file");

        let relative_stored_path = format!("../../target/{unique}/users.rs");
        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_users".to_string(),
            method: None,
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
            fn_sig_str: "async fn get_users() -> String".to_string(),
            inline_module: None,
            file_path: Some(relative_stored_path),
        }];

        let result = collect_metadata(&abs_dir, "routes", &route_storage);
        fs::remove_dir_all(&abs_dir).ok();

        let (metadata, file_asts) = result.expect(
            "fast path must match the relative storage path WITHOUT parsing — \
             a parse error here means key normalization regressed and the \
             slow path ran against the invalid file",
        );
        assert_eq!(metadata.routes.len(), 1, "route must come from storage");
        assert!(
            file_asts.is_empty(),
            "fast path must not parse any file ASTs"
        );
    }

    /// Lock for the method-default bug: `#[route]` without a method
    /// stores `method: None`; the fast path must resolve it to "get"
    /// like the slow path does.  The original `unwrap_or_default()`
    /// produced "" — silently dropping such routes from the OpenAPI
    /// doc AND the generated router.
    #[test]
    fn fast_path_defaults_missing_method_to_get() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let file_path = create_temp_file(&temp_dir, "items.rs", "// placeholder\n");

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "list_items".to_string(),
            method: None, // bare `#[route]` / `#[route(path = ...)]`
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
            fn_sig_str: "async fn list_items() -> String".to_string(),
            inline_module: None,
            file_path: Some(file_path.display().to_string()),
        }];

        let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &route_storage).unwrap();

        assert_eq!(metadata.routes.len(), 1);
        assert_eq!(
            metadata.routes[0].method, "get",
            "missing method must default to GET — \"\" silently drops the route"
        );

        drop(temp_dir);
    }

    #[test]
    fn test_collect_metadata_fast_path_with_route_storage() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let folder_name = "routes";

        // Create a .rs file that the fast path will match against
        let file_path = create_temp_file(
            &temp_dir,
            "users.rs",
            r#"
    pub async fn get_users() -> String {
    "users".to_string()
    }
    "#,
        );

        let file_path_str = file_path.display().to_string();

        // Create StoredRouteInfo entries that match this file
        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_users".to_string(),
            method: Some("get".to_string()),
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: Some(vec!["users".to_string()]),
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: Some("Get all users".to_string()),
            fn_sig_str: "async fn get_users() -> String".to_string(),
            inline_module: None,
            file_path: Some(file_path_str.clone()),
        }];

        let (metadata, file_asts) =
            collect_metadata(temp_dir.path(), folder_name, &route_storage).unwrap();

        // Fast path should produce route metadata
        assert_eq!(metadata.routes.len(), 1);
        let route = &metadata.routes[0];
        assert_eq!(route.function_name, "get_users");
        assert_eq!(route.method, "get");
        assert_eq!(route.tags, Some(vec!["users".to_string()]));
        assert_eq!(route.description, Some("Get all users".to_string()));
        assert_eq!(route.module_path, "routes::users");

        // Fast path should NOT insert file ASTs (no parsing needed)
        assert!(
            file_asts.is_empty(),
            "Fast path should not populate file_asts"
        );

        drop(temp_dir);
    }

    #[test]
    fn test_collect_metadata_fast_path_with_custom_path() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let folder_name = "routes";

        let file_path = create_temp_file(
            &temp_dir,
            "users.rs",
            r#"
    pub async fn get_user() -> String {
    "user".to_string()
    }
    "#,
        );

        let file_path_str = file_path.display().to_string();

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_user".to_string(),
            method: Some("get".to_string()),
            custom_path: Some("/{id}".to_string()),
            error_status: Some(vec![404]),
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
            fn_sig_str: "async fn get_user(id: i32) -> String".to_string(),
            inline_module: None,
            file_path: Some(file_path_str.clone()),
        }];

        let (metadata, _) = collect_metadata(temp_dir.path(), folder_name, &route_storage).unwrap();

        assert_eq!(metadata.routes.len(), 1);
        let route = &metadata.routes[0];
        assert_eq!(route.path, "/users/{id}");
        assert!(route.error_status.is_some());
        assert_eq!(route.error_status.as_ref().unwrap(), &vec![404]);

        drop(temp_dir);
    }

    #[test]
    fn test_collect_metadata_fast_path_empty_folder_name() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let folder_name = "";

        let file_path = create_temp_file(
            &temp_dir,
            "users.rs",
            r#"
    pub async fn list_users() -> String {
    "list".to_string()
    }
    "#,
        );

        let file_path_str = file_path.display().to_string();

        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "list_users".to_string(),
            method: Some("get".to_string()),
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
            fn_sig_str: "async fn list_users() -> String".to_string(),
            inline_module: None,
            file_path: Some(file_path_str),
        }];

        let (metadata, _) = collect_metadata(temp_dir.path(), folder_name, &route_storage).unwrap();

        assert_eq!(metadata.routes.len(), 1);
        let route = &metadata.routes[0];
        // With empty folder_name, module_path should be just segments (no prefix)
        assert_eq!(route.module_path, "users");

        drop(temp_dir);
    }

    #[test]
    fn test_collect_metadata_fast_path_uses_stored_description() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let folder_name = "routes";

        let file_path = create_temp_file(&temp_dir, "items.rs", "// placeholder\n");

        let file_path_str = file_path.display().to_string();

        // `#[route]` resolves the description (explicit attribute OR doc
        // comment) at expansion time — see `process_route_attribute`.
        // The collector fast path must pass it through verbatim WITHOUT
        // re-parsing `fn_sig_str`.
        let route_storage = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_items".to_string(),
            method: Some("get".to_string()),
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: Some("List all items".to_string()),
            fn_sig_str:
                "/// List all items\npub async fn get_items() -> String { \"items\".to_string() }"
                    .to_string(),
            inline_module: None,
            file_path: Some(file_path_str.clone()),
        }];

        let (metadata, _) = collect_metadata(temp_dir.path(), folder_name, &route_storage).unwrap();

        assert_eq!(metadata.routes.len(), 1);
        assert_eq!(
            metadata.routes[0].description,
            Some("List all items".to_string())
        );

        // A storage entry with no description stays None — the fast path
        // does NOT re-extract from fn_sig_str (expansion already did).
        let route_storage_none = vec![StoredRouteInfo {
            own_test_only: false,
            macro_call: None,
            fn_name: "get_items".to_string(),
            method: Some("get".to_string()),
            custom_path: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
            fn_sig_str: "async fn get_items() -> String".to_string(),
            inline_module: None,
            file_path: Some(file_path_str),
        }];
        let (metadata, _) =
            collect_metadata(temp_dir.path(), folder_name, &route_storage_none).unwrap();
        assert_eq!(metadata.routes[0].description, None);

        drop(temp_dir);
    }

    /// `src/routes.rs` declares the route folder's modules from outside it:
    /// it is fingerprinted, so editing a `mod` declaration there misses the
    /// cache.
    #[test]
    fn module_declarer_outside_the_folder_is_fingerprinted() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let routes = temp_dir.path().join("routes");
        create_temp_file(&temp_dir, "routes/admin.rs", "");
        let scanned = scan_route_folder(&routes).unwrap();
        let declarer = temp_dir.path().join("routes.rs").display().to_string();

        assert!(!fingerprints_from_scan(&routes, &scanned).contains_key(&declarer));
        create_temp_file(&temp_dir, "routes.rs", "pub mod admin;");
        let before = fingerprints_from_scan(&routes, &scanned);
        assert!(before.contains_key(&declarer));
        create_temp_file(
            &temp_dir,
            "routes.rs",
            "#[cfg(feature = \"admin\")] pub mod admin;",
        );
        assert_ne!(fingerprints_from_scan(&routes, &scanned), before);
    }

    /// A dotted route folder (`api.v2/`) is declared by `api.v2.rs`, not by
    /// `api.rs`, which an extension swap would fingerprint instead.
    #[test]
    fn dotted_route_folder_fingerprints_its_own_declarer() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let routes = temp_dir.path().join("api.v2");
        create_temp_file(&temp_dir, "api.v2/users.rs", "");
        create_temp_file(&temp_dir, "api.rs", "");
        let scanned = scan_route_folder(&routes).unwrap();
        let own = temp_dir.path().join("api.v2.rs").display().to_string();
        let wrong = temp_dir.path().join("api.rs").display().to_string();

        assert!(!fingerprints_from_scan(&routes, &scanned).contains_key(&own));
        create_temp_file(&temp_dir, "api.v2.rs", "pub mod users;");
        let fingerprints = fingerprints_from_scan(&routes, &scanned);
        assert!(fingerprints.contains_key(&own));
        assert!(!fingerprints.contains_key(&wrong));
    }

    #[test]
    fn test_collect_file_fingerprints_skips_non_rs_files() {
        // Exercises line 121: non-.rs files should be skipped
        let temp_dir = TempDir::new().expect("Failed to create temp dir");

        // Create both .rs and non-.rs files
        create_temp_file(&temp_dir, "valid.rs", "pub fn hello() {}");
        create_temp_file(&temp_dir, "readme.txt", "This is a readme");
        create_temp_file(&temp_dir, "data.json", "{}");
        create_temp_file(&temp_dir, "script.py", "print('hello')");

        let fingerprints = fingerprints_from_scan(
            temp_dir.path(),
            &scan_route_folder(temp_dir.path()).unwrap(),
        );

        // Only .rs files should be in fingerprints
        assert_eq!(
            fingerprints.len(),
            1,
            "Only .rs files should be fingerprinted"
        );
        let keys: Vec<&String> = fingerprints.keys().collect();
        assert!(
            keys[0].ends_with("valid.rs"),
            "The only fingerprinted file should be valid.rs"
        );

        drop(temp_dir);
    }

    #[test]
    fn scan_route_folder_reports_missing_folder() {
        let missing = Path::new("target/vespera-missing-route-folder");
        let error = scan_route_folder(missing).expect_err("missing folder must fail scanning");
        let message = error.to_string();
        assert!(message.contains("failed to scan route folder"));
        assert!(message.contains("vespera-missing-route-folder"));
    }
}
