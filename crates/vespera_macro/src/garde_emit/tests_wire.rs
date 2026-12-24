//! Validation follows the wire: skipped / flattened fields, every `Option`
//! layer, exact bounds read like the parsed constraints, and the documented
//! (`f64`) value of a bound.
use rstest::rstest;

use super::range_unsatisfiable::f32_bound;
use super::*;

fn emit(src: &str) -> String {
    super::tests::emit(&syn::parse_str(src).unwrap()).to_string()
}

/// A skipped field gets no check (serde fills its default); a flattened one
/// keeps the parent's path (no segment of its own).
#[test]
fn skipped_fields_are_not_validated_and_flatten_keeps_the_path() {
    let out = emit(
        "struct S { #[serde(skip)] #[schema(min_length = 1)] a: String, \
         #[serde(skip_deserializing)] #[schema(minimum = 1)] b: u32, \
         #[serde(flatten)] #[schema(dive)] c: Page, \
         #[schema(min_length = 1)] d: String, #[schema(dive)] e: Page }",
    );
    assert_eq!(out.matches("apply").count(), 1, "{out}");
    assert!(
        out.contains("__validation :: field (__garde_report , __garde_path , \"d\" ,"),
        "{out}"
    );
    assert!(
        !out.contains("\"a\"") && !out.contains("\"b\"") && !out.contains("\"c\""),
        "{out}"
    );
    assert!(
        out.contains(
            "validate_into (& self . c , __garde_user_ctx , __garde_path , __garde_report"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "validate_into (& self . e , __garde_user_ctx , & mut :: vespera :: __validation :: nested (__garde_path , \"e\") , __garde_report"
        ),
        "{out}"
    );
}

/// A struct whose only runtime rules sit on skipped fields still gets the
/// (empty) `Validate` impl: `Validated<Json<S>>` requires it, and dropping it
/// broke compiling payloads that had compiled before.
#[test]
fn skipped_runtime_rule_only_struct_emits_an_empty_impl() {
    let out = emit("struct S { #[serde(skip)] #[schema(min_length = 1)] a: String }");
    assert!(
        out.contains("impl :: vespera :: __validation :: garde :: Validate for S"),
        "{out}"
    );
    assert!(!out.contains("\"a\""), "{out}");
}

/// An integer field whose declared interval holds no value (`minimum` above
/// `maximum`, a fractional pair rounding inward) is a compile error, not a
/// range rule that rejects every value (round-39 MR2-L3).
#[rstest]
#[case::integer_literals(
    "struct S { #[schema(minimum = 5, maximum = 3)] n: i32 }",
    "`minimum` (5) is above `maximum` (3)"
)]
#[case::rounded_fractions(
    "struct S { #[schema(minimum = 2.5, maximum = 2.7)] n: i32 }",
    "`minimum` (3) is above `maximum` (2)"
)]
fn empty_integer_range_is_a_compile_error(#[case] src: &str, #[case] message: &str) {
    let out = emit(src);
    assert!(
        out.contains("compile_error") && out.contains(message),
        "{out}"
    );
}

/// Satisfiable declarations stay quiet: an equal pair, and a fractional pair
/// that still leaves an integer (`2.5..3.5` is `3..=3`). An equal pair is
/// satisfiable on every numeric kind, floats and aliases included (R83-MR2-M1).
#[rstest]
#[case::equal_literals("struct S { #[schema(minimum = 3, maximum = 3)] n: i32 }")]
#[case::fractions_leave_an_integer("struct S { #[schema(minimum = 2.5, maximum = 3.5)] n: i32 }")]
#[case::equal_floats("struct S { #[schema(minimum = 2.5, maximum = 2.5)] f: f64 }")]
#[case::equal_f32("struct S { #[schema(minimum = 0.1, maximum = 0.1)] f: f32 }")]
#[case::equal_alias_literals("struct S { #[schema(minimum = 3, maximum = 3)] n: Count }")]
#[case::equal_length("struct S { #[schema(min_length = 3, max_length = 3)] s: String }")]
#[case::equal_items("struct S { #[schema(min_items = 3, max_items = 3)] v: Vec<u8> }")]
fn satisfiable_integer_ranges_emit_no_error(#[case] src: &str) {
    let out = emit(src);
    assert!(!out.contains("compile_error"), "{out}");
}

