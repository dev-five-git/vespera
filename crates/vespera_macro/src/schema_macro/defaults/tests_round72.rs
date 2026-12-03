//! R72-SMD-L1: a `Decimal` literal is canonicalised by value, not by text, so
//! the exponent (`1e3`) and the explicit sign (`+5`) spell the same default as
//! the plain digits. Malformed or absurd literals are never equal to another
//! spelling (they fall back to the text comparison).

use rstest::rstest;

use super::normalised_decimal;
use super::tests_round65::generated;

#[rstest]
#[case::exponent_integer("1e3", Some("1000"))]
#[case::upper_exponent_integer("1E3", Some("1000"))]
#[case::explicit_plus_sign("+5", Some("5"))]
#[case::negative_exponent_fraction("1.5E-1", Some("0.15"))]
#[case::negative_exponent_small("1e-3", Some("0.001"))]
#[case::exponent_moves_into_fraction("12e-3", Some("0.012"))]
#[case::leading_zeros_before_exponent("0.0015e3", Some("1.5"))]
#[case::leading_zeros_in_whole("00.15", Some("0.15"))]
#[case::plain_fraction_kept("1.5", Some("1.5"))]
#[case::trailing_zeros_of_whole("1000", Some("1000"))]
#[case::negative_fraction_without_whole("-.5", Some("-0.5"))]
#[case::negative_zero("-0", Some("0"))]
#[case::zero_with_exponent("0e5", Some("0"))]
#[case::unparsable_exponent("1e", None)]
#[case::exponent_beyond_limit("1e5000", None)]
#[case::non_digit("1x", None)]
#[case::two_points("1.2.3", None)]
#[case::double_sign("--5", None)]
#[case::sign_only("+", None)]
#[case::point_only(".", None)]
#[case::empty("", None)]
fn normalised_decimal_has_one_spelling_per_value(
    #[case] text: &str,
    #[case] expected: Option<&str>,
) {
    assert_eq!(normalised_decimal(text).as_deref(), expected, "{text}");
}

#[rstest]
#[case::exponent_equal_to_digits(
    "#[sea_orm(default_value = \"1e3\")] #[schema(default = 1000)] pub price: Decimal",
    false
)]
#[case::plus_sign_equal_to_digits(
    "#[sea_orm(default_value = \"+5\")] #[schema(default = 5)] pub price: Decimal",
    false
)]
#[case::negative_exponent_equal_to_fraction(
    "#[sea_orm(default_value = \"1.5E-1\")] #[schema(default = 0.15)] pub price: Decimal",
    false
)]
#[case::exponent_differs_from_digits(
    "#[sea_orm(default_value = \"1e3\")] #[schema(default = 999)] pub price: Decimal",
    true
)]
#[case::unparsable_exponent_differs(
    "#[sea_orm(default_value = \"1e\")] #[schema(default = 1)] pub price: Decimal",
    true
)]
#[case::absurd_exponent_differs(
    "#[sea_orm(default_value = \"1e5000\")] #[schema(default = 1)] pub price: Decimal",
    true
)]
#[case::malformed_digits_differ(
    "#[sea_orm(default_value = \"1.2.3\")] #[schema(default = 1)] pub price: Decimal",
    true
)]
fn decimal_default_canonicalises_exponent_and_sign(#[case] field: &str, #[case] refused: bool) {
    let output = generated(field);
    assert_eq!(
        output.contains("compile_error"),
        refused,
        "{field}: {output}"
    );
}
