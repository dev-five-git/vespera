use std::collections::{HashMap, HashSet};

use proc_macro2::{Delimiter, Group, TokenTree};
use rstest::rstest;
use vespera_core::schema::Schema;

use super::*;
use crate::parser::schema::parse_struct_to_schema;

/// The `value` property schema of `struct S { <field_src> }`, as pretty JSON.
fn field_json(field_src: &str) -> String {
    let struct_item: syn::ItemStruct =
        syn::parse_str(&format!("struct S {{ {field_src} }}")).unwrap();
    let known: HashSet<String> = std::iter::once("User".to_string()).collect();
    let schema: Schema =
        parse_struct_to_schema(&struct_item, &known, &HashMap::<String, String>::new());
    let property = &schema.properties.as_ref().unwrap()["value"];
    serde_json::to_string_pretty(property).unwrap()
}

#[rstest]
#[case::length_chars(
    "length_chars",
    "#[garde(length(chars, min = 2, max = 20))] value: String"
)]
#[case::length_chars_equal(
    "length_chars_equal",
    "#[garde(length(chars, equal = 2))] value: String"
)]
#[case::length_simple_min_one(
    "length_simple_min_one",
    "#[garde(length(min = 1, max = 50))] value: String"
)]
#[case::length_explicit_simple(
    "length_explicit_simple",
    "#[garde(length(simple, min = 1))] value: String"
)]
#[case::length_bytes_skipped(
    "length_bytes_skipped",
    "#[garde(length(bytes, min = 3, max = 9))] value: String"
)]
#[case::length_const_skipped(
    "length_const_skipped",
    "#[garde(length(chars, min = MIN))] value: String"
)]
#[case::length_vec_items(
    "length_vec_items",
    "#[garde(length(min = 1, max = 3))] value: Vec<String>"
)]
#[case::length_vec_non_simple(
    "length_vec_non_simple",
    "#[garde(length(chars, min = 1))] value: Vec<String>"
)]
#[case::length_map_properties(
    "length_map_properties",
    "#[garde(length(min = 1, max = 4))] value: HashMap<String, i32>"
)]
#[case::range_int("range_int", "#[garde(range(min = 18, max = 120))] value: i32")]
#[case::range_equal("range_equal", "#[garde(range(equal = 5))] value: i64")]
#[case::range_negative_float("range_negative_float", "#[garde(range(min = -1.5))] value: f64")]
#[case::range_const_skipped(
    "range_const_skipped",
    "#[garde(range(min = LOW, max = 9))] value: i32"
)]
#[case::range_tightens_type_bound(
    "range_tightens_type_bound",
    "#[garde(range(min = 5))] value: u32"
)]
#[case::range_keeps_tighter_type_bound(
    "range_keeps_tighter_type_bound",
    "#[garde(range(min = -5))] value: u128"
)]
#[case::email("email", "#[garde(email)] value: String")]
#[case::url("url", "#[garde(url)] value: String")]
#[case::ipv4("ipv4", "#[garde(ipv4)] value: String")]
#[case::ipv6("ipv6", "#[garde(ipv6)] value: String")]
#[case::ip("ip", "#[garde(ip)] value: String")]
#[case::pattern("pattern", r#"#[garde(pattern(r"^[A-Z]{2}$"))] value: String"#)]
#[case::pattern_static_skipped("pattern_static_skipped", "#[garde(pattern(RE))] value: String")]
#[case::prefix_suffix_contains(
    "prefix_suffix_contains",
    r#"#[garde(prefix("a.b"), suffix("(x)"), contains("$^|?*+[]{}\\"))] value: String"#
)]
#[case::ascii("ascii", "#[garde(ascii)] value: String")]
#[case::optional_string(
    "optional_string",
    "#[garde(length(chars, min = 1), email)] value: Option<String>"
)]
#[case::inner_vec_items(
    "inner_vec_items",
    r##"#[garde(length(min = 1), inner(length(chars, max = 8), prefix("#")))] value: Vec<String>"##
)]
#[case::inner_array_items("inner_array_items", "#[garde(inner(ascii))] value: [String; 2]")]
#[case::inner_option_value(
    "inner_option_value",
    "#[garde(inner(length(chars, min = 1)))] value: Option<String>"
)]
#[case::inner_option_vec(
    "inner_option_vec",
    "#[garde(inner(length(min = 1), inner(range(max = 9))))] value: Option<Vec<u8>>"
)]
#[case::inner_ref_items_skipped(
    "inner_ref_items_skipped",
    "#[garde(inner(length(min = 1)))] value: Vec<User>"
)]
#[case::inner_no_target(
    "inner_no_target",
    "#[garde(inner(length(chars, min = 1)))] value: String"
)]
// Round 11: garde's `Inner` impls for `Box<[T]>` / `&[T]`.
#[case::inner_boxed_slice_items(
    "inner_boxed_slice_items",
    "#[garde(inner(length(chars, max = 8)))] value: Box<[String]>"
)]
#[case::inner_slice_ref_items(
    "inner_slice_ref_items",
    "#[garde(inner(length(chars, max = 8)))] value: &'a [String]"
)]
#[case::inner_box_non_slice_no_target(
    "inner_box_non_slice_no_target",
    "#[garde(inner(length(chars, max = 8)))] value: Box<String>"
)]
#[case::inner_map_no_target(
    "inner_map_no_target",
    "#[garde(inner(length(chars, max = 8)))] value: HashMap<String, String>"
)]
#[case::inner_ref_non_slice_no_target(
    "inner_ref_non_slice_no_target",
    "#[garde(inner(length(chars, max = 8)))] value: &'a String"
)]
// Round 11: one `length` rule per mode; every rule's bounds apply.
#[case::length_per_mode(
    "length_per_mode",
    "#[garde(length(chars, min = 2, max = 10), length(bytes, max = 40))] value: String"
)]
#[case::length_per_mode_tightest(
    "length_per_mode_tightest",
    "#[garde(length(min = 1), length(chars, max = 10))] #[garde(length(chars, min = 3), length(utf16, max = 4))] value: String"
)]
#[case::length_per_mode_vec(
    "length_per_mode_vec",
    "#[garde(length(min = 1, max = 5), length(bytes, max = 2))] value: Vec<u8>"
)]
// Round 11: a Rust-only `regex` construct has no ECMA-262 reading.
#[case::pattern_rust_only_skipped(
    "pattern_rust_only_skipped",
    r#"#[garde(pattern(r"(?i)^abc$"), prefix("x"))] value: String"#
)]
#[case::ref_field_skipped("ref_field_skipped", "#[garde(length(min = 1))] value: User")]
#[case::bool_field_skipped("bool_field_skipped", "#[garde(email)] value: bool")]
#[case::skipped_rules(
    "skipped_rules",
    "#[garde(alphanumeric, required, credit_card, phone_number, skip, dive, matches(other), \
     custom(|v: &String, _: &()| Ok(())), code = \"x\", length(chars, max = 4))] value: String"
)]
#[case::malformed_attr_ignored(
    "malformed_attr_ignored",
    "#[garde(email)] #[garde(ascii, length(min))] value: String"
)]
#[case::explicit_wins(
    "explicit_wins",
    r#"#[schema(min_length = 5, pattern = "^x", format = "hostname")]
       #[garde(length(chars, min = 2, max = 10), email, prefix("y"), suffix("z"))]
       value: String"#
)]
#[case::explicit_numeric_wins(
    "explicit_numeric_wins",
    "#[schema(maximum = 3)] #[garde(range(min = 1, max = 9))] value: i32"
)]
#[case::explicit_items_wins(
    "explicit_items_wins",
    "#[schema(min_items = 2)] #[garde(length(min = 1, max = 5))] value: Vec<i32>"
)]
#[case::explicit_wins_inner_option(
    "explicit_wins_inner_option",
    r#"#[schema(pattern = "^[a-z]+$", format = "hostname")]
       #[garde(inner(prefix("ab"), ip))]
       value: Option<String>"#
)]
#[case::any_skips_garde(
    "any_skips_garde",
    "#[schema(any)] #[garde(length(min = 1))] value: HashMap<String, i32>"
)]
fn garde_rules_reflect_into_field_schema(#[case] name: &str, #[case] field_src: &str) {
    insta::assert_snapshot!(format!("garde_rules_{name}"), field_json(field_src));
}