/// A float range whose ends cross is a compile error, as the integer one is
/// (R83-MR2-M1); so is an alias pair of two integer literals that cross. An
/// alias pair with a fractional end is compile-time unknowable: it crosses only
/// once rounded to the field type, and that is the runtime `range_inverted`
/// guard (tested below), not a compile error. An `f32` pair is compared after its inward rounding:
/// `1.00000001` and `1.00000002` both round to `1.0`, and the minimum then
/// steps up past the maximum. Only a declared pair that crosses gets the
/// "is above" message; a pair that crosses only once rounded names the rounding
/// (the declared ends are equal or in order, so "above" would be false).
#[rstest]
#[case::f64_literals(
    "struct S { #[schema(minimum = 2.5, maximum = 2.0)] f: f64 }",
    "`minimum` (2.5) is above `maximum` (2) for the field type `f64`"
)]
#[case::f32_literals(
    "struct S { #[schema(minimum = 2.5, maximum = 2.0)] f: f32 }",
    "`minimum` (2.5) is above `maximum` (2) for the field type `f32`"
)]
#[case::f32_rounded_past_each_other(
    "struct S { #[schema(minimum = 1.00000001, maximum = 1.00000002)] f: f32 }",
    "`minimum` (1.00000001) and `maximum` (1.00000002) leave no `f32` value between them once rounded"
)]
#[case::f32_equal_pair_rounds_past_itself(
    "struct S { #[schema(minimum = 16777217, maximum = 16777217)] f: f32 }",
    "`minimum` (16777217) and `maximum` (16777217) leave no `f32` value between them once rounded"
)]
#[case::alias_literals(
    "struct S { #[schema(minimum = 5, maximum = 3)] n: Count }",
    "`minimum` (5) is above `maximum` (3), so no value satisfies the range"
)]
#[case::alias_negative_literals(
    "struct S { #[schema(minimum = -1, maximum = -3)] n: Count }",
    "`minimum` (-1) is above `maximum` (-3), so no value satisfies the range"
)]
fn inverted_float_and_alias_ranges_are_compile_errors(#[case] src: &str, #[case] message: &str) {
    let out = emit(src);
    assert!(
        out.contains("compile_error") && out.contains(message),
        "{out}"
    );
}

/// `f32_bound` mirrors the emitter's `f32` bound: the nearest `f32` when its
/// shortest decimal is the written bound, else that value stepped inward. Both
/// sides and both outcomes of the inward step are reached.
#[rstest]
#[case::round_trips_keeps_nearest(0.1, Bound::Min, 0.1_f32)]
#[case::min_steps_up_past_nearest(16_777_217.0, Bound::Min, 16_777_218.0_f32)]
#[case::min_keeps_nearest_above(16_777_215.5, Bound::Min, 16_777_216.0_f32)]
#[case::max_steps_down_past_nearest(16_777_215.5, Bound::Max, 16_777_215.0_f32)]
#[case::max_keeps_nearest_below(16_777_217.0, Bound::Max, 16_777_216.0_f32)]
fn f32_bound_rounds_inward_when_the_decimal_does_not_round_trip(
    #[case] value: f64,
    #[case] bound: Bound,
    #[case] expected: f32,
) {
    assert!(
        f32_bound(value, bound).to_bits() == expected.to_bits(),
        "{value}"
    );
}

/// A direct `f32` bound rounds inward (round-27 coordinator item): the nearest
/// `f32` to `16777217` is `16777216`, which would admit a value the bound
/// forbids, so the minimum steps up and the maximum steps down. `f64` keeps
/// the bound as written.
#[test]
fn f32_bounds_round_inward_and_f64_bounds_do_not() {
    let min = emit("struct S { #[schema(minimum = 16777217)] f: f32 }");
    assert!(min.contains("Some (16777218f32)"), "{min}");
    let max = emit("struct S { #[schema(maximum = 16777217)] f: f32 }");
    assert!(max.contains("Some (16777216f32)"), "{max}");
    let f64_min = emit("struct S { #[schema(minimum = 16777217)] f: f64 }");
    assert!(f64_min.contains("Some (16777217f64)"), "{f64_min}");
}

