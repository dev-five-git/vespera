//! `type_argument_count` counts only the angle-bracketed type arguments.

use rstest::rstest;

use super::*;

#[rstest]
#[case::bare("Result", 0)]
#[case::lifetime_and_types("Result<'static, u8, E>", 2)]
#[case::not_a_path("(u8, u8)", 0)]
fn counts_type_arguments_only(#[case] ty: &str, #[case] expected: usize) {
    let ty: Type = syn::parse_str(ty).unwrap();
    assert_eq!(type_argument_count(&ty), expected);
}

/// A parenthesized last segment (`Fn(u8)`) has no type arguments.
#[test]
fn parenthesized_arguments_are_not_counted() {
    let bound: syn::TraitBound = syn::parse_str("Fn(u8)").unwrap();
    let mut ty: Type = syn::parse_str("Fn").unwrap();
    if let Type::Path(path) = &mut ty {
        path.path = bound.path;
    }
    assert_eq!(type_argument_count(&ty), 0);
}
