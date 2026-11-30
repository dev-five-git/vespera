//! Raw-identifier spellings (`r#Json`, `r#ApiResult`, `mod r#v2`) name the
//! same alias, wrapper and module as their plain spellings (sidecar of
//! `result_alias`; `use super::*` semantics preserved).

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

/// The module segment of a qualified alias is matched by its unraw'd name
/// whether the module or the use site spells it raw.
#[rstest]
#[case::raw_module_declaration(
    "mod r#v2 { pub type ApiResult<T> = Result<Json<T>, AppError>; }",
    "-> v2::ApiResult<User>",
    "-> Result < Json < User > , AppError >"
)]
#[case::raw_module_use_site(
    "mod v2 { pub type ApiResult<T> = Result<Json<T>, AppError>; }",
    "-> r#v2::ApiResult<User>",
    "-> Result < Json < User > , AppError >"
)]
#[case::raw_alias_declaration(
    "pub type r#ApiResult<T> = Result<Json<T>, AppError>;",
    "-> ApiResult<User>",
    "-> Result < Json < User > , AppError >"
)]
#[case::raw_alias_use_site(
    "pub type ApiResult<T> = Result<Json<T>, AppError>;",
    "-> r#ApiResult<User>",
    "-> Result < Json < User > , AppError >"
)]
#[case::raw_result_position(
    "type Created<T> = Json<T>;",
    "-> r#Result<Created<User>, AppError>",
    "-> r#Result < Json < User > , AppError >"
)]
#[case::raw_wrapper_named_alias("type Json = Bad;", "-> r#Json", "-> Bad")]
fn raw_identifiers_match_their_plain_spelling(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_in(file_src, ret), expected);
}

/// `alias_candidate` names the alias by its unraw'd ident, so a raw `Result`
/// with one argument is the alias candidate a plain `Result<T>` is.
#[test]
fn raw_single_argument_result_is_an_alias_candidate() {
    let ty: Type = syn::parse_str("r#Result<u8>").unwrap();
    assert_eq!(alias_candidate(&ty).as_deref(), Some("Result"));
}