/// `(minimum, maximum)` of the `value` property of `struct S { <field_src> }`.
fn numeric_bounds(field_src: &str) -> (Option<f64>, Option<f64>) {
    let struct_item: syn::ItemStruct =
        syn::parse_str(&format!("struct S {{ {field_src} }}")).unwrap();
    let known: HashSet<String> = HashSet::new();
    let schema = parse_struct_to_schema(&struct_item, &known, &HashMap::<String, String>::new());
    let SchemaRef::Inline(property) = &schema.properties.as_ref().unwrap()["value"] else {
        panic!("inline numeric property");
    };
    (property.minimum, property.maximum)
}

/// Several `range` rules all apply at runtime, so the schema documents the
/// tightest literal bound; a non-literal bound leaves the earlier one alone.
#[rstest]
#[case::repeated_minimum_keeps_larger(
    "#[garde(range(min = 18))] #[garde(range(min = 5))] value: i32",
    (Some(18.0), None)
)]
#[case::repeated_maximum_keeps_smaller(
    "#[garde(range(max = 10))] #[garde(range(max = 20))] value: i32",
    (None, Some(10.0))
)]
#[case::non_literal_keeps_earlier_minimum(
    "#[garde(range(min = 18))] #[garde(range(min = LOW))] value: i32",
    (Some(18.0), None)
)]
#[case::non_literal_then_literal(
    "#[garde(range(min = LOW))] #[garde(range(min = 18, max = 30))] value: i32",
    (Some(18.0), Some(30.0))
)]
#[case::overflowing_minimum_is_not_documented("#[garde(range(min = 1e999))] value: f64", (None, None))]
#[case::overflowing_maximum_keeps_finite(
    "#[garde(range(max = 9))] #[garde(range(max = -1e999))] value: f64",
    (None, Some(9.0))
)]
// Round 44: an integer literal past 2^53 is rounded outward (a maximum up, a
// minimum down), so the documented bound never excludes the Rust bound's value.
#[case::integer_maximum_rounds_up(
    "#[garde(range(max = 9007199254740993))] value: i64",
    (None, Some(9_007_199_254_740_994.0))
)]
#[case::integer_minimum_rounded_down_is_looser(
    "#[garde(range(min = 9007199254740993))] value: u64",
    (Some(9_007_199_254_740_992.0), None)
)]
#[case::negative_integer_minimum_rounds_down(
    "#[garde(range(min = -9007199254740993))] value: i64",
    (Some(-9_007_199_254_740_994.0), None)
)]
#[case::integer_equal_rounds_both_ways(
    "#[garde(range(equal = 9007199254740993))] value: i64",
    (Some(9_007_199_254_740_992.0), Some(9_007_199_254_740_994.0))
)]
#[case::exact_integer_maximum_unchanged(
    "#[garde(range(max = 9007199254740992))] value: i64",
    (None, Some(9_007_199_254_740_992.0))
)]
// Round 85: a u128 literal past `i128::MAX` rounds to `2^127`, below it; the
// maximum goes up one float (`from_bits(0x47E0..01)`, `2^127 + 2^75`).
#[case::integer_maximum_past_i128_max_rounds_up(
    "#[garde(range(max = 170141183460469231731687303715884105729))] value: u128",
    (Some(0.0), Some(f64::from_bits(0x47E0_0000_0000_0001)))
)]
fn repeated_range_rules_document_the_tightest_bound(
    #[case] field_src: &str,
    #[case] expected: (Option<f64>, Option<f64>),
) {
    assert_eq!(numeric_bounds(field_src), expected);
}

