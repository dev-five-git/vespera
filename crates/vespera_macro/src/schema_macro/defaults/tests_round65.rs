//! R65-SMD-L1: a field's unconditional `#[schema(default)]` value must be the
//! SeaORM literal the serde default fills (`default_value`), or the DTO is a
//! compile error: the documented default would be one serde never applies.

use std::collections::HashMap;

use rstest::rstest;

use crate::metadata::StructMetadata;
use crate::schema_macro::{SchemaTypeInput, generate_schema_type_code};

/// The generated `Dto` of a `Model` whose only field is `field`.
pub(super) fn generated(field: &str) -> String {
    let definition = format!("pub struct Model {{ {field} }}");
    let storage: HashMap<String, StructMetadata> =
        [StructMetadata::new("Model".to_string(), definition)]
            .into_iter()
            .map(|metadata| (metadata.name.clone(), metadata))
            .collect();
    let input: SchemaTypeInput = syn::parse2(quote::quote!(Dto from Model)).unwrap();
    generate_schema_type_code(&input, &storage)
        .unwrap()
        .0
        .to_string()
}

#[rstest]
#[case::integer_differs(
    "#[sea_orm(default_value = 5)] #[schema(default = 7)] pub n: i32",
    true
)]
#[case::string_differs(
    "#[sea_orm(default_value = \"draft\")] #[schema(default = \"published\")] pub s: String",
    true
)]
#[case::integer_equal(
    "#[sea_orm(default_value = 5)] #[schema(default = 5)] pub n: i32",
    false
)]
#[case::string_equal(
    "#[sea_orm(default_value = \"draft\")] #[schema(default = \"draft\")] pub s: String",
    false
)]
#[case::bare_marker_documents_the_serde_default(
    "#[sea_orm(default_value = 5)] #[schema(nullable)] pub n: i32",
    false
)]
#[case::bare_default_flag_documents_the_serde_default(
    "#[sea_orm(default_value = 5)] #[schema(default)] pub n: i32",
    false
)]
// R66-SMD-M1: both sides are normalised the same way, so equal values compile
// whatever the spelling (`-2` was `- 2` on the documented side).
#[case::negative_equal(
    "#[sea_orm(default_value = -2)] #[schema(default = -2)] pub n: i32",
    false
)]
#[case::digit_separator_equal(
    "#[sea_orm(default_value = 1_000)] #[schema(default = 1_000)] pub n: i32",
    false
)]
#[case::hex_equal(
    "#[sea_orm(default_value = 0x10)] #[schema(default = 16)] pub n: i32",
    false
)]
#[case::suffix_equal(
    "#[sea_orm(default_value = 5u32)] #[schema(default = 5)] pub n: u32",
    false
)]
// A documented value that is no literal (a path) is its tokens, which differ.
#[case::non_literal_differs(
    "#[sea_orm(default_value = 5)] #[schema(default = FIVE)] pub n: i32",
    true
)]
#[case::negative_differs(
    "#[sea_orm(default_value = -2)] #[schema(default = 2)] pub n: i32",
    true
)]
// R66-SMD-L1: a `value_type = <generic>` item does not hide the `default`.
#[case::default_after_generic_value_type(
    "#[sea_orm(default_value = 5)] #[schema(value_type = Vec<i32>, default = 7)] pub n: i32",
    true
)]
#[case::generic_value_type_equal(
    "#[sea_orm(default_value = 5)] #[schema(value_type = Vec<i32>, default = 5)] pub n: i32",
    false
)]
// R74-SMD-L1: `-0.0` and `0.0` are one f64 value (IEEE equal), so the
// documented zero compiles whichever sign the SeaORM literal carries.
#[case::float_negative_zero_equal(
    "#[sea_orm(default_value = -0.0)] #[schema(default = 0.0)] pub n: f64",
    false
)]
#[case::float_zero_equal_negative_zero(
    "#[sea_orm(default_value = 0.0)] #[schema(default = -0.0)] pub n: f32",
    false
)]
// R67-SM1-L1: a float field's two spellings of one number are one value, so
// the equal values compile whatever the digits (`5.0` kept its written digits).
#[case::float_integral_spelling_equal(
    "#[sea_orm(default_value = 5.0)] #[schema(default = 5)] pub n: f64",
    false
)]
#[case::float_trailing_zero_equal(
    "#[sea_orm(default_value = 0.70)] #[schema(default = 0.7)] pub n: f64",
    false
)]
#[case::float_exponent_equal(
    "#[sea_orm(default_value = 1e3)] #[schema(default = 1000)] pub n: f32",
    false
)]
#[case::float_really_differs(
    "#[sea_orm(default_value = 5.0)] #[schema(default = 5.5)] pub n: f64",
    true
)]
// A string field keeps its text: `1e3` and `1000` are two strings.
#[case::string_exponent_text_differs(
    "#[sea_orm(default_value = \"1e3\")] #[schema(default = \"1000\")] pub s: String",
    true
)]
// R68-SMK-1: a SQL-function default (`NOW()`) and an implicit primary key
// fill the type's own value (epoch / 0), so a documented value that differs
// is refused the same way as a literal one.
#[case::sql_function_default_differs(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"2020-01-01T00:00:00Z\")] pub t: DateTimeUtc",
    true
)]
#[case::sql_function_default_epoch_equal(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T00:00:00Z\")] pub t: DateTimeUtc",
    false
)]
#[case::sql_function_default_local_refused(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"2020-01-01T00:00:00Z\")] pub t: DateTimeLocal",
    true
)]
#[case::primary_key_differs("#[sea_orm(primary_key)] #[schema(default = 5)] pub id: i32", true)]
#[case::primary_key_zero_equal("#[sea_orm(primary_key)] #[schema(default = 0)] pub id: i32", false)]
#[case::primary_key_bare_marker("#[sea_orm(primary_key)] #[schema(default)] pub id: i32", false)]
fn documented_default_must_be_the_sea_orm_literal(#[case] field: &str, #[case] refused: bool) {
    let output = generated(field);
    assert_eq!(
        output.contains("compile_error"),
        refused,
        "{field}: {output}"
    );
    if refused {
        assert!(output.contains("differs"), "{output}");
    }
}