/// A direct `f32` bound whose shortest decimal is the written value keeps the
/// nearest `f32` (round-27 regression): `0.1` must stay `0.1f32`, not step to
/// the neighbouring `f32` (which would reject the advertised minimum).
#[test]
fn f32_bound_with_a_round_tripping_decimal_is_kept_exactly() {
    let max = emit("struct S { #[schema(maximum = 0.1)] f: f32 }");
    assert!(max.contains("Some (0.1f32)"), "{max}");
}

/// Maximum and minimum bounds that round to `u64::MAX` / `i64::MAX`'s float
/// image (2^64 / 2^63) are the integer maximum only for a MAXIMUM; a MINIMUM
/// there admits no value of the type and is a "does not fit" error.
#[rstest]
#[case::u64_max_at_2_pow_64(18_446_744_073_709_551_616.0, Bound::Max, "u64", true)]
#[case::u64_min_at_2_pow_64(18_446_744_073_709_551_616.0, Bound::Min, "u64", false)]
#[case::i64_min_at_2_pow_63(9_223_372_036_854_775_808.0, Bound::Min, "i64", false)]
#[case::i64_max_at_2_pow_63(9_223_372_036_854_775_808.0, Bound::Max, "i64", true)]
#[case::u128_max_at_2_pow_128(
    340_282_366_920_938_463_463_374_607_431_768_211_456.0,
    Bound::Max,
    "u128",
    true
)]
#[case::u128_min_at_2_pow_128(
    340_282_366_920_938_463_463_374_607_431_768_211_456.0,
    Bound::Min,
    "u128",
    false
)]
fn float_bound_at_the_integer_edge_is_max_only(
    #[case] value: f64,
    #[case] bound: Bound,
    #[case] kind: &str,
    #[case] accepted: bool,
) {
    let out = numeric_some(Some(value), None, bound, Some(kind));
    assert_eq!(out.is_ok(), accepted, "{out:?}");
    if let Ok(tokens) = out {
        assert!(tokens.to_string().contains(kind), "{tokens}");
    }
}

/// An `f32` bound beyond the `f32` range casts to an infinity, which would
/// reject every finite value (or accept every one): a compile error in the
/// integer path's "does not fit" wording, for either bound (round-37 MR2-L2).
#[rstest]
#[case::minimum_beyond_f32_max(1e300, Bound::Min, "minimum")]
#[case::maximum_below_f32_min(-1e300, Bound::Max, "maximum")]
// Just past the range: the nearest `f32` is still `f32::MAX`, so only the
// written bound is out of range (R55-MR2-L1).
#[case::minimum_just_past_f32_max(3.402_823_48e38, Bound::Min, "minimum")]
#[case::maximum_just_past_f32_min(-3.402_823_48e38, Bound::Max, "maximum")]
fn f32_bound_beyond_its_range_does_not_fit(
    #[case] value: f64,
    #[case] bound: Bound,
    #[case] key: &str,
) {
    let err = numeric_some(Some(value), None, bound, Some("f32")).unwrap_err();
    assert!(err.starts_with(&format!("`{key} = ")), "{err}");
    assert!(
        err.ends_with(&format!(
            "does not fit the field type `f32` (range {}..={})",
            f32::MIN,
            f32::MAX
        )),
        "{err}"
    );
}

/// The largest finite `f32` bound still emits (only the overflow is refused).
#[test]
fn f32_bound_at_f32_max_still_emits() {
    let tokens = numeric_some(Some(f64::from(f32::MAX)), None, Bound::Max, Some("f32"))
        .expect("f32::MAX fits the field type");
    assert!(tokens.to_string().contains("f32"), "{tokens}");
}

/// A generic struct whose only runtime rule sits on a skipped field gets the
/// empty impl with its generics (round-27 macrorest-1 L2), not the
/// "generic types" compile error: serde never reads that field.
#[test]
fn skipped_runtime_rule_on_generic_struct_emits_an_empty_generic_impl() {
    let out = emit("struct W<T> { #[serde(skip)] #[schema(minimum = 1)] n: i32, v: T }");
    assert!(!out.contains("compile_error"), "{out}");
    assert!(
        out.contains("impl < T > :: vespera :: __validation :: garde :: Validate for W < T >"),
        "{out}"
    );
}

