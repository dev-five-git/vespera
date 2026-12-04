//! A two-argument `Result` is an alias candidate too: a user alias with a
//! defaulted error parameter (`type Result<T, E = AppError> = ..`) expands
//! `Result<T, E>`, while std's `Result` and a one-parameter alias leave it as
//! written (sidecar of `result_alias`; `use super::*` semantics).

use rstest::rstest;

use super::*;

/// Expands `fn handler() {ret}` against `file_src` (the handler's own file).
fn expand_in(file_src: &str, ret: &str) -> String {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn handler() {ret}")).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), None);
    let output = &sig.output;
    quote::quote!(#output).to_string()
}

#[rstest]
// `Result<T>` with the defaulted `E` omitted: the default applies.
#[case::defaulted_error_parameter_when_omitted(
    "pub type Result<T, E = AppError> = std::result::Result<Json<T>, E>;",
    "-> Result<String>",
    "-> std :: result :: Result < Json < String > , AppError >"
)]
// `Result<T, E>` with an explicit error type: the alias applies too, and the
// explicit argument replaces the default.
#[case::defaulted_error_parameter_explicit(
    "pub type Result<T, E = AppError> = std::result::Result<Json<T>, E>;",
    "-> Result<String, AppError>",
    "-> std :: result :: Result < Json < String > , AppError >"
)]
#[case::explicit_error_argument_wins(
    "pub type Result<T, E = AppError> = std::result::Result<Json<T>, E>;",
    "-> Result<User, Problem>",
    "-> std :: result :: Result < Json < User > , Problem >"
)]
// A two-argument `Result` against a one-parameter alias is a candidate now,
// and the argument-count guard leaves it as written.
#[case::std_result_untouched(
    "type Result<T> = std::result::Result<T, AppError>;",
    "-> Result<Json<i32>, String>",
    "-> Result < Json < i32 > , String >"
)]
// A two-parameter alias without a default for `E` needs both arguments.
#[case::missing_argument_without_default(
    "type Result<T, E> = std::result::Result<Json<T>, E>;",
    "-> Result<String>",
    "-> Result < String >"
)]
// Without any alias, std's two-argument `Result` is untouched.
#[case::std_result_without_alias(
    "",
    "-> Result<Json<i32>, String>",
    "-> Result < Json < i32 > , String >"
)]
fn two_argument_result_alias(#[case] file_src: &str, #[case] ret: &str, #[case] expected: &str) {
    assert_eq!(expand_in(file_src, ret), expected);
}

// A lifetime argument before the type arguments of `Result` is skipped: the
// `Alias<u8>` after it is still found and expanded.
#[rstest]
#[case::lifetime_argument_is_skipped(
    "type Alias<T> = Json<T>;",
    "-> Result<'static, Alias<u8>>",
    "-> Result < 'static , Json < u8 > >"
)]
fn lifetime_argument_before_an_alias_is_skipped(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_in(file_src, ret), expected);
}

// A `::`-rooted path is never an alias itself, so its response positions are
// searched; a lifetime argument there is skipped and does not hide the
// `Alias<u8>` after it. A path with no response position finds nothing.
#[rstest]
#[case::lifetime_before_a_nested_alias("fn h() -> ::std::result::Result<'static, Alias<u8>>", true)]
#[case::json_body_alias("fn h() -> ::axum::Json<Alias<u8>>", true)]
#[case::no_response_position("fn h() -> ::axum::response::Html<String>", false)]
fn rooted_paths_search_their_response_positions(#[case] sig: &str, #[case] expected: bool) {
    let sig: syn::Signature = syn::parse_str(sig).unwrap();
    assert_eq!(needs_alias_expansion(&sig), expected);
}

