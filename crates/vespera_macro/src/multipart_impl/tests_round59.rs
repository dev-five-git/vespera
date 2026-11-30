//! Round-59 multipart fixes: a nested repeated / optional shape (`Option<Vec<T>>`,
//! `Vec<Option<T>>`, ...) is refused with a spanned error naming the supported
//! forms, not rustc's E0277 on a `Vec<T>` parser (R59-SMB0-L1).

use rstest::rstest;

use super::process_derive;

#[rstest]
#[case::option_of_vec("Option<Vec<FieldData<NamedTempFile>>>")]
#[case::vec_of_option("Vec<Option<String>>")]
#[case::option_of_option("Option<Option<String>>")]
#[case::vec_of_vec("Vec<Vec<String>>")]
fn nested_repeated_or_optional_shapes_are_refused(#[case] ty: &str) {
    let input: syn::DeriveInput =
        syn::parse_str(&format!("struct MyForm {{ pub parts: {ty} }}")).unwrap();
    let code = process_derive(&input).to_string();
    assert!(code.contains("compile_error"), "{ty}: {code}");
    assert!(code.contains("is not supported"), "{ty}: {code}");
    assert!(!code.contains("TryFromFieldWithState"), "{ty}: {code}");
}

/// The supported shapes keep compiling: `Vec<T>` and `Option<T>` are the
/// repeated and optional parts, and `Option<FieldData<T>>` nests no wrapper.
#[rstest]
#[case::vec("Vec<String>")]
#[case::option("Option<String>")]
#[case::option_field_data("Option<FieldData<NamedTempFile>>")]
fn supported_shapes_are_not_refused(#[case] ty: &str) {
    let input: syn::DeriveInput =
        syn::parse_str(&format!("struct MyForm {{ pub parts: {ty} }}")).unwrap();
    let code = process_derive(&input).to_string();
    assert!(!code.contains("is not supported"), "{ty}: {code}");
    assert!(!code.contains("compile_error"), "{ty}: {code}");
}
