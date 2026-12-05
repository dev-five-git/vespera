//! Glob and qualifier imports of the return-type alias lookup, and one alias
//! name defined in several modules (sidecar of `result_alias`; `use super::*`
//! semantics).

use rstest::rstest;

use super::*;

/// `use crate::api::*;` brings the `v2` module of `api` into scope, so the
/// qualified `v2::ApiResult` is that module's alias, not another crate's
/// item (a local glob is no external name). An external glob alone still
/// makes the qualifier external, and so does a named import of it.
#[test]
fn local_glob_brings_a_qualifier_module_in() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir(src.join("api")).unwrap();
    std::fs::write(src.join("api").join("mod.rs"), "pub mod v2;").unwrap();
    std::fs::write(
        src.join("api").join("v2.rs"),
        "pub type ApiResult<T> = Result<Json<T>, V2Err>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let expand_in = |file_src: &str, ret: &str| {
        let file: syn::File = syn::parse_str(file_src).unwrap();
        let mut sig: syn::Signature = syn::parse_str(&format!("fn h() {ret}")).unwrap();
        expand_return_type_alias(&mut sig, None, Some(&file), Some(src));
        let output = &sig.output;
        quote::quote!(#output).to_string()
    };
    assert_eq!(
        expand_in("use crate::api::*;", "-> v2::ApiResult<u8>"),
        "-> Result < Json < u8 > , V2Err >"
    );
    assert_eq!(
        expand_in("use axum::response::*;", "-> v2::ApiResult<u8>"),
        "-> v2 :: ApiResult < u8 >"
    );
    assert_eq!(
        expand_in("use crate::api::*; use other::v2;", "-> v2::ApiResult<u8>"),
        "-> v2 :: ApiResult < u8 >"
    );
}

/// An un-imported qualifier stays external under a local glob unless a glob
/// target really declares `mod <qualifier>`: `axum::` under `use crate::
/// models::*;` or `use super::*;` does not expand the crate's `type Result`.
#[test]
fn unimported_qualifier_under_a_local_glob_stays_external() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("error.rs"),
        "pub type Result<T> = std::result::Result<T, AppError>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let expand_in = |file_src: &str| {
        let file: syn::File = syn::parse_str(file_src).unwrap();
        let mut sig: syn::Signature =
            syn::parse_str("fn h() -> axum::response::Result<Json<u8>>").unwrap();
        expand_return_type_alias(&mut sig, None, Some(&file), Some(src));
        let output = &sig.output;
        quote::quote!(#output).to_string()
    };
    let unexpanded = "-> axum :: response :: Result < Json < u8 > >";
    assert_eq!(expand_in("use crate::models::*;"), unexpanded);
    assert_eq!(expand_in("use super::*;"), unexpanded);
}

/// The same alias tokens defined in two modules are two definitions, which
/// name their body's types per module: an alias found that way stays
/// unexpanded, until one of the two definitions is gone.
#[test]
fn same_tokens_in_two_modules_stay_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    let body = "pub type Api<T> = Result<Json<T>, AppError>;";
    std::fs::write(src.join("a.rs"), body).unwrap();
    std::fs::write(src.join("b.rs"), body).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let expand_in = |src_dir: &Path| {
        let file: syn::File = syn::parse_str("fn other() {}").unwrap();
        let mut sig: syn::Signature = syn::parse_str("fn h() -> Api<u8>").unwrap();
        expand_return_type_alias(&mut sig, None, Some(&file), Some(src_dir));
        let output = &sig.output;
        quote::quote!(#output).to_string()
    };
    assert_eq!(expand_in(src), "-> Api < u8 >");
    std::fs::remove_file(src.join("b.rs")).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(expand_in(src), "-> Result < Json < u8 > , AppError >");
}

