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

// A lifetime argument before the type arguments is skipped when the response
// positions of `Result` are searched for an alias (the `Alias<u8>` after it
// is still found and expanded).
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

#[test]
fn lifetime_argument_does_not_hide_a_nested_alias() {
    let sig: syn::Signature = syn::parse_str("fn h() -> Result<'static, Alias<u8>>").unwrap();
    assert!(needs_alias_expansion(&sig));
}