/// A struct with no runtime rule at all gets no impl.
#[test]
fn struct_without_runtime_rules_emits_no_impl() {
    let out = emit("struct S { #[schema(description = \"x\")] a: String }");
    assert!(out.is_empty(), "{out}");
}

/// Every `Option` layer is peeled before its rule runs: `Option<Option<i32>>`
/// is checked on the inner `i32`, so the rule never sees an `Option`.
#[test]
fn nested_option_peels_every_layer_before_the_rule() {
    let out = emit("struct S { #[schema(minimum = 0.5)] f: Option<Option<i32>> }");
    assert_eq!(out.matches("= & self . f {").count(), 1, "{out}");
    assert_eq!(out.matches("= __garde_value {").count(), 1, "{out}");
    assert!(
        out.contains("apply (__garde_value , (:: std :: option :: Option :: Some (1i32)"),
        "{out}"
    );
}

/// A `#[serde(transparent)]` struct's field is the struct itself on the
/// wire: its rules keep the parent's path.
#[test]
fn transparent_struct_field_keeps_the_parent_path() {
    let out =
        emit("#[serde(transparent)] struct Email { #[schema(format = \"email\")] value: String }");
    assert_eq!(
        out.matches("__validation :: flattened (").count(),
        1,
        "{out}"
    );
    assert!(!out.contains("\"value\""), "{out}");
}

/// The rendered `(min, max)` range bounds of one field.
#[rstest]
#[case::nested_option("#[schema(minimum = 0.5)] f: Option<Option<i32>>", "Some (1i32)")]
#[case::alias_exact(
    "#[schema(maximum = 3)] f: Count",
    "Some (< _ as :: vespera :: __validation :: RangeBound > :: exact_within (3 , 3f64 , false))"
)]
#[case::alias_past_2_pow_53(
    "#[schema(minimum = 9007199254740993)] f: UserId",
    "Some (< _ as :: vespera :: __validation :: RangeBound > :: exact_within (9007199254740993 , 9007199254740992f64 , true))"
)]
#[case::alias_unreachable_guard(
    "#[schema(minimum = 300.5, maximum = 3)] f: Small",
    "range_unsatisfiable (& self . f , :: std :: option :: Option :: Some (300.5f64) , :: std :: option :: Option :: None)"
)]
#[case::alias_fraction(
    "#[schema(maximum = 2.5)] f: Count",
    "Some (< _ as :: vespera :: __validation :: RangeBound > :: max (2.5f64))"
)]
#[case::alias_fraction_min(
    "#[schema(minimum = 0.5)] f: Count",
    "Some (< _ as :: vespera :: __validation :: RangeBound > :: min (0.5f64))"
)]
#[case::past_2_pow_53(
    "#[schema(minimum = 9007199254740993)] f: i64",
    "Some (9007199254740992i64)"
)]
#[case::negative_min_is_the_documented_outward_bound(
    "#[schema(minimum = -9007199254740993)] f: i64",
    "Some (- 9007199254740994i64)"
)]
#[case::max_past_2_pow_53_is_the_documented_outward_bound(
    "#[schema(maximum = 9007199254740993)] f: i64",
    "Some (9007199254740994i64)"
)]
#[case::min_past_2_pow_53_is_the_documented_outward_bound(
    "#[schema(minimum = 9007199254740995)] f: i64",
    "Some (9007199254740994i64)"
)]
#[case::negative_max_loosens(
    "#[schema(maximum = -9007199254740993)] f: i64",
    "Some (- 9007199254740992i64)"
)]
#[case::i64_max_clamped(
    "#[schema(maximum = 9223372036854775807)] f: i64",
    "Some (9223372036854775807i64)"
)]
#[case::i64_min(
    "#[schema(minimum = -9223372036854775808)] f: i64",
    "Some (- 9223372036854775808i64)"
)]
#[case::u64_max_clamped(
    "#[schema(maximum = 18446744073709551615)] f: u64",
    "Some (18446744073709551615u64)"
)]
#[case::u64_float_max_is_the_integer_max(
    "#[schema(maximum = 18446744073709551615.0)] f: u64",
    "Some (18446744073709551615u64)"
)]
#[case::i64_float_max_is_the_integer_max(
    "#[schema(maximum = 9223372036854775807.0)] f: i64",
    "Some (9223372036854775807i64)"
)]
#[case::value_type_attr_not_stale(
    "#[schema(minimum = 9007199254740993)] #[schema(value_type = Vec<u8>, minimum = 3)] f: i64",
    "Some (3i64)"
)]
#[case::last_attr_wins(
    "#[schema(minimum = 9007199254740993)] #[schema(minimum = 2.5)] f: i64",
    "Some (3i64)"
)]
#[case::group_and_flag(
    "#[schema(dive, foo(bar), name = \"x\", minimum = 7)] f: u8",
    "Some (7u8)"
)]
fn range_bounds_follow_the_document(#[case] field: &str, #[case] expected: &str) {
    let out = emit(&format!("struct S {{ {field} }}"));
    assert!(out.contains(expected), "{out}");
}