#[rstest]
#[case::lower_raises(Some(1), None, Some(5), true, Some(5))]
#[case::lower_keeps_tighter(Some(9), None, Some(5), true, Some(9))]
#[case::upper_lowers(Some(9), None, Some(5), false, Some(5))]
#[case::upper_keeps_tighter(Some(3), None, Some(5), false, Some(3))]
#[case::equal_bound(Some(5), None, Some(5), true, Some(5))]
#[case::unset(None, None, Some(5), false, Some(5))]
#[case::explicit_blocks(Some(1), Some(2), Some(5), true, Some(1))]
#[case::nothing_derived(Some(1), None, None, true, Some(1))]
fn tighten_cases(
    #[case] current: Option<usize>,
    #[case] explicit: Option<usize>,
    #[case] derived: Option<usize>,
    #[case] lower_bound: bool,
    #[case] expected: Option<usize>,
) {
    let mut slot = current;
    tighten(&mut slot, explicit, derived, lower_bound);
    assert_eq!(slot, expected);
}

#[test]
fn unrelated_attributes_yield_no_rules() {
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[serde(rename = "x")]
            #[schema(min_length = 1)]
            value: String,
        }
    );
    let field = item.fields.iter().next().unwrap();
    assert_eq!(extract_garde_rules(&field.attrs), GardeRules::default());
}

