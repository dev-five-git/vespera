//! Collector tests for production routes behind a `#[cfg(not(test))]` gate:
//! the test build compiles them out, so no stored entry records them, and the
//! document must still describe them the way `cargo build` does.

use std::fs;

use rstest::rstest;
use tempfile::TempDir;

use super::*;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) -> std::path::PathBuf {
    let file_path = dir.path().join(filename);
    fs::write(&file_path, content).expect("Failed to write temp file");
    file_path
}

fn stored_list(file: &std::path::Path) -> StoredRouteInfo {
    StoredRouteInfo {
        fn_name: "list".to_string(),
        method: Some("get".to_string()),
        file_path: Some(file.display().to_string()),
        ..Default::default()
    }
}

fn paths(routes: &[RouteMetadata]) -> Vec<&str> {
    routes.iter().map(|route| route.path.as_str()).collect()
}

/// `list` is stored (the test build compiled it); its `#[cfg(not(test))]`
/// sibling `legacy` is not. The test-build document describes both, as
/// `cargo build` does, and only `list` is mounted.
#[test]
fn not_test_route_beside_a_stored_route_is_documented_in_the_test_build() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n\
         #[cfg(not(test))]\n\
         #[route(get, path = \"/legacy\")]\n\
         pub async fn legacy() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[stored_list(&file)]).unwrap();

    assert_eq!(paths(&metadata.routes), ["/users"]);
    assert_eq!(paths(&metadata.documented_twins), ["/users/legacy"]);
    let documented = test_scope::documented_view(&metadata);
    assert_eq!(paths(&documented.routes), ["/users", "/users/legacy"]);
}

/// A whole route file behind a `#[cfg(not(test))]` module declaration is read
/// off the slow path: its handler is documented, not only mounted.
#[test]
fn not_test_module_gate_documents_its_route_without_storage() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(&temp_dir, "mod.rs", "#[cfg(not(test))]\npub mod users;\n");
    create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, file_asts) = collect_metadata(temp_dir.path(), "routes", &[]).unwrap();

    assert_eq!(metadata.cfg_routes.len(), 1);
    assert_eq!(paths(&metadata.documented_twins), ["/users"]);
    assert!(metadata.routes.is_empty());
    // The twin reads its signature off the file AST (R97-MRO-0-M1).
    assert!(
        file_asts.values().any(|ast| ast
            .items
            .iter()
            .any(|item| matches!(item, syn::Item::Fn(f) if f.sig.ident == "list"))),
        "the gated file keeps its AST"
    );
}

/// Routes the test build may also compile out but whose gate is undecided or
/// test-only are not documented: a feature gate could be off in any build, and
/// a `cfg(test)` route is not in the document at all.
#[test]
fn undecided_and_test_only_gates_are_not_documented() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    create_temp_file(
        &temp_dir,
        "users.rs",
        "pub struct Helper;\n\
         #[route(get)] pub async fn list() {}\n\
         #[cfg(test)]\n\
         #[route(get, path = \"/stub\")]\n\
         pub async fn stub() {}\n\
         #[cfg(feature = \"beta\")]\n\
         #[route(post)]\n\
         pub async fn beta() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[]).unwrap();

    assert!(metadata.documented_twins.is_empty());
}

/// The gate predicate is matched as a whole: `not(test)` alone counts, a
/// conjunction with an undecided predicate does not.
#[test]
fn conjoined_not_test_gate_is_not_documented() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        "#[route(get)] pub async fn list() {}\n\
         #[cfg(all(not(test), feature = \"beta\"))]\n\
         #[route(get, path = \"/beta\")]\n\
         pub async fn beta() {}\n",
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[stored_list(&file)]).unwrap();

    assert!(metadata.documented_twins.is_empty());
}

/// Each cfg predicate is classified on its own: `not(test)` and the
/// `all` / `any` combinations whose every member is production-only count;
/// a feature, a bare `test` or an empty combinator never does.
#[rstest]
#[case::bare_not_test("not(test)", true)]
#[case::all_of_not_test("all(not(test))", true)]
#[case::any_of_not_test("any(not(test))", true)]
#[case::nested_combinators("all(any(not(test)), not(test))", true)]
#[case::all_with_feature("all(not(test), feature = \"x\")", false)]
#[case::any_with_test("any(not(test), test)", false)]
#[case::bare_test("test", false)]
#[case::bare_feature("feature = \"x\"", false)]
#[case::empty_all("all()", false)]
#[case::empty_any("any()", false)]
#[case::unparsable("not(", false)]
fn production_only_predicates(#[case] predicate: &str, #[case] expected: bool) {
    assert_eq!(gates::is_production_only(predicate), expected);
}

/// A route whose gate is an `all(..)` / `any(..)` of `not(test)` is documented
/// as a production twin exactly like a bare `not(test)` one; one that a test
/// build can satisfy is not.
#[rstest]
#[case::all_of_not_test("all(not(test))", &["/users/legacy"])]
#[case::any_of_not_test("any(not(test))", &["/users/legacy"])]
#[case::any_with_test("any(not(test), test)", &[])]
fn combinator_not_test_gate_is_documented_as_twin(#[case] gate: &str, #[case] documented: &[&str]) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let file = create_temp_file(
        &temp_dir,
        "users.rs",
        &format!(
            "#[route(get)] pub async fn list() {{}}\n\
             #[cfg({gate})]\n\
             #[route(get, path = \"/legacy\")]\n\
             pub async fn legacy() {{}}\n"
        ),
    );
    crate::schema_macro::file_cache::bump_epoch();

    let (metadata, _) = collect_metadata(temp_dir.path(), "routes", &[stored_list(&file)]).unwrap();

    assert_eq!(paths(&metadata.documented_twins), documented);
}
