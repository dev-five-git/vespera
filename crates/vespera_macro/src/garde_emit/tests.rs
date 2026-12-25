use super::*;
use syn::parse_quote;

#[allow(clippy::needless_pass_by_value)] // test helper takes owned input by convention
fn emit_to_string(input: DeriveInput) -> String {
    emit(&input).to_string()
}

/// What the derive of `input` emits.
pub(super) fn emit(input: &DeriveInput) -> TokenStream {
    let checked = Checked::read(input).expect("test attributes parse");
    emit_garde_validate(input, &checked)
}

/// The calls the rules of a struct with `fields` are, one after the other.
pub(super) fn calls(fields: &str) -> String {
    let input = syn::parse_str(&format!("struct S {{ {fields} }}")).expect("a struct");
    let out = emit(&input).to_string();
    let Some((_, calls)) = out.split_once(":: rules (__garde_report , __garde_path) ") else {
        return String::new();
    };
    let calls = calls.strip_suffix(" ; } }").expect("the end of the impl");
    calls.to_owned()
}

/// Each rule is one call, in a fixed order; the value is the field as it is, an `Option`
/// too (garde's rules pass a `None`).
#[rstest::rstest]
#[case::no_rule("f: String", &[])]
#[case::min_length("#[schema(min_length = 3)] f: String", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::max_length("#[schema(max_length = 9)] f: String", &[". chars (\"f\" , & self . f , 0usize , 9usize)"])]
#[case::lengths("#[schema(min_length = 3, max_length = 3)] f: String", &[". chars (\"f\" , & self . f , 3usize , 3usize)"])]
#[case::min_items("#[schema(min_items = 1)] f: Vec<u8>", &[". min_items (\"f\" , & self . f , 1usize)"])]
#[case::items("#[schema(min_items = 1, max_items = 5)] f: Vec<u8>", &[". items (\"f\" , & self . f , 1usize , 5usize)"])]
#[case::range("#[schema(minimum = 0, maximum = 150)] f: u32", &[". range (\"f\" , & self . f , 0u32 , 150u32)"])]
#[case::minimum("#[schema(minimum = 0)] f: u32", &[". minimum (\"f\" , & self . f , 0u32)"])]
#[case::maximum("#[schema(maximum = 100)] f: u32", &[". maximum (\"f\" , & self . f , 100u32)"])]
#[case::email("#[schema(format = \"email\")] f: String", &[". email (\"f\" , & self . f)"])]
#[case::uri("#[schema(format = \"uri\")] f: String", &[". url (\"f\" , & self . f)"])]
#[case::url("#[schema(format = \"url\")] f: String", &[". url (\"f\" , & self . f)"])]
#[case::ipv4("#[schema(format = \"ipv4\")] f: String", &[". ipv4 (\"f\" , & self . f)"])]
#[case::ipv6("#[schema(format = \"ipv6\")] f: String", &[". ipv6 (\"f\" , & self . f)"])]
#[case::ip("#[schema(format = \"ip\")] f: String", &[". ip (\"f\" , & self . f)"])]
#[case::a_format_that_is_only_documented("#[schema(format = \"uuid\")] f: String", &[])]
#[case::another_beside_a_rule("#[schema(min_length = 3, format = \"custom\")] f: String", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::dive("#[schema(dive)] f: Vec<Line>", &[". dive (\"f\" , & self . f , __garde_user_ctx)"])]
#[case::no_dive("#[schema(dive = false)] f: Line", &[])]
#[case::the_order(
    "#[schema(dive, format = \"ip\", maximum = 9, max_items = 5, max_length = 4)] f: u8",
    &[
        ". chars (\"f\" , & self . f , 0usize , 4usize)",
        ". items (\"f\" , & self . f , 0usize , 5usize)",
        ". maximum (\"f\" , & self . f , 9u8)",
        ". ip (\"f\" , & self . f)",
        ". dive (\"f\" , & self . f , __garde_user_ctx)",
    ]
)]
#[case::an_option("#[schema(min_length = 3)] f: Option<String>", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::an_option_of_an_option("#[schema(minimum = 0.5)] f: Option<Option<i32>>", &[". minimum (\"f\" , & self . f , 1i32)"])]
#[case::an_option_of_a_value("#[schema(dive)] f: Option<Line>", &[". dive (\"f\" , & self . f , __garde_user_ctx)"])]
#[case::a_tuple("#[schema(min_length = 3)] f: (String,)", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::an_option_of_nothing("#[schema(min_length = 3)] f: Option", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::an_option_of_a_lifetime("#[schema(min_length = 3)] f: Option<'static>", &[". min_chars (\"f\" , & self . f , 3usize)"])]
#[case::fields(
    "#[schema(min_length = 3)] a: String, b: String, #[schema(maximum = 1)] c: u8",
    &[". min_chars (\"a\" , & self . a , 3usize)", ". maximum (\"c\" , & self . c , 1u8)"]
)]
fn a_rule_is_one_call(#[case] fields: &str, #[case] expected: &[&str]) {
    assert_eq!(calls(fields), expected.join(" "));
}

