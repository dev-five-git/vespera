//! A handler's own type parameter is never a type alias, even where the crate
//! declares an alias of the same name (sidecar of `result_alias`; `use
//! super::*` semantics).

use rstest::rstest;

use super::*;

/// `ret` (a signature's return type) expanded in `file_src`, with whether the
/// expansion reported a change.
fn expand_ret(file_src: &str, sig_src: &str) -> (bool, String) {
    let file: syn::File = syn::parse_str(file_src).unwrap();
    let mut sig: syn::Signature = syn::parse_str(sig_src).unwrap();
    let changed = expand_return_type_alias(&mut sig, None, Some(&file), None);
    let output = &sig.output;
    (changed, quote::quote!(#output).to_string())
}

/// The handler's own `Item` (a generic parameter) stays as written, although
/// the crate declares `type Item = Widget`: no alias applies to it at any
/// position of the return type.
#[rstest]
#[case::bare_json("async fn h<Item: Serialize>() -> Json<Item>")]
#[case::inside_result("fn h<Item>() -> Result<Json<Item>, AppError>")]
#[case::inside_tuple("fn h<Item>() -> (StatusCode, Json<Item>)")]
fn generic_parameter_is_not_expanded_as_an_alias(#[case] sig: &str) {
    let (changed, output) = expand_ret("pub type Item = Widget;", sig);
    assert!(!changed, "{sig}");
    assert!(output.contains("Item"), "{output}");
    assert!(!output.contains("Widget"), "{output}");
}

/// Without the generic parameter the same name is the alias.
#[test]
fn non_generic_name_is_still_expanded() {
    let (changed, output) = expand_ret("pub type Item = Widget;", "fn h() -> Json<Item>");
    assert!(changed);
    assert_eq!(output, "-> Json < Widget >");
}

/// A generic parameter passed to a crate alias is restored after the alias
/// is expanded around it: `Wrap<Item>` documents `Json<Item>`, not `Json<Widget>`.
#[test]
fn generic_parameter_as_alias_argument_is_restored() {
    let (changed, output) = expand_ret(
        "pub type Wrap<T> = Json<T>; pub type Item = Widget;",
        "fn h<Item>() -> Wrap<Item>",
    );
    assert!(changed);
    assert_eq!(output, "-> Json < Item >");
}