#[test]
fn escape_regex_escapes_every_syntax_character() {
    assert_eq!(
        escape_regex(r"a\^$.|?*+()[]{}-/#"),
        r"a\\\^\$\.\|\?\*\+\(\)\[\]\{\}-/#"
    );
}

#[rstest]
#[case::plain(r"^[A-Z]{2}\d+$", true)]
#[case::non_capturing(r"(?:ab)+", true)]
#[case::named_ecma(r"(?<year>\d{4})", true)]
#[case::lookahead(r"(?=a)(?!b)", true)]
#[case::unicode_class(r"\p{L}+", true)]
#[case::escaped_backslash(r"\\A", true)]
// Round 13: inside a class Rust nests `[..]` and reads `&&` / `--` / `~~`
// as set operations and a leading `]` as a literal; ECMA-262 does not.
#[case::nested_class(r"[[a]]", false)]
#[case::intersection(r"^[a-z&&[^aeiou]]+$", false)]
#[case::intersection_flat(r"[a-z&&b]", false)]
#[case::difference(r"[a-z--b]", false)]
#[case::symmetric_difference(r"[a-z~~b]", false)]
#[case::leading_bracket(r"[]a]", false)]
#[case::negated_leading_bracket(r"[^]a]", false)]
#[case::escaped_brackets_in_class(r"[\[\]]+", true)]
#[case::class_then_class(r"[a-][b]&&--~~", true)]
#[case::group_in_class(r"[(?i)]", true)]
// Unbalanced constructs are not valid in either dialect: never documented.
#[case::unclosed_class(r"[a", false)]
#[case::trailing_backslash(r"a\", false)]
#[case::trailing_open_paren(r"a(", false)]
#[case::lone_close_paren(r"a)", false)]
#[case::unclosed_brace(r"a{2,", false)]
#[case::balanced_group(r"(a|b)+", true)]
#[case::non_capturing_group(r"(?:ab)+", true)]
#[case::escaped_paren(r"\(a\)", true)]
#[case::paren_in_class(r"[()]", true)]
#[case::inline_flag(r"(?i)abc", false)]
#[case::flag_group(r"(?x: a b )", false)]
#[case::negated_flag(r"(?-i)abc", false)]
#[case::rust_named(r"(?P<y>\d)", false)]
#[case::start_of_text(r"\Aabc", false)]
#[case::end_of_text(r"abc\z", false)]
#[case::hex_brace(r"\x{41}", false)]
#[case::hex_plain(r"\x41", true)]
#[case::one_letter_property(r"\pL", false)]
#[case::posix_class(r"[[:alpha:]]", false)]
// Round 14: more Rust-only escapes, and a `}` that closes no `{`.
#[case::word_start(r"\<foo", false)]
#[case::word_end(r"foo\>", false)]
#[case::word_boundary_brace(r"\b{start}foo", false)]
#[case::word_boundary_plain(r"\bfoo\b", true)]
#[case::long_unicode_escape(r"\U0001F600", false)]
#[case::unicode_brace(r"\u{1F600}", false)]
#[case::unicode_plain(r"\u0041", true)]
#[case::bell(r"\a", false)]
#[case::lone_close_brace(r"a}", false)]
#[case::quantifier_braces(r"a{2,3}b{4}", true)]
#[case::close_brace_in_class(r"[}]", true)]
#[case::escaped_close_brace(r"a\}", true)]
// Round 15: escapes are an allowlist (Rust accepts any escaped punctuation,
// `u` mode only syntax characters, `/` and in a class `-`), a `]` outside a
// class, and `\p{..}` names ECMA-262 spells differently.
#[case::escaped_dash(r"^\d{3}\-\d{4}$", false)]
#[case::escaped_dash_in_class(r"[a\-z]", true)]
#[case::escaped_hash(r"\#", false)]
#[case::escaped_tilde(r"\~", false)]
#[case::escaped_colon(r"\:", false)]
#[case::escaped_quote(r#"\""#, false)]
#[case::escaped_underscore(r"\_", false)]
#[case::escaped_space(r"\ ", false)]
#[case::escaped_letter(r"\e", false)]
#[case::escaped_syntax(r"\^\$\\\.\*\+\?\(\)\[\]\{\}\|\/", true)]
#[case::control_escapes(r"\n\r\t\f\v\d\D\w\W\s\S\B", true)]
#[case::lone_close_bracket(r"a]", false)]
#[case::script_lone(r"\p{Greek}", false)]
#[case::script_keyed(r"\p{sc=Greek}\P{Script_Extensions=Old_Italic}", true)]
#[case::script_lowercase(r"\p{sc=greek}", false)]
#[case::script_colon(r"\p{sc:Greek}", false)]
#[case::category_long(r"[\p{Uppercase_Letter}\P{Nd}]", true)]
#[case::category_keyed(r"\p{gc=Lu}", true)]
#[case::category_keyed_unknown(r"\p{gc=Greek}", false)]
#[case::category_loose(r"\p{lu}", false)]
#[case::binary_property(r"\p{White_Space}\p{Alpha}", true)]
#[case::unknown_key(r"\p{Block=Basic_Latin}", false)]
#[case::unclosed_property(r"\p{L", false)]
// Round 18: Rust skips whitespace inside a counted repetition; ECMA-262 reads
// only `digits[,[digits]]` there.
#[case::brace_spaces(r"a{ 5 }", false)]
#[case::brace_space_after_comma(r"^\d{3, 4}$", false)]
#[case::brace_open_range(r"a{2,}", true)]
#[case::brace_leading_comma(r"a{,5}", false)]
#[case::brace_two_commas(r"a{1,2,3}", false)]
#[case::brace_letter(r"a{x}", false)]
// Round 20: an empty `{}` holds no count, which is not a valid quantifier
// (the `u`-mode ECMA-262 grammar rejects it, and so does the regex crate).
#[case::brace_empty(r"a{}", false)]
#[case::brace_comma_only(r"a{,}", false)]
fn ecma_compatible_patterns(#[case] pattern: &str, #[case] expected: bool) {
    assert_eq!(is_ecma_compatible(pattern), expected, "{pattern}");
}