#[test]
fn invalid_pattern_emits_compile_error_not_a_runtime_failure() {
    // An unbalanced group is a regex SYNTAX error: it must be caught at
    // macro expansion (compile_error!), not deferred to the first request
    // (where the validator would reject every value of the field).
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(pattern = "(")]
            pub name: String,
        }
    };
    let out = emit_to_string(s);
    assert!(
        out.contains("compile_error"),
        "invalid pattern should emit compile_error, got: {out}"
    );
    assert!(
        !out.contains("static"),
        "invalid pattern must not emit a runtime regex validator: {out}"
    );
}

/// Each pattern has a static of its own in a block of its own, whatever its field is
/// called: the rule beside it reads it.
#[test]
fn every_pattern_has_a_static_in_its_own_block() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(pattern = "^[a-z]+$")]
            pub first_name: String,
            #[schema(pattern = "^[0-9]+$")]
            pub r#type: Option<String>,
        }
    };
    insta::assert_snapshot!("garde_pattern_statics", emit_pretty(&s));
}

/// A length window that holds no length (`min` above `max`) is a compile error
/// naming both keys, not a rule that rejects every value (R83-MR2-M1). An equal
/// window is accepted, and so is a window with only one end.
#[rstest::rstest]
#[case::chars(
    parse_quote! { struct User { #[schema(min_length = 5, max_length = 3)] name: String } },
    "`min_length` (5) is above `max_length` (3)"
)]
#[case::items(
    parse_quote! { struct User { #[schema(min_items = 5, max_items = 3)] tags: Vec<String> } },
    "`min_items` (5) is above `max_items` (3)"
)]
fn inverted_length_window_is_a_compile_error(#[case] s: DeriveInput, #[case] message: &str) {
    let out = emit_to_string(s);
    assert!(
        out.contains("compile_error") && out.contains(message),
        "{out}"
    );
    assert!(
        !out.contains(":: rules"),
        "no length rule is emitted: {out}"
    );
}

#[test]
fn equal_or_one_sided_length_window_is_accepted() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(min_length = 3, max_length = 3)]
            name: String,
            #[schema(min_items = 4)]
            tags: Vec<String>,
        }
    };
    let out = emit_to_string(s);
    assert!(!out.contains("compile_error"), "{out}");
    assert!(
        out.contains(". chars (") && out.contains(". min_items ("),
        "{out}"
    );
}

#[test]
fn enum_emits_nothing() {
    let e: DeriveInput = parse_quote! {
        enum Status { Active, Inactive }
    };
    assert_eq!(emit_to_string(e), "");
}

#[test]
fn tuple_struct_emits_nothing() {
    let s: DeriveInput = parse_quote! {
        struct Wrapper(pub String);
    };
    assert_eq!(emit_to_string(s), "");
}

