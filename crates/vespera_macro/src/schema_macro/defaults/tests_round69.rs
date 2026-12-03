//! R69-SMB1-L1: a documented `#[schema(default)]` that differs from the SeaORM
//! `default_value` is refused only for a field serde fills that default for; a
//! non-primitive field gets no serde default, so nothing is refused for it.
//! R69-SMB1-L2: a SQL-function default's documented date-time is compared as
//! the instant it names (`+00:00` and `Z` are one value).

use std::collections::HashMap;

use rstest::rstest;

use super::instant::rfc3339_instant;
use crate::metadata::StructMetadata;
use crate::schema_macro::{SchemaTypeInput, generate_schema_type_code};

/// The generated `Dto` of a `Model` whose only field is `field`.
fn generated(field: &str) -> String {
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

/// R69-SMB1-L1: the enum has no serde default, so its differing documented
/// value is the user's own and compiles (it was refused before R69).
#[test]
fn non_parseable_field_with_a_differing_documented_default_is_not_refused() {
    let output = generated(
        "#[sea_orm(default_value = \"Active\")] #[schema(default = \"Draft\")] pub status: Status",
    );
    assert!(!output.contains("compile_error"), "{output}");
    assert!(!output.contains("differs"), "{output}");
}

#[rstest]
// R69-SMB1-L2: the same instant, spelled two ways.
#[case::utc_offset_spelling_equal(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T00:00:00+00:00\")] pub t: DateTimeUtc",
    false
)]
#[case::zoned_offset_equal(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T01:00:00+01:00\")] pub t: DateTimeWithTimeZone",
    false
)]
#[case::fraction_zeros_equal(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T00:00:00.000Z\")] pub t: DateTimeUtc",
    false
)]
#[case::lowercase_zulu_equal(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01t00:00:00z\")] pub t: DateTimeUtc",
    false
)]
#[case::fraction_differs(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T00:00:00.5Z\")] pub t: DateTimeUtc",
    true
)]
#[case::offset_instant_differs(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T01:00:00+00:00\")] pub t: DateTimeUtc",
    true
)]
#[case::impossible_date_differs(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-02-29T00:00:00Z\")] pub t: DateTimeUtc",
    true
)]
#[case::naive_text_differs(
    "#[sea_orm(default_value = \"NOW()\")] #[schema(default = \"1970-01-01T00:00:00\")] pub t: DateTimeUtc",
    true
)]
fn sql_function_date_time_compares_as_an_instant(#[case] field: &str, #[case] refused: bool) {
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

#[rstest]
#[case::utc("1970-01-01T00:00:00Z", Some((0, "")))]
#[case::lowercase_t_and_zulu("1970-01-01t00:00:00z", Some((0, "")))]
#[case::space_separator("1970-01-01 00:00:00-01:00", Some((3_600, "")))]
#[case::offset_east("1970-01-01T01:00:00+01:00", Some((0, "")))]
#[case::fraction_trailing_zeros_trimmed("1970-01-01T00:00:00.120+00:00", Some((0, "12")))]
#[case::leap_day_2000("2000-02-29T00:00:00z", Some((951_782_400, "")))]
#[case::thirty_day_month("2001-04-30T00:00:00Z", Some((988_588_800, "")))]
#[case::impossible_leap_day_1900("1900-02-29T00:00:00Z", None)]
#[case::impossible_leap_day_1970("1970-02-29T00:00:00Z", None)]
#[case::impossible_thirty_day_month("2001-04-31T00:00:00Z", None)]
#[case::month_thirteen("1970-13-01T00:00:00Z", None)]
#[case::hour_24("1970-01-01T24:00:00Z", None)]
#[case::minute_60("1970-01-01T00:60:00Z", None)]
#[case::second_60("1970-01-01T00:00:60Z", None)]
#[case::no_offset("1970-01-01T00:00:00", None)]
#[case::no_fraction_digits("1970-01-01T00:00:00.Z", None)]
#[case::offset_without_colon("1970-01-01T00:00:00+0100", None)]
#[case::offset_hour_24("1970-01-01T00:00:00+24:00", None)]
#[case::offset_minute_60("1970-01-01T00:00:00+01:60", None)]
#[case::offset_bad_sign("1970-01-01T00:00:00*01:00", None)]
#[case::offset_not_digits("1970-01-01T00:00:00+01:0x", None)]
#[case::trailing_text("1970-01-01T00:00:00Zx", None)]
#[case::bad_date_separator("1970/01/01T00:00:00Z", None)]
#[case::bad_time_separator("1970-01-01T00-00-00Z", None)]
#[case::bad_separator_letter("1970-01-01X00:00:00Z", None)]
#[case::non_digit("197a-01-01T00:00:00Z", None)]
#[case::date_only("1970-01-01", None)]
#[case::not_ascii_at_the_end("1970-01-01T00:00:00\u{e9}", None)]
fn rfc3339_reads_the_instant_a_text_names(
    #[case] text: &str,
    #[case] expected: Option<(i64, &str)>,
) {
    assert_eq!(
        rfc3339_instant(text),
        expected.map(|(seconds, fraction)| (seconds, fraction.to_string()))
    );
}