/// A crate with the given `src/` files, and its `src` directory.
fn crate_with_src(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    for (name, body) in files {
        let path = src.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    crate::schema_macro::file_cache::bump_epoch();
    (dir, src)
}

/// `handler_src`'s `fn handler() {ret}` expanded against the crate under `src`.
fn expand_in_crate(src: &std::path::Path, handler_src: &str, ret: &str) -> String {
    let file: syn::File = syn::parse_str(handler_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn handler() {ret}")).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), Some(src));
    let output = &sig.output;
    quote::quote!(#output).to_string()
}

const CRATE_RESULT: &str = "pub type Result<T, E = AppError> = std::result::Result<Json<T>, E>;";

// A file that never names `Result` gets the prelude's two-argument `Result`:
// the crate's `type Result<T, E>` (declared in another file) does not rewrite
// it, while the one-argument `Result<T>` of the same file still uses the alias.
#[test]
fn prelude_two_argument_result_is_not_rewritten_by_a_crate_alias() {
    let (_dir, src) = crate_with_src(&[("error.rs", CRATE_RESULT)]);
    let handler = "pub async fn ping() {}";
    assert_eq!(
        expand_in_crate(&src, handler, "-> Result<String, AppError>"),
        "-> Result < String , AppError >"
    );
    assert_eq!(
        expand_in_crate(&src, handler, "-> Result<String>"),
        "-> std :: result :: Result < Json < String > , AppError >"
    );
}

// An alias body in another file (`ApiResult` in `v2.rs`, `Result<T, V2Error>`)
// names the prelude `Result` there: it is std's, not the crate's `error.rs` alias.
#[test]
fn prelude_result_in_an_alias_body_is_not_rewritten_by_a_crate_alias() {
    let (_dir, src) = crate_with_src(&[
        ("error.rs", CRATE_RESULT),
        ("v2.rs", "pub type ApiResult<T> = Result<T, V2Error>;"),
    ]);
    assert_eq!(
        expand_in_crate(&src, "use crate::v2::ApiResult;", "-> ApiResult<u8>"),
        "-> Result < u8 , V2Error >"
    );
}

// A two-argument `Result` the handler's file imports from the module that
// declares the alias is the alias: the import is what names it.
#[test]
fn imported_two_argument_result_still_uses_its_crate_alias() {
    let (_dir, src) = crate_with_src(&[("error.rs", CRATE_RESULT)]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use crate::error::Result;",
            "-> Result<String, AppError>"
        ),
        "-> std :: result :: Result < Json < String > , AppError >"
    );
}

// Std's bare two-argument `Result<String, E>` in a file with no import stays as
// written, even when the crate declares an alias of the same name elsewhere.
#[test]
fn crate_wide_alias_leaves_std_result_with_a_custom_error_as_written() {
    let (_dir, src) = crate_with_src(&[("error.rs", CRATE_RESULT)]);
    assert_eq!(
        expand_in_crate(&src, "pub async fn ping() {}", "-> Result<String, Problem>"),
        "-> Result < String , Problem >"
    );
}

// A local glob (`use crate::error::*;`) may bring the crate's two-argument
// `Result` alias into scope, so the handler's `Result<User, AppError>` is the
// alias (no import names it, and the glob is the only way it can be in scope).
#[test]
fn two_argument_result_through_a_local_glob_uses_the_crate_alias() {
    let (_dir, src) = crate_with_src(&[("error.rs", CRATE_RESULT)]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use crate::error::*;
pub async fn get() {}",
            "-> Result<User, AppError>"
        ),
        "-> std :: result :: Result < Json < User > , AppError >"
    );
}

// An external glob (`use axum::response::*;`) is the only other way the name can
// come in, and it is another crate's `Result`: std's two-argument one stays.
#[test]
fn two_argument_result_through_an_external_glob_stays_std() {
    let (_dir, src) = crate_with_src(&[("error.rs", CRATE_RESULT)]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use axum::response::*;
pub async fn get() {}",
            "-> Result<User, AppError>"
        ),
        "-> Result < User , AppError >"
    );
}

