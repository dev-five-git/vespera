//! Pins the two documented `cfg` behaviours of the inline-module rule
//! (`module_scope`, round-44 MR44-0-L1 / R44-MR1-L1): a cfg-gated route file
//! skips its inline-module handlers instead of rejecting them, while a handler
//! with its own `#[cfg]` inside an inline module is rejected in every build.

use std::fs;

use tempfile::TempDir;

use super::*;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) -> std::path::PathBuf {
    let file_path = dir.path().join(filename);
    fs::write(&file_path, content).expect("Failed to write temp file");
    file_path
}

/// Slow path of a route file behind a module declaration's `#[cfg]`: its
/// top-level handler is recorded (gated), its inline-module handler is skipped
/// without the inline-module compile error an ungated file gets.
#[test]
fn inline_module_route_in_a_cfg_gated_file_is_skipped_not_rejected() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "#[cfg(feature = \"admin\")]\npub mod panel;\n",
    );
    create_temp_file(
        &temp_dir,
        "panel.rs",
        "#[route(get)] pub async fn top() {}\nmod inner { #[route(get)] pub async fn probe() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[])
        .expect("a cfg-gated inline-module handler is not a compile error");

    assert!(metadata.routes.is_empty());
    let gated: Vec<&str> = metadata
        .cfg_routes
        .iter()
        .map(|route| route.function_name.as_str())
        .collect();
    assert_eq!(gated, ["top"]);
}

/// A handler with its own `#[cfg(..)]` inside an inline module is rejected
/// although the feature it names is off in this build: the rule is
/// source-shape based and never evaluates features.
#[test]
fn inline_module_handler_with_its_own_cfg_is_rejected_when_the_cfg_is_off() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "users.rs",
        "mod v2 { #[cfg(feature = \"beta\")] #[route(get)] pub async fn b() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let error = collect_metadata(temp_dir.path(), "routes", &[]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`b` is declared inside the inline module `mod v2 { .. }`"),
        "{error}"
    );
}

/// The fast path (a file with a stored `#[route]`) rejects an inline-module
/// handler that carries its own `#[cfg(..)]` even when this build did not
/// compile it: only the stored top-level `list` is known, `create` is
/// compiled out (a `beta` feature the build does not enable).
#[test]
fn stored_file_rejects_an_inline_handler_with_its_own_cfg_when_it_is_not_stored() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\nmod v2 { #[cfg(feature = \"beta\")] #[route(post)] pub async fn create() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "list".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    let error = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`create` is declared inside the inline module `mod v2 { .. }`"),
        "{error}"
    );
}

/// The same stored file, but the cfg-gated handler sits in a cfg-gated inline
/// module: that block is skipped (not rejected), as the slow path skips it.
#[test]
fn stored_file_skips_a_cfg_gated_inline_module_handler() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n#[cfg(feature = \"beta\")] mod v2 { #[cfg(feature = \"beta\")] #[route(post)] pub async fn create() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "list".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[stored])
        .expect("a gated inline module is skipped, not rejected");
    assert_eq!(metadata.routes.len(), 1);
}

/// A nested inline module: the cfg-gated handler two blocks down is still an
/// inline-module handler, so the stored file rejects it like a direct child.
#[test]
fn stored_file_rejects_a_nested_inline_handler_with_its_own_cfg() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}
mod v2 { mod inner { #[cfg(feature = \"beta\")] #[route(post)] pub async fn create() {} } }
",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "list".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    let error = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`create` is declared inside the inline module `mod inner { .. }`"),
        "{error}"
    );
}

/// R48-MR1-M1: the fast path of a cfg-gated route file (a stored sibling
/// `top`) skips the own-cfg rejection of its inline module, as its slow path
/// does: the gate may compile the whole file out.
#[test]
fn stored_cfg_gated_file_skips_an_inline_handler_with_its_own_cfg() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "mod.rs",
        "#[cfg(feature = \"admin\")]\npub mod panel;\n",
    );
    let file = create_temp_file(
        &temp_dir,
        "panel.rs",
        "#[route(get)] pub async fn top() {}\nmod v2 { #[cfg(feature = \"beta\")] #[route(get)] pub async fn b() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "top".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    collect_metadata(temp_dir.path(), "routes", &[stored])
        .expect("a cfg-gated file's own-cfg inline handler is not a compile error");
}

/// The ungated twin of the case above keeps the rejection: the same stored
/// sibling with no module gate above it.
#[test]
fn stored_ungated_file_rejects_an_inline_handler_with_its_own_cfg() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "panel.rs",
        "#[route(get)] pub async fn top() {}\nmod v2 { #[cfg(feature = \"beta\")] #[route(get)] pub async fn b() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "top".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    let error = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`b` is declared inside the inline module `mod v2 { .. }`"),
        "{error}"
    );
}

/// `mod` followed by a tab or a newline opens an inline module too: the fast
/// path (a stored `list`) rejects the own-cfg handler inside it, as the slow
/// path does, whatever whitespace separates `mod` from the name (R58-MR1-L1).
#[test]
fn stored_file_rejects_an_own_cfg_handler_in_a_module_with_any_whitespace() {
    for separator in ["\t", "\n"] {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let source = format!(
            "#[route(get)] pub async fn list() {{}}\nmod{separator}v2 {{ #[cfg(feature = \"beta\")] #[route(post)] pub async fn create() {{}} }}\n"
        );
        let file = create_temp_file(&temp_dir, "users.rs", &source);
        crate::schema_macro::file_cache::bump_epoch();
        let stored = crate::route_impl::StoredRouteInfo {
            fn_name: "list".to_string(),
            file_path: Some(file.display().to_string()),
            ..Default::default()
        };

        let error = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`create` is declared inside the inline module `mod v2 { .. }`"),
            "{error}"
        );
    }
}

/// Rust accepts whitespace between `#` and `[`: the spaced attributes of an
/// inline module's own-cfg handler are read like the unspaced ones, so the
/// fast path (a stored `list`) rejects it in every build (R59-MR1-L1).
#[test]
fn stored_file_rejects_an_own_cfg_handler_with_a_spaced_attribute() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\nmod v2 { # [cfg(feature = \"beta\")] # [route(post)] pub async fn create() {} }\n",
    );
    crate::schema_macro::file_cache::bump_epoch();
    let stored = crate::route_impl::StoredRouteInfo {
        fn_name: "list".to_string(),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    };

    let error = collect_metadata(temp_dir.path(), "routes", &[stored]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`create` is declared inside the inline module `mod v2 { .. }`"),
        "{error}"
    );
}
