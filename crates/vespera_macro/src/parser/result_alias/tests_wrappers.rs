//! Axum wrapper names (`Json`, `Response`, `Html`, ...) are alias candidates
//! like any other name: a user alias of that name in scope is expanded, while
//! an item imported from another crate is still left as written (sidecar of
//! `result_alias`; `use super::*` semantics).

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

/// A user `Response` alias in a sibling module, imported by the handler, is
/// the type the handler returns (the response documents its `Json` body).
#[rstest]
#[case::sibling_module_import(
    "mod api { pub type Response<T> = Json<Envelope<T>>; } use api::Response;",
    "-> Response<User>",
    "-> Json < Envelope < User > >"
)]
#[case::handler_local_alias(
    "type Response<T> = Json<Vec<T>>;",
    "-> Response<User>",
    "-> Json < Vec < User > >"
)]
#[case::local_json_alias("type Json<T> = Envelope<T>;", "-> Json<User>", "-> Envelope < User >")]
#[case::local_html_alias_in_result(
    "type Html<T> = Json<T>;",
    "-> Result<Html<User>, AppError>",
    "-> Result < Json < User > , AppError >"
)]
fn user_alias_named_like_an_axum_wrapper_expands(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_in(file_src, ret), expected);
}

/// An axum wrapper imported from axum is never a user alias, even when the
/// crate declares one of the same name elsewhere.
#[rstest]
#[case::axum_response_import(
    "use axum::response::Response; mod api { pub type Response<T> = Json<Envelope<T>>; }",
    "-> Response<User>",
    "-> Response < User >"
)]
#[case::axum_json_import(
    "use axum::Json; mod api { pub type Json<T> = Envelope<T>; }",
    "-> Json<User>",
    "-> Json < User >"
)]
#[case::qualified_axum_response(
    "mod api { pub type Response<T> = Json<Envelope<T>>; }",
    "-> axum::response::Response<User>",
    "-> axum :: response :: Response < User >"
)]
fn axum_imported_wrapper_stays_opaque(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_in(file_src, ret), expected);
}