/// Expands `ret` (`-> api::ApiResult<User>`) in a handler module importing
/// `imports` (a `use` item) against the `src` directory.
fn expand_with_imports(src: &Path, imports: &str, ret: &str) -> String {
    let file: syn::File = syn::parse_str(imports).unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn h() {ret}")).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), Some(src));
    let output = &sig.output;
    quote::quote!(#output).to_string()
}

/// `use crate::api::{self, Json};` imports the module `api` itself, so the
/// qualified `api::ApiResult` is that module's alias. `self` in a group binds
/// the module the group sits under, under its own name or a renamed one.
#[rstest]
#[case::plain_self("use crate::api::{self, Json};", "-> api::ApiResult<User>")]
#[case::renamed_self("use crate::api::{self as api2, Json};", "-> api2::ApiResult<User>")]
fn group_self_imports_the_module(#[case] imports: &str, #[case] ret: &str) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("api.rs"),
        "pub type ApiResult<T> = Result<Json<T>, AppError>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        expand_with_imports(src, imports, ret),
        "-> Result < Json < User > , AppError >"
    );
}

/// `use crate::api::v2 as v3;` names the module `v2`: `v3::ApiResult` is that
/// module's item, so a struct there is the return type (never a same-named
/// alias of another module), while an alias there still expands.
#[test]
fn renamed_module_qualifier_resolves_to_its_module() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir(src.join("api")).unwrap();
    std::fs::write(src.join("api").join("mod.rs"), "pub mod v2;").unwrap();
    std::fs::write(
        src.join("api").join("v2.rs"),
        "pub struct ApiResult<T>(pub T);",
    )
    .unwrap();
    std::fs::write(
        src.join("legacy.rs"),
        "pub type ApiResult<T> = Result<Json<T>, LegacyErr>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        expand_with_imports(src, "use crate::api::v2 as v3;", "-> v3::ApiResult<u8>"),
        "-> v3 :: ApiResult < u8 >"
    );
}

#[test]
fn renamed_module_qualifier_expands_its_alias() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir(src.join("api")).unwrap();
    std::fs::write(src.join("api").join("mod.rs"), "pub mod v4;").unwrap();
    std::fs::write(
        src.join("api").join("v4.rs"),
        "pub type ApiResult<T> = Result<Json<T>, V4Err>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        expand_with_imports(src, "use crate::api::v4 as v3;", "-> v3::ApiResult<u8>"),
        "-> Result < Json < u8 > , V4Err >"
    );
}

/// `use crate::{self as x};` names the crate root, so `x::ApiResponse` is the
/// root's struct and the `routes` module's same-named alias is unrelated
/// (R97-PARSER1-L1: the module qualifier `crate` matched no module and fell
/// back to every definition).
#[test]
fn crate_self_rename_names_the_crate_root() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("lib.rs"),
        "mod routes; pub struct ApiResponse<T>(pub T);",
    )
    .unwrap();
    std::fs::write(
        src.join("routes.rs"),
        "pub type ApiResponse<T> = Result<Json<T>, RouteErr>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        expand_with_imports(src, "use crate::{self as x};", "-> x::ApiResponse<u8>"),
        "-> x :: ApiResponse < u8 >"
    );
}

/// `use super::{self as p};` names the parent module, never the handler
/// module itself: `p::ApiResponse` in `routes.rs` is not the alias `routes.rs`
/// declares (R97-PARSER1-L1: `super` as a module name matched no module, so
/// every definition, the handler's own included, was a candidate).
#[test]
fn super_self_rename_never_expands_the_handler_modules_own_alias() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "mod routes; pub struct ApiResponse<T>(pub T);",
    )
    .unwrap();
    let routes = "use super::{self as p};\npub type ApiResponse<T> = Result<Json<T>, RouteErr>;";
    std::fs::write(src.join("routes.rs"), routes).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let handler: syn::File = syn::parse_str(routes).unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn h() -> p::ApiResponse<u8>").unwrap();
    expand_return_type_alias(
        &mut sig,
        Some(&src.join("routes.rs")),
        Some(&handler),
        Some(&src),
    );
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> p :: ApiResponse < u8 >"
    );
}