/// Every format rule garde applies is documented: the first one is the
/// schema's `format` (`ip`: `anyOf`), each further one an `allOf` member.
#[rstest]
#[case::email_then_url(
    "#[garde(email, url)] value: String",
    serde_json::json!({"type": "string", "format": "email", "allOf": [{"format": "uri"}]})
)]
#[case::url_then_email_ipv6(
    "#[garde(url, email, ipv6)] value: String",
    serde_json::json!({"type": "string", "format": "uri", "allOf": [
        {"format": "email"},
        {"format": "ipv6"}
    ]})
)]
#[case::every_kind_as_member(
    "#[garde(ipv6, ip, ipv4, url)] value: String",
    serde_json::json!({"type": "string", "format": "ipv6", "allOf": [
        {"anyOf": [{"format": "ipv4"}, {"format": "ipv6"}]},
        {"format": "ipv4"},
        {"format": "uri"}
    ]})
)]
// An outer rule already set `format`: the `Option<T>` inner rule's formats
// are members too (garde enforces both), not dropped.
#[case::outer_then_inner_option(
    "#[garde(email, inner(url))] value: Option<String>",
    serde_json::json!({"anyOf": [{"type": "string", "format": "email", "allOf": [{"format": "uri"}]}, {"type": "null"}]})
)]
#[case::outer_attr_then_inner_option(
    "#[garde(email)] #[garde(inner(url))] value: Option<String>",
    serde_json::json!({"anyOf": [{"type": "string", "format": "email", "allOf": [{"format": "uri"}]}, {"type": "null"}]})
)]
fn repeated_format_rules_are_all_documented(
    #[case] field_src: &str,
    #[case] expected: serde_json::Value,
) {
    let property: serde_json::Value = serde_json::from_str(&field_json(field_src)).unwrap();
    assert_eq!(property, expected);
}