#[test]
fn unit_struct_emits_nothing() {
    let s: DeriveInput = parse_quote! {
        struct Empty;
    };
    assert_eq!(emit_to_string(s), "");
}

#[test]
fn generic_struct_with_constraints_produces_compile_error() {
    let s: DeriveInput = parse_quote! {
        struct Wrapper<T> {
            #[schema(min_length = 3)]
            pub name: String,
            pub inner: T,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("compile_error"));
    assert!(out.contains("generic"));
}

// example / read_only / write_only / unique_items / multiple_of /
// exclusive bounds are OpenAPI annotations only; they should not drag a
// Validate impl (or, on a generic type, the "generic types" compile error)
// into existence on their own.
#[rstest::rstest]
#[case::plain(parse_quote! {
    struct Doc {
        #[schema(read_only, example = "abc", unique_items, multiple_of = 0.5)]
        pub id: String,
    }
})]
#[case::generic_multiple_of(parse_quote! {
    struct Page<T> {
        #[schema(multiple_of = 10)]
        pub size: u32,
        pub items: Vec<T>,
    }
})]
#[case::generic_exclusive_bounds(parse_quote! {
    struct Range<T> {
        #[schema(exclusive_minimum, exclusive_maximum)]
        pub value: i32,
        pub tag: T,
    }
})]
fn annotation_only_constraints_emit_nothing(#[case] s: DeriveInput) {
    assert_eq!(emit_to_string(s), "");
}

// ── audit fixes: portable usize bounds, checked numeric bounds, serde paths ─

/// Pretty-print the emitted impl (or `compile_error!`s) for a snapshot.
fn emit_pretty(input: &DeriveInput) -> String {
    let file: syn::File = syn::parse2(emit(input)).expect("emitted tokens parse as items");
    prettyplease::unparse(&file)
}

/// A one-sided length bound must not bake the HOST's `usize::MAX` into the
/// generated code (`18446744073709551615usize` overflows on 32-bit targets).
#[rstest::rstest]
#[case::chars_min_only("garde_length_min_only", parse_quote! {
    struct U { #[schema(min_length = 3)] pub name: String }
})]
#[case::items_min_only("garde_items_min_only", parse_quote! {
    struct U { #[schema(min_items = 1)] pub tags: Vec<String> }
})]
fn one_sided_length_bound_uses_portable_usize_max(#[case] name: &str, #[case] input: DeriveInput) {
    let out = emit_pretty(&input);
    assert!(!out.contains("18446744073709551615"), "{out}");
    insta::assert_snapshot!(name, out);
}

/// Integer bounds are range-checked against the field type and fractional
/// bounds rounded inward (`minimum` up, `maximum` down) instead of `as`-cast.
#[rstest::rstest]
#[case::negative_min_on_unsigned("garde_bound_negative_min_u32", parse_quote! {
    struct U { #[schema(minimum = -1)] pub n: u32 }
})]
#[case::max_overflows_u8("garde_bound_max_overflows_u8", parse_quote! {
    struct U { #[schema(maximum = 300)] pub n: u8 }
})]
#[case::min_underflows_i8("garde_bound_min_underflows_i8", parse_quote! {
    struct U { #[schema(minimum = -129)] pub n: i8 }
})]
#[case::fractional_rounds_inward("garde_bound_fractional_int", parse_quote! {
    struct U { #[schema(minimum = 1.5, maximum = 9.5)] pub n: i32 }
})]
#[case::type_extremes_fit("garde_bound_type_extremes", parse_quote! {
    struct U { #[schema(minimum = -128, maximum = 127)] pub n: Option<i8> }
})]
#[case::float_field_unchanged("garde_bound_float_field", parse_quote! {
    struct U { #[schema(minimum = 0.5, maximum = 1.5)] pub n: f32 }
})]
#[case::u128_overflow("garde_bound_u128_overflow", parse_quote! {
    struct U { #[schema(maximum = 1e40)] pub n: u128 }
})]
#[case::negative_fraction_rounds_to_zero("garde_bound_negative_zero", parse_quote! {
    struct U { #[schema(minimum = -0.5)] pub n: u32 }
})]
#[case::u64_large_fits("garde_bound_u64_large", parse_quote! {
    struct U { #[schema(maximum = 10000000000000000000)] pub n: u64 }
})]
fn numeric_bounds_are_checked_against_the_field_type(
    #[case] name: &str,
    #[case] input: DeriveInput,
) {
    insta::assert_snapshot!(name, emit_pretty(&input));
}