// A local glob whose module neither declares nor re-exports `Result` brings
// nothing in: the handler's `Result<User, String>` is std's, and the crate's
// two-argument alias (declared in `error.rs`) does not rewrite it.
#[test]
fn two_argument_result_through_a_glob_without_result_stays_std() {
    let (_dir, src) = crate_with_src(&[
        ("error.rs", CRATE_RESULT),
        ("models.rs", "pub struct User;"),
    ]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use crate::models::*;
pub async fn get() {}",
            "-> Result<User, String>"
        ),
        "-> Result < User , String >"
    );
}

// A local glob whose module re-exports the crate's alias (`pub use
// crate::error::Result;`) does bring it in, so the alias still applies.
#[test]
fn two_argument_result_through_a_glob_reexporting_the_alias_uses_it() {
    let (_dir, src) = crate_with_src(&[
        ("error.rs", CRATE_RESULT),
        ("models.rs", "pub use crate::error::Result;"),
    ]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use crate::models::*;
pub async fn get() {}",
            "-> Result<User, AppError>"
        ),
        "-> std :: result :: Result < Json < User > , AppError >"
    );
}

// With an external glob next to a local glob that does not supply `Result`,
// the external one is what may bring it in: the crate's one-argument alias
// does not rewrite axum's `Result<Json<u8>>`.
#[test]
fn one_argument_result_beside_an_unrelated_local_glob_stays_as_written() {
    let (_dir, src) = crate_with_src(&[
        (
            "error.rs",
            "pub type Result<T> = std::result::Result<T, AppError>;",
        ),
        ("models.rs", "pub struct User;"),
    ]);
    assert_eq!(
        expand_in_crate(
            &src,
            "use crate::models::*;
use axum::response::*;
pub async fn get() {}",
            "-> Result<Json<u8>>"
        ),
        "-> Result < Json < u8 > >"
    );
}

// A const parameter takes its use-site value in the alias body, so an array
// length written through it is the literal the use site gives (`Json<[u8;
// 32]>` documents `minItems` / `maxItems` 32 like the written form). The
// value is paired by position, past any type parameter, and a bare identifier
// (`LEN`, parsed as a type) names a const path.
#[rstest]
#[case::literal_value(
    "pub type Digest<const N: usize> = Json<[u8; N]>;",
    "-> Digest<32>",
    "-> Json < [u8 ; 32] >"
)]
#[case::const_path_value(
    "pub const LEN: usize = 32; pub type Digest<const N: usize> = Json<[u8; N]>;",
    "-> Digest<LEN>",
    "-> Json < [u8 ; LEN] >"
)]
#[case::block_value(
    "pub type Digest<const N: usize> = Json<[u8; N]>;",
    "-> Digest<{ 2 + 4 }>",
    "-> Json < [u8 ; { 2 + 4 }] >"
)]
#[case::paired_past_a_type_parameter(
    "pub type Sized<T, const N: usize> = Json<(T, [u8; N])>;",
    "-> Sized<String, 8>",
    "-> Json < (String , [u8 ; 8]) >"
)]
// Omitted, the const parameter takes its declared default.
#[case::default_when_omitted(
    "pub type Digest<const N: usize = 16> = Json<[u8; N]>;",
    "-> Digest",
    "-> Json < [u8 ; 16] >"
)]
fn const_parameter_takes_its_use_site_value(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_in(file_src, ret), expected);
}

// A cycle entered through a `src/` file (the handler's `use`) and closed
// through the same file's already parsed scope stops at the closing point,
// like a self-nesting alias in the handler's own file: one level, not a
// nesting to the depth bound.
#[test]
fn cross_file_cyclic_alias_stops_at_the_cycle() {
    let (_dir, src) = crate_with_src(&[("error.rs", "pub type Loop = Result<Loop, AppError>;")]);
    assert_eq!(
        expand_in_crate(&src, "use crate::error::Loop;", "-> Loop"),
        "-> Result < Loop , AppError >"
    );
}
