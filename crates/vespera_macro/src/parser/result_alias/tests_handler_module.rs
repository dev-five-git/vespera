//! A handler's alias is looked up in the module it is declared in, found from
//! its position, when another module declares a fn of the same name (sidecar
//! of `result_alias`; `use super::*` semantics).

use super::*;

const SIBLINGS: &str = "mod v1 { pub type ApiResult<T> = Result<Json<T>, V1Err>; \
    pub async fn list() -> ApiResult<User> { todo!() } } \
    mod v2 { pub type ApiResult<T> = Result<Json<T>, V2Err>; \
    pub async fn list() -> ApiResult<User> { todo!() } }";

/// The return type of the handler `list` of `file_src`, expanded with
/// `module` as its module.
fn expand_list(file_src: &str, module: Option<&[String]>) -> String {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn list() -> ApiResult<User>").unwrap();
    expand_return_type_alias_in(&mut sig, None, Some(&file), None, module);
    let output = &sig.output;
    quote::quote!(#output).to_string()
}

#[test]
fn a_handler_takes_the_alias_of_its_own_module() {
    let v2 = ["v2".to_string()];
    let v1 = ["v1".to_string()];
    assert!(expand_list(SIBLINGS, Some(&v2[..])).contains("V2Err"));
    assert!(expand_list(SIBLINGS, Some(&v1[..])).contains("V1Err"));
}

/// Without a position the name finds the first declaration (the legacy rule),
/// and a position naming a module that does not declare the handler falls back
/// to it too.
#[test]
fn no_position_or_a_module_without_the_handler_finds_the_first_by_name() {
    let elsewhere = ["v3".to_string()];
    assert!(expand_list(SIBLINGS, None).contains("V1Err"));
    assert!(expand_list(SIBLINGS, Some(&elsewhere[..])).contains("V1Err"));
}

#[test]
fn the_top_level_handler_is_not_taken_for_a_module_one() {
    let src = "pub type ApiResult<T> = Result<Json<T>, TopErr>; \
        mod v2 { pub type ApiResult<T> = Result<Json<T>, V2Err>; \
        pub async fn list() -> ApiResult<User> { todo!() } } \
        pub async fn list() -> ApiResult<User> { todo!() }";
    let top: [String; 0] = [];
    assert!(expand_list(src, Some(&top[..])).contains("TopErr"));
    let v2 = ["v2".to_string()];
    assert!(expand_list(src, Some(&v2[..])).contains("V2Err"));
}