/// The 422 error path is the name the client SENT (serde's deserialize
/// side), not the Rust identifier.
#[rstest::rstest]
#[case::rename_all("garde_path_rename_all", parse_quote! {
    #[serde(rename_all = "camelCase")]
    struct U { #[schema(min_length = 1)] pub user_name: String }
})]
#[case::raw_ident("garde_path_raw_ident", parse_quote! {
    struct U { #[schema(min_length = 1, pattern = "^a")] pub r#type: String }
})]
#[case::field_rename_wins("garde_path_field_rename", parse_quote! {
    #[serde(rename_all = "camelCase")]
    struct U {
        #[serde(rename(serialize = "out", deserialize = "in"))]
        #[schema(min_length = 1)]
        pub user_name: String,
    }
})]
fn error_path_uses_the_serde_deserialize_name(#[case] name: &str, #[case] input: DeriveInput) {
    insta::assert_snapshot!(name, emit_pretty(&input));
}

/// Every integer kind maps to its own range (pointer-sized kinds use the
/// widest range; non-integers have none).
#[rstest::rstest]
#[case("i8", Some((i128::from(i8::MIN), 127)))]
#[case("i16", Some((i128::from(i16::MIN), 32_767)))]
#[case("i32", Some((i128::from(i32::MIN), 2_147_483_647)))]
#[case("i64", Some((i128::from(i64::MIN), 9_223_372_036_854_775_807)))]
#[case("isize", Some((i128::from(i64::MIN), 9_223_372_036_854_775_807)))]
#[case("i128", Some((i128::MIN, 170_141_183_460_469_231_731_687_303_715_884_105_727)))]
#[case("u8", Some((0, 255)))]
#[case("u16", Some((0, 65_535)))]
#[case("u32", Some((0, 4_294_967_295)))]
#[case("u64", Some((0, 18_446_744_073_709_551_615)))]
#[case("usize", Some((0, 18_446_744_073_709_551_615)))]
#[case("u128", Some((0, 340_282_366_920_938_463_463_374_607_431_768_211_455)))]
#[case("f32", None)]
#[case("f64", None)]
#[case("String", None)]
fn integer_range_covers_every_kind(#[case] kind: &str, #[case] expected: Option<(i128, u128)>) {
    assert_eq!(integer_range(kind), expected);
}

/// Integer-literal bounds keep every digit: through `f64` `i64::MAX` read as
/// 2^63 (a false "does not fit").  A bound the `f64` OpenAPI value rounds
/// (`2^53 + 1` is documented as 2^53) loosens to the documented value, so a
/// client sending the advertised bound is accepted.
#[rstest::rstest]
#[case::i64_extremes("garde_bound_exact_i64_extremes", parse_quote! {
    struct U { #[schema(minimum = -9223372036854775808, maximum = 9223372036854775807)] pub n: i64 }
})]
#[case::i128_extremes("garde_bound_exact_i128_extremes", parse_quote! {
    struct U {
        #[schema(
            minimum = -170141183460469231731687303715884105728,
            maximum = 170141183460469231731687303715884105727
        )]
        pub n: i128,
    }
})]
#[case::u128_max("garde_bound_exact_u128_max", parse_quote! {
    struct U { #[schema(maximum = 340282366920938463463374607431768211455)] pub n: u128 }
})]
#[case::above_2_pow_53("garde_bound_exact_above_2_pow_53", parse_quote! {
    struct U { #[schema(minimum = 9007199254740993)] pub n: u64 }
})]
#[case::i64_max_plus_one("garde_bound_exact_i64_overflow", parse_quote! {
    struct U { #[schema(maximum = 9223372036854775808)] pub n: i64 }
})]
#[case::negative_zero_on_unsigned("garde_bound_exact_negative_zero", parse_quote! {
    struct U { #[schema(minimum = -0)] pub n: u32 }
})]
fn integer_literal_bounds_are_exact(#[case] name: &str, #[case] input: DeriveInput) {
    insta::assert_snapshot!(name, emit_pretty(&input));
}

