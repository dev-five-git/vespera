//! Test-only files in the return-type alias lookup: a `#[cfg(test)] mod`
//! fixture file never supplies the nominal item a handler's `use super::`
//! names, so it cannot stop the crate's alias from expanding (sidecar of
//! `result_alias`; `use super::*` semantics).

use rstest::rstest;

use super::*;

/// Whether the return type `ret` of a handler at the crate root (importing
/// `use super::ApiResponse;`) expands in a crate laid out as `files`.
fn expands_in_crate(files: &[(&str, &str)], ret: &str) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    for (path, content) in files {
        std::fs::write(src.join(path), content).unwrap();
    }
    crate::schema_macro::file_cache::bump_epoch();
    let file: syn::File = syn::parse_str("use super::ApiResponse; pub fn h() {}").unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn h() -> {ret}")).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), Some(src))
}

/// Round 31: a struct a `#[cfg(test)]` file declares is not the nominal item
/// `super::ApiResponse` names, so the crate's alias still expands. A plain
/// (non-test) fixture module declaring the same struct does shadow it.
#[rstest]
#[case::test_only_fixture_file("#[cfg(test)] mod fixtures;", true)]
#[case::plain_fixture_file("mod fixtures;", false)]
fn test_only_files_do_not_shadow_the_alias(#[case] declaration: &str, #[case] expanded: bool) {
    let lib = format!("pub type ApiResponse<T> = Result<Json<T>, AppError>; {declaration}");
    let files = [
        ("lib.rs", lib.as_str()),
        ("fixtures.rs", "pub struct ApiResponse<T>(pub T);"),
    ];
    assert_eq!(expands_in_crate(&files, "ApiResponse<u8>"), expanded);
}

/// Round 46: a `#[cfg(test)] use` is absent from a non-test build, so it does
/// not shadow the crate's glob-imported `Result` alias there: the handler's
/// `Result` expands like a handler without the test-only import (the
/// import lookups skip test-only `use` items, as `declares_mod` does).
#[rstest]
#[case::test_only_import_does_not_shadow_the_glob("#[cfg(test)] use axum::response::Result;", true)]
#[case::plain_import_shadows_the_glob("use axum::response::Result;", false)]
fn test_only_use_items_do_not_shadow_a_glob_import(#[case] import: &str, #[case] expanded: bool) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(src.join("lib.rs"), "mod error;").unwrap();
    std::fs::write(
        src.join("error.rs"),
        "pub struct AppError; pub type Result<T> = std::result::Result<T, AppError>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let handler = format!("use crate::error::*; {import} pub async fn h() {{}}");
    let file: syn::File = syn::parse_str(&handler).unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn h() -> Result<Json<u8>>").unwrap();
    assert_eq!(
        expand_return_type_alias(&mut sig, None, Some(&file), Some(src)),
        expanded,
        "{import}"
    );
}

/// Round 80: a `#[cfg(test)] mod api` twin of the handler's inline module is
/// not that module. The handler `list` in the non-test `api` expands that
/// module's `ApiResult`, not the test twin's (the module lookup skips
/// test-only modules, as the function lookup skips test-only functions).
#[test]
fn test_only_twin_module_does_not_supply_the_alias() {
    let file: syn::File = syn::parse_str(
        "#[cfg(test)] mod api { pub type ApiResult<T> = Result<Json<T>, TestErr>; } \
         #[cfg(not(test))] mod api { pub type ApiResult<T> = Result<Json<T>, AppErr>; \
         pub fn list() -> ApiResult<u8> { todo!() } }",
    )
    .unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn list() -> ApiResult<u8>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, Some(&file), None));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Result < Json < u8 > , AppErr >"
    );
}

/// Round 81: a `#[cfg(test)] fn list` is not the handler `list`. The function
/// lookup skips test-only functions, so the handler's alias comes from the
/// module that declares the non-test `list` (`api`), not from the test twin's
/// module (`a`) or the top level.
#[rstest]
#[case::top_level_test_twin(
    "#[cfg(test)] pub fn list() {} \
     mod api { type ApiResult<T> = Result<Json<T>, ApiErr>; pub async fn list() -> ApiResult<u8> { todo!() } }"
)]
#[case::earlier_module_test_twin(
    "mod a { type ApiResult<T> = Result<Json<T>, AErr>; #[cfg(test)] pub fn list() {} } \
     mod api { type ApiResult<T> = Result<Json<T>, ApiErr>; pub async fn list() -> ApiResult<u8> { todo!() } }"
)]
fn test_only_fn_twin_does_not_pick_the_handler_module(#[case] src: &str) {
    let file: syn::File = syn::parse_str(src).unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn list() -> ApiResult<u8>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, Some(&file), None));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Result < Json < u8 > , ApiErr >"
    );
}
