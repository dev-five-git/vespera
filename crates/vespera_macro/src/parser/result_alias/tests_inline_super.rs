//! `super::X` from a handler in an inline module: the parent's own struct /
//! enum `X` is the return type, so a same-named alias declared elsewhere in
//! the file is unrelated (sidecar of `result_alias`; `use super::*` semantics).

use rstest::rstest;

use super::*;

/// Expands the return type of `fn list` (inside `mod users`) of `file_src`.
fn expand_list(file_src: &str, ret: &str) -> String {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str(&format!("fn list() {ret}")).unwrap();
    let output = &sig.output;
    let before = quote::quote!(#output).to_string();
    let changed = expand_return_type_alias(&mut sig, None, Some(&file), None);
    let output = &sig.output;
    let after = quote::quote!(#output).to_string();
    assert_eq!(changed, after != before, "{file_src} {ret}");
    after
}

/// The parent's struct `ApiResponse` is the return type; `other`'s alias of
/// the same name is not, whether or not it sits in the parent itself.
#[rstest]
#[case::parent_struct_beats_other_module_alias(
    "pub struct ApiResponse<T>(pub T); mod other { pub type ApiResponse<T> = Result<Json<T>, OtherErr>; } mod users { pub fn list() {} }",
    "-> super::ApiResponse<u8>",
    "-> super :: ApiResponse < u8 >"
)]
#[case::parent_struct_in_outer_module(
    "mod outer { pub struct ApiResponse<T>(pub T); pub mod users { pub fn list() {} } } mod other { pub type ApiResponse<T> = Result<Json<T>, OtherErr>; }",
    "-> super::ApiResponse<u8>",
    "-> super :: ApiResponse < u8 >"
)]
#[case::parent_alias_still_expands(
    "pub type ApiResponse<T> = Result<Json<T>, AppErr>; mod other { pub type ApiResponse<T> = Result<Json<T>, OtherErr>; } mod users { pub fn list() {} }",
    "-> super::ApiResponse<u8>",
    "-> Result < Json < u8 > , AppErr >"
)]
fn super_names_the_parent_struct(
    #[case] file_src: &str,
    #[case] ret: &str,
    #[case] expected: &str,
) {
    assert_eq!(expand_list(file_src, ret), expected);
}
