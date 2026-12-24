//! Outward rounding of integer literal bounds past 2^53 (`outward_bound`): an
//! inexact literal never tightens an inclusive `maximum` / `minimum` (sidecar
//! of `schema_attrs`; `use super::*` semantics). And the values a macro writes.

use rstest::rstest;
use syn::parse_quote;

use super::*;
use crate::parser::test_support::{in_group, literals_in_groups};

/// A value that is a fragment of a `macro_rules!` comes in an invisible group,
/// and says what it says written by hand.
#[rstest]
#[case::range("minimum = -5, maximum = 10.5, multiple_of = 0.5")]
#[case::inexact("minimum = 9007199254740993, maximum = 9007199254740993")]
#[case::text(r#"min_length = 1, max_length = 2, pattern = "^a$", format = "email""#)]
#[case::list("min_items = 1, max_items = 2, unique_items = true, dive = true")]
#[case::flags("exclusive_minimum = true, read_only = false, write_only = true, any = false")]
#[case::example_text(r#"example = "text""#)]
#[case::example_integer("example = -3")]
#[case::example_float("example = -2.5")]
#[case::example_flag("example = true")]
#[case::other_keys(r#"name = "N", default = "1", minimum = 1"#)]
fn a_fragment_says_what_its_tokens_say(#[case] list: &str) {
    let list: proc_macro2::TokenStream = list.parse().unwrap();
    let read = |list: proc_macro2::TokenStream| {
        try_extract_schema_constraints(&[parse_quote!(#[schema(#list)])]).unwrap()
    };
    let written = read(list.clone());
    assert!(!written.is_empty());
    for signed in [false, true] {
        assert_eq!(read(literals_in_groups(list.clone(), signed)), written);
    }
}

/// The type of a `$t:ty` is not in a group; parentheses are no literal, whoever
/// writes them.
#[test]
fn the_type_of_a_fragment_and_a_literal_in_parentheses() {
    let ty = in_group(quote::quote!(Vec<u8>));
    let constraints = extract_schema_constraints(&[parse_quote!(#[schema(value_type = #ty)])]);
    let Some(SchemaValueType(syn::Type::Path(path))) = constraints.value_type else {
        panic!("a path");
    };
    assert_eq!(path.path.segments[0].ident, "Vec");
    let number = in_group(quote::quote!((5)));
    let refused = try_extract_schema_constraints(&[parse_quote!(#[schema(minimum = #number)])]);
    let message = refused.unwrap_err().to_string();
    assert_eq!(message, "expected a numeric literal (int or float)");
}

/// Round 44: `9007199254740993` is halfway between two `f64`s and rounds to
/// `9007199254740992`, which is below it: a maximum goes up to the next float,
/// a minimum that rounded up goes down, and an exact value stays.
#[rstest]
#[case::maximum_rounded_down_goes_up(
    "9007199254740993",
    9_007_199_254_740_992.0,
    true,
    9_007_199_254_740_994.0
)]
#[case::minimum_rounded_down_is_looser(
    "9007199254740993",
    9_007_199_254_740_992.0,
    false,
    9_007_199_254_740_992.0
)]
#[case::negative_minimum_rounded_up_goes_down("-9007199254740993", -9_007_199_254_740_992.0, false, -9_007_199_254_740_994.0)]
#[case::negative_maximum_rounded_up_is_looser("-9007199254740993", -9_007_199_254_740_992.0, true, -9_007_199_254_740_992.0)]
#[case::exact_integer_unchanged(
    "9007199254740992",
    9_007_199_254_740_992.0,
    true,
    9_007_199_254_740_992.0
)]
#[case::small_integer_unchanged("5", 5.0, false, 5.0)]
#[case::float_literal_unchanged("1.5", 1.5, true, 1.5)]
#[case::negated_float_unchanged("-2.5", -2.5, false, -2.5)]
// Round 85: a literal past `i128::MAX` (up to `u128::MAX`) is rounded outward
// too: `2^127 + 1` rounds to `2^127`, below it, so a maximum goes up. The
// `from_bits` values are `2^127` (0x47E0..) and `2^128` (0x47F0..).
#[case::maximum_past_i128_max_rounded_down_goes_up(
    "170141183460469231731687303715884105729",
    f64::from_bits(0x47E0_0000_0000_0000),
    true,
    f64::from_bits(0x47E0_0000_0000_0001)
)]
#[case::negative_minimum_past_i128_min_rounded_up_goes_down(
    "-170141183460469231731687303715884105729",
    -f64::from_bits(0x47E0_0000_0000_0000),
    false,
    -f64::from_bits(0x47E0_0000_0000_0001)
)]
#[case::minimum_u128_max_rounded_up_goes_down(
    "340282366920938463463374607431768211455",
    f64::from_bits(0x47F0_0000_0000_0000),
    false,
    f64::from_bits(0x47EF_FFFF_FFFF_FFFF)
)]
#[case::maximum_u128_max_rounded_up_is_looser(
    "340282366920938463463374607431768211455",
    f64::from_bits(0x47F0_0000_0000_0000),
    true,
    f64::from_bits(0x47F0_0000_0000_0000)
)]
#[case::exact_2_pow_127_unchanged(
    "170141183460469231731687303715884105728",
    f64::from_bits(0x47E0_0000_0000_0000),
    true,
    f64::from_bits(0x47E0_0000_0000_0000)
)]
#[case::exact_negative_2_pow_127_unchanged(
    "-170141183460469231731687303715884105728",
    -f64::from_bits(0x47E0_0000_0000_0000),
    false,
    -f64::from_bits(0x47E0_0000_0000_0000)
)]
fn outward_bound_never_tightens_an_inexact_literal(
    #[case] literal: &str,
    #[case] value: f64,
    #[case] upper: bool,
    #[case] expected: f64,
) {
    let expr: Expr = syn::parse_str(literal).unwrap();
    assert_eq!(outward_bound(&expr, value, upper), expected, "{literal}");
}

/// `#[schema(maximum = ..)]` / `minimum = ..` take the same outward rounding.
#[test]
fn schema_maximum_and_minimum_round_outward() {
    let item: syn::ItemStruct = parse_quote! {
        struct Bounded {
            #[schema(maximum = 9007199254740993, minimum = -9007199254740993)]
            value: i64,
        }
    };
    let field = item.fields.iter().next().expect("one field");
    let constraints = extract_schema_constraints(&field.attrs);
    assert_eq!(constraints.maximum, Some(9_007_199_254_740_994.0));
    assert_eq!(constraints.minimum, Some(-9_007_199_254_740_994.0));
}
