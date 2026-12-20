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

/// `fn_module` finds a handler by its name whether the fn or the call site
/// spells it raw: the route's `handler` ident is raw for `fn r#handler`.
#[rstest]
#[case::raw_fn_raw_lookup("mod inner { pub fn r#handler() {} }", "r#handler")]
#[case::plain_fn_raw_lookup("mod inner { pub fn handler() {} }", "r#handler")]
#[case::raw_fn_plain_lookup("mod inner { pub fn r#handler() {} }", "handler")]
fn fn_module_matches_raw_and_plain_handler_names(#[case] file_src: &str, #[case] name: &str) {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let name: syn::Ident = syn::parse_str(name).unwrap();
    assert_eq!(
        fn_module(&file.items, &crate::parser::ident_text(&name)),
        Some(vec!["inner".to_string()])
    );
}

/// `alias_candidate` names the alias by its unraw'd ident, so a raw `Result`
/// with one argument is the alias candidate a plain `Result<T>` is.
#[test]
fn raw_single_argument_result_is_an_alias_candidate() {
    let ty: Type = syn::parse_str("r#Result<u8>").unwrap();
    assert_eq!(alias_candidate(&ty).as_deref(), Some("Result"));
}

/// A raw inline module (`mod r#api`) scopes its own alias: the handler `list`
/// in it expands the module's `ApiResult`, not the crate's top-level one
/// (R59-P2-L2).
#[test]
fn raw_inline_module_scopes_its_own_alias() {
    let file: syn::File = syn::parse_str(
        "type ApiResult<T> = Result<Json<T>, RootErr>; \
         mod r#api { pub type ApiResult<T> = Result<Json<T>, ApiErr>; \
         pub fn list() -> ApiResult<u8> { todo!() } }",
    )
    .unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn list() -> ApiResult<u8>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, Some(&file), None));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Result < Json < u8 > , ApiErr >"
    );
}

/// A generic parameter spelled raw (`fn h<r#Item>() -> Json<Item>`) shadows
/// the file's `Item` alias the same way the plain spelling does: the body
/// keeps the parameter, it is not expanded to `Widget` (R59-P4-L4 (b)).
#[rstest]
#[case::plain_parameter("fn h<Item>() -> Json<Item>")]
#[case::raw_parameter("fn h<r#Item>() -> Json<Item>")]
fn generic_parameter_shadows_the_alias_in_either_spelling(#[case] src: &str) {
    let file: syn::File = syn::parse_str("pub type Item = Widget;").unwrap();
    let mut sig: syn::Signature = syn::parse_str(src).unwrap();
    expand_return_type_alias(&mut sig, None, Some(&file), None);
    let output = &sig.output;
    let rendered = quote::quote!(#output).to_string();
    assert!(!rendered.contains("Widget"), "{rendered}");
}