/// A bound `f64` cannot hold (`1e400` parses to infinity) is a spanned
/// error of the `#[schema]` parser, so no validator is ever emitted for it.
#[rstest]
#[case::float_field("#[schema(maximum = 1e400)] f: f64")]
#[case::unknown_type("#[schema(minimum = -1e400)] f: Count")]
fn non_finite_bound_is_a_compile_error(#[case] field: &str) {
    let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {field} }}")).unwrap();
    let attrs = &item.fields.iter().next().unwrap().attrs;
    let err = crate::parser::schema::schema_attrs::try_extract_schema_constraints(attrs)
        .expect_err("non-finite bound");
    assert!(err.to_string().contains("must be a finite number"), "{err}");
}

/// An integer literal wider than `i128` (the literal an alias of `f64` takes)
/// is not emitted as an `i128` literal, which rustc rejects as out of range:
/// the documented `f64` bound goes through `RangeBound::min` / `max` instead,
/// and is checked by `range_unsatisfiable` like a fractional one (`minimum =
/// 2e38` on a `u8` alias would otherwise saturate to an admitted `255`).
#[rstest]
#[case::positive_min(
    "#[schema(minimum = 200000000000000000000000000000000000000)] f: Ratio",
    "min"
)]
#[case::negative_max(
    "#[schema(maximum = -200000000000000000000000000000000000000)] f: Ratio",
    "max"
)]
fn literal_wider_than_i128_on_an_alias_uses_the_f64_path(#[case] field: &str, #[case] call: &str) {
    let out = emit(&format!("struct S {{ {field} }}"));
    assert!(out.contains(&format!("RangeBound > :: {call} (")), "{out}");
    assert!(!out.contains("exact_within"), "{out}");
    assert!(out.contains("range_unsatisfiable"), "{out}");
}

/// The unsatisfiable check is emitted only when a bound takes the `f64` path:
/// an `i128`-sized literal bound keeps its exact literal and no check, so a
/// pair of exact literals emits none and a wide literal on either side emits
/// one guard for the field. Each interval holds values (`2e38..=3e38`, `5..=3e38`),
/// so these pin the guard, not the new crossing-bounds compile error.
#[rstest]
#[case::both_exact("#[schema(minimum = 5, maximum = 7)] f: Ratio", 0)]
#[case::wide_min(
    "#[schema(minimum = 200000000000000000000000000000000000000, maximum = 300000000000000000000000000000000000000)] f: Ratio",
    1
)]
#[case::wide_max(
    "#[schema(minimum = 5, maximum = 300000000000000000000000000000000000000)] f: Ratio",
    1
)]
fn only_the_f64_path_bound_is_range_checked(#[case] field: &str, #[case] checks: usize) {
    let out = emit(&format!("struct S {{ {field} }}"));
    assert_eq!(out.matches("range_unsatisfiable").count(), checks, "{out}");
}

/// An alias pair whose documented ends cross once rounded to the field type
/// (`2.5..2.7` on an integer alias is `3..=2`) gets the `range_inverted` guard
/// ahead of the range rule. Only an alias with both bounds gets it: a known
/// numeric type is checked at compile time, and a one-sided bound has no pair.
#[rstest]
#[case::fractional_pair("#[schema(minimum = 2.5, maximum = 2.7)] f: Count", 1)]
#[case::literal_and_fraction("#[schema(minimum = 2, maximum = 2.7)] f: Count", 1)]
#[case::one_sided("#[schema(minimum = 2.5)] f: Count", 0)]
#[case::known_type("#[schema(minimum = 2.5, maximum = 3.5)] f: u32", 0)]
fn inverted_guard_only_for_an_aliased_pair(#[case] field: &str, #[case] checks: usize) {
    let out = emit(&format!("struct S {{ {field} }}"));
    assert_eq!(out.matches("range_inverted").count(), checks, "{out}");
}