// R71-SMD-L1: a `Decimal` documented and SeaORM literal are compared by value,
// so two spellings of one decimal (`5` / `5.0`, `0.70` / `0.7`, `0` / `0.0`)
// are one default; a different value is still refused.
#[rstest]
#[case::decimal_integral_spelling_equal(
    "#[sea_orm(default_value = \"5\")] #[schema(default = 5.0)] pub price: Decimal",
    false
)]
#[case::decimal_trailing_zero_equal(
    "#[sea_orm(default_value = \"0.70\")] #[schema(default = 0.7)] pub price: Decimal",
    false
)]
#[case::decimal_zero_spelling_equal(
    "#[sea_orm(default_value = \"0\")] #[schema(default = 0.0)] pub price: Decimal",
    false
)]
#[case::decimal_negative_zero_equal(
    "#[sea_orm(default_value = \"-0\")] #[schema(default = 0.0)] pub price: Decimal",
    false
)]
#[case::decimal_fraction_differs(
    "#[sea_orm(default_value = \"0.5\")] #[schema(default = 0.25)] pub price: Decimal",
    true
)]
#[case::decimal_primary_key_zero_equal(
    "#[sea_orm(primary_key)] #[schema(default = 0.0)] pub id: Decimal",
    false
)]
#[case::decimal_primary_key_differs(
    "#[sea_orm(primary_key)] #[schema(default = 1.0)] pub id: Decimal",
    true
)]
fn decimal_default_compares_by_value(#[case] field: &str, #[case] refused: bool) {
    let output = generated(field);
    assert_eq!(
        output.contains("compile_error"),
        refused,
        "{field}: {output}"
    );
}