/// `(min_length, minimum)` of the `value` property of `item`.
fn length_and_minimum(item: &syn::ItemStruct) -> (Option<usize>, Option<f64>) {
    let schema = parse_struct_to_schema(
        item,
        &HashSet::<String>::new(),
        &HashMap::<String, String>::new(),
    );
    let SchemaRef::Inline(property) = &schema.properties.as_ref().unwrap()["value"] else {
        panic!("inline property");
    };
    (property.min_length, property.minimum)
}

/// A parenthesised garde bound documents the same value as the bare literal.
#[rstest]
#[case::length_paren("#[garde(length(chars, min = (2)))] value: String", (Some(2), None))]
#[case::length_double_paren("#[garde(length(chars, min = ((2))))] value: String", (Some(2), None))]
#[case::range_paren("#[garde(range(min = (2)))] value: i32", (None, Some(2.0)))]
#[case::range_negated_paren("#[garde(range(min = -(2)))] value: i32", (None, Some(-2.0)))]
fn parenthesised_garde_bounds_are_documented(
    #[case] field_src: &str,
    #[case] expected: (Option<usize>, Option<f64>),
) {
    let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {field_src} }}")).unwrap();
    assert_eq!(length_and_minimum(&item), expected);
}

/// `prefix` / `suffix` / `contains` / `pattern` take a string literal through a
/// `macro_rules!` `$s:expr` (an invisible group) like the bare literal, so the
/// pattern is documented. A static regex (`pattern(RE)`) has no literal value
/// and stays undocumented.
#[rstest]
#[case::prefix("prefix", "\"ab\"", Some("^ab"))]
#[case::suffix("suffix", "\"ab\"", Some("ab$"))]
#[case::contains("contains", "\"ab\"", Some("ab"))]
#[case::pattern("pattern", "\"^ab$\"", Some("^ab$"))]
#[case::static_regex_skipped("pattern", "RE", None)]
fn invisible_group_string_rules_are_documented(
    #[case] rule: &str,
    #[case] arg: &str,
    #[case] expected: Option<&str>,
) {
    let rule = syn::Ident::new(rule, proc_macro2::Span::call_site());
    let group = invisible_group(arg);
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[garde(#rule(#group))]
            value: String,
        }
    );
    assert_eq!(pattern_of(&item).as_deref(), expected);
}