/// The checks before an alias field's range rule, in the order their errors have: a value
/// that is not finite, a bound no value of the type reaches, a pair that crosses once
/// rounded. A known float has the first one, a known integer none.
#[rstest]
#[case::alias("Count", &["non_finite", "range_unsatisfiable", "range_inverted", "range :: apply"])]
#[case::float("f64", &["non_finite", "range :: apply"])]
#[case::integer("i32", &["range :: apply"])]
fn what_is_refused_before_the_range_rule(#[case] ty: &str, #[case] order: &[&str]) {
    let out = emit(&format!(
        "struct S {{ #[schema(minimum = 2.5, maximum = 3.5)] f: {ty} }}"
    ));
    let mut found: Vec<(usize, &str)> = [
        "non_finite",
        "range_unsatisfiable",
        "range_inverted",
        "range :: apply",
    ]
    .into_iter()
    .filter_map(|check| Some((out.find(check)?, check)))
    .collect();
    found.sort_unstable();
    let found: Vec<&str> = found.into_iter().map(|(_, check)| check).collect();
    assert_eq!(found, order, "{out}");
    assert_eq!(
        out.matches("refused_first").count(),
        order.len() - 1,
        "{out}"
    );
    assert_eq!(out.matches("__validation :: field (").count(), 1, "{out}");
}

/// A field without a check is borrowed once, so the impl reads the whole value (no
/// `dead_code` warning for a field the crate reads nowhere else); a checked one is not.
#[rstest]
#[case::all_checked("#[schema(minimum = 1)] a: u8", "")]
#[case::no_rule(
    "#[schema(minimum = 1)] a: u8, r#type: u8, #[schema(unique_items)] c: Vec<u8>",
    "let _ = (& self . r#type , & self . c ,) ;"
)]
#[case::skipped_by_serde(
    "a: u8, #[serde(skip)] #[schema(minimum = 1)] b: u8",
    "let _ = (& self . a , & self . b ,) ;"
)]
fn an_unchecked_field_is_read(#[case] fields: &str, #[case] reads: &str) {
    let out = emit(&format!("struct S {{ {fields} }}"));
    let (_, body) = out.split_once("garde :: Report ,) {").unwrap();
    assert_eq!(body.contains("let _"), !reads.is_empty(), "{out}");
    assert!(body.trim_start().starts_with(reads), "{out}");
}

/// Every token of the body is the derive's own: a lint of the user's crate has no span to
/// report, so the impl needs no `allow` (E0453 in a crate that forbids the lint), and no
/// field is bound to a name of its own (a constant of that name would be the pattern).
#[test]
fn no_token_of_the_body_is_the_users() {
    fn positions(tokens: TokenStream, found: &mut Vec<(String, usize, usize)>) {
        for token in tokens {
            let start = token.span().start();
            match token {
                proc_macro2::TokenTree::Group(group) => positions(group.stream(), found),
                other => found.push((other.to_string(), start.line, start.column)),
            }
        }
    }
    let src = "struct S {\n #[schema(min_length = 1, pattern = \"^a\", format = \"email\")]\n a: String,\n #[schema(minimum = 1, maximum = 9.5)]\n b: Option<Option<Count>>,\n #[schema(dive, min_items = 1)]\n r#type: Vec<Page>,\n max: u8\n}";
    let emitted = super::tests::emit(&syn::parse_str(src).unwrap());
    let text = emitted.to_string();
    assert!(
        !text.contains("allow") && !text.contains("let Self"),
        "{text}"
    );
    let item: syn::ItemImpl = syn::parse2(emitted).unwrap();
    let mut found = Vec::new();
    positions(quote::ToTokens::to_token_stream(&item.items[1]), &mut found);
    assert!(found.len() > 100, "{found:?}");
    let own = {
        let start = Span::call_site().start();
        (start.line, start.column)
    };
    let users: Vec<_> = found
        .iter()
        .filter(|(_, line, column)| (*line, *column) != own)
        .collect();
    assert!(users.is_empty(), "{users:?}");
}
