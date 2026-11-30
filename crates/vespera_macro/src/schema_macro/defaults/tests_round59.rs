//! Round-59 literal-default fix: a non-finite float literal (`NaN`, `inf`,
//! `-inf`, or one overflowing `f32` / `f64`) is refused at expansion instead of
//! advertised as a string schema default (R59-SMB1-L1).

use super::*;

#[rstest::rstest]
#[case::f32_nan("f32", "NaN")]
#[case::f64_nan("f64", "NaN")]
#[case::f32_inf("f32", "inf")]
#[case::f64_neg_inf("f64", "-inf")]
#[case::f32_overflow("f32", "1e400")]
#[case::f64_overflow("f64", "1e400")]
fn validate_literal_default_refuses_a_non_finite_float(
    #[case] type_name: &str,
    #[case] value: &str,
) {
    let ty: syn::Type = syn::parse_str(type_name).unwrap();
    let err = validate_literal_default(value, &ty).unwrap_err();
    assert!(err.contains("not a finite number"), "{err}");
    assert!(err.contains(&format!("`{type_name}`")), "{err}");
}

#[rstest::rstest]
#[case::f32("f32", "-1.5e3")]
#[case::f64("f64", "0.7")]
fn validate_literal_default_keeps_a_finite_float(#[case] type_name: &str, #[case] value: &str) {
    let ty: syn::Type = syn::parse_str(type_name).unwrap();
    assert!(validate_literal_default(value, &ty).is_ok(), "{value}");
}