/// A bound the attributes are not read again for gives the rule its literal would.
#[rstest::rstest]
#[case::zero(0)]
#[case::small(5)]
#[case::negative(-7)]
#[case::the_largest_exact_value((1 << 53) - 1)]
#[case::the_smallest_exact_value(1 - (1 << 53))]
fn an_exact_copy_stands_for_its_literal(
    #[case] literal: i64,
    #[values("i8", "i16", "i32", "i64", "i128", "isize")] signed: &str,
    #[values("u8", "u16", "u32", "u64", "u128", "usize")] unsigned: &str,
) {
    #[allow(clippy::cast_precision_loss)]
    let copy = literal as f64;
    let exact = ExactInt {
        negative: literal < 0,
        magnitude: u128::from(literal.unsigned_abs()),
    };
    for kind in [signed, unsigned] {
        assert!(!literals_matter(Some(kind), [Some(copy), None]));
        for bound in [Bound::Min, Bound::Max] {
            let render = |exact| {
                numeric_bound(Some(copy), exact, bound, Some(kind))
                    .map(|bound| bound.map(|tokens| tokens.to_string()))
            };
            assert_eq!(render(None), render(Some(exact)), "{literal}{kind}");
        }
    }
}

/// The literal is read where its copy may be another number, or stands for no type.
#[rstest::rstest]
#[case::an_alias(None, 1.0, true)]
#[case::a_float(Some("f64"), 9_007_199_254_740_992.0, false)]
#[case::past_the_exact_integers(Some("u64"), 9_007_199_254_740_992.0, true)]
#[case::past_them_below_zero(Some("i64"), -9_007_199_254_740_992.0, true)]
fn literals_are_read_where_they_matter(
    #[case] kind: Option<&str>,
    #[case] bound: f64,
    #[case] matter: bool,
) {
    assert_eq!(literals_matter(kind, [None, Some(bound)]), matter);
}

/// Only `#[schema]` name-value integer literals are exact; everything else
/// (floats, other keys, flags, other attributes, unparseable args) is not.
#[test]
fn exact_bounds_read_only_integer_literals() {
    let field: syn::Field = parse_quote! {
        #[serde(default)]
        #[schema(not a meta list)]
        #[schema(dive, min_length = 1, minimum = 1.5, maximum = -7)]
        pub n: i32
    };
    assert_eq!(
        ExactBounds::from_attrs(&field.attrs),
        ExactBounds {
            minimum: None,
            maximum: Some(ExactInt {
                negative: true,
                magnitude: 7,
            }),
        }
    );
    let not_a_literal: syn::Expr = parse_quote!(-x);
    assert_eq!(ExactInt::from_expr(&not_a_literal), None);
}

/// A bound that is a fragment of a macro is as exact as its literal.
#[test]
fn exact_bounds_are_read_out_of_fragments() {
    let list = quote::quote!(minimum = -9007199254740993, maximum = 18446744073709551615);
    let read =
        |list: proc_macro2::TokenStream| ExactBounds::from_attrs(&[parse_quote!(#[schema(#list)])]);
    let written = read(list.clone());
    assert_eq!(written.maximum.unwrap().magnitude, u128::from(u64::MAX));
    for signed in [false, true] {
        let fragments = crate::parser::test_support::literals_in_groups(list.clone(), signed);
        assert_eq!(read(fragments), written);
    }
}