/// The `pattern` of the `value` property of `item`.
fn pattern_of(item: &syn::ItemStruct) -> Option<String> {
    let schema = parse_struct_to_schema(
        item,
        &HashSet::<String>::new(),
        &HashMap::<String, String>::new(),
    );
    let SchemaRef::Inline(property) = &schema.properties.as_ref().unwrap()["value"] else {
        panic!("inline property");
    };
    property.pattern.clone()
}

/// A `None`-delimited group holding `inner`: the shape `macro_rules!` gives a
/// `$n:expr` argument.
fn invisible_group(inner: &str) -> TokenTree {
    TokenTree::Group(Group::new(Delimiter::None, inner.parse().unwrap()))
}

/// A `macro_rules!` `$n:expr` (an invisible group) is documented like its
/// literal: garde enforces the bound at runtime, so the schema must state it.
#[test]
fn invisible_group_length_bound_is_documented() {
    let group = invisible_group("2");
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[garde(length(chars, min = #group))]
            value: String,
        }
    );
    assert_eq!(length_and_minimum(&item), (Some(2), None));
}

#[test]
fn invisible_group_range_bound_is_documented() {
    let group = invisible_group("2");
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[garde(range(min = #group))]
            value: i32,
        }
    );
    assert_eq!(length_and_minimum(&item), (None, Some(2.0)));
}

#[test]
fn invisible_group_negated_range_bound_is_documented() {
    let group = invisible_group("2");
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[garde(range(min = -#group))]
            value: i32,
        }
    );
    assert_eq!(length_and_minimum(&item), (None, Some(-2.0)));
}

/// A `$t:ty` fragment (an invisible group) holding `Option<String>` takes its
/// `inner` rule like the bare type: the rule lands on the value itself.
#[test]
fn invisible_group_option_inner_is_documented() {
    let ty = syn::Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(syn::parse_str("Option<String>").unwrap()),
    });
    let item: syn::ItemStruct = syn::parse_quote!(
        struct S {
            #[garde(inner(length(chars, min = 1)))]
            value: #ty,
        }
    );
    assert_eq!(length_and_minimum(&item), (Some(1), None));
}

/// `(minLength, maxLength)` of the `value` property of `item`.
fn string_length_bounds(item: &syn::ItemStruct) -> (Option<usize>, Option<usize>) {
    let schema = parse_struct_to_schema(
        item,
        &HashSet::<String>::new(),
        &HashMap::<String, String>::new(),
    );
    let SchemaRef::Inline(property) = &schema.properties.as_ref().unwrap()["value"] else {
        panic!("inline property");
    };
    (property.min_length, property.max_length)
}

/// A non-literal `length` bound (a const) leaves an earlier literal bound of the
/// same rule alone, as `range` does: garde still enforces both, so both are
/// documented.
#[rstest]
#[case::literal_min_kept_over_const_equal(
    "#[garde(length(chars, min = 2, equal = EXACT))] value: String",
    (Some(2), None)
)]
#[case::equal_kept_over_const_min(
    "#[garde(length(chars, equal = 5, min = MIN_LEN))] value: String",
    (Some(5), Some(5))
)]
#[case::literal_max_kept_over_const_equal(
    "#[garde(length(chars, max = 9, equal = EXACT))] value: String",
    (None, Some(9))
)]
fn non_literal_length_bound_keeps_literal_bounds(
    #[case] field_src: &str,
    #[case] expected: (Option<usize>, Option<usize>),
) {
    let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {field_src} }}")).unwrap();
    assert_eq!(string_length_bounds(&item), expected);
}
