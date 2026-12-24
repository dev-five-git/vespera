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

#[test]
fn no_constraints_emits_nothing() {
    let s: DeriveInput = parse_quote! {
        struct User {
            pub name: String,
            pub age: i32,
        }
    };
    assert_eq!(emit_to_string(s), "");
}

#[test]
fn min_length_only_emits_length_chars_apply() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(min_length = 3)]
            pub name: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("impl :: vespera :: __validation :: garde :: Validate for User"));
    assert!(out.contains("length :: chars :: apply"));
    assert!(out.contains("3usize") || out.contains("3 usize"));
}

#[test]
fn min_and_max_length_combined_in_single_call() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(min_length = 3, max_length = 32)]
            pub name: String,
        }
    };
    let out = emit_to_string(s);
    // single length::chars::apply call carrying both bounds
    let occurrences = out.matches("length :: chars :: apply").count();
    assert_eq!(occurrences, 1);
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

#[test]
fn valid_pattern_emits_regex_validator() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(pattern = "^[a-z0-9_]+$")]
            pub name: String,
        }
    };
    let out = emit_to_string(s);
    assert!(
        out.contains("static __VESPERA_PATTERN"),
        "valid pattern should emit a regex validator: {out}"
    );
    assert!(out.contains("pattern :: apply"));
    assert!(!out.contains("compile_error"));
}

#[test]
fn range_emit_uses_field_numeric_type() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(minimum = 0, maximum = 150)]
            pub age: u32,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("range :: apply"));
    assert!(out.contains("0u32") && out.contains("150u32"), "{out}");
}

#[test]
fn range_emit_on_float_field_keeps_decimal_point() {
    let s: DeriveInput = parse_quote! {
        struct Price {
            #[schema(minimum = 0.01, maximum = 99.99)]
            pub amount: f64,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("range :: apply"));
    assert!(!out.contains("as f64"), "{out}");
    // A float bound keeps its decimal point: a bare `0` or `99` would
    // compare against a different (integer-valued) bound.
    assert!(out.contains("0.01f64"), "{out}");
    assert!(out.contains("99.99f64"), "{out}");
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

#[test]
fn format_email_emits_email_apply() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(format = "email")]
            pub email: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("email :: apply"));
}

#[test]
fn format_uri_emits_url_apply() {
    let s: DeriveInput = parse_quote! {
        struct Site {
            #[schema(format = "uri")]
            pub home: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("url :: apply"));
}

#[test]
fn format_ipv4_emits_ip_apply_with_v4_kind() {
    let s: DeriveInput = parse_quote! {
        struct Host {
            #[schema(format = "ipv4")]
            pub addr: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("ip :: apply"));
    assert!(out.contains("IpKind :: V4"));
}

#[test]
fn format_uuid_is_annotation_only_no_runtime_rule() {
    let s: DeriveInput = parse_quote! {
        struct Entity {
            #[schema(format = "uuid")]
            pub id: String,
        }
    };
    // uuid alone has no garde rule → no Validate impl emitted.
    assert_eq!(emit_to_string(s), "");
}

#[test]
fn option_field_wraps_rule_block_in_if_let_some() {
    let s: DeriveInput = parse_quote! {
        struct User {
            #[schema(min_length = 3)]
            pub nickname: Option<String>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("if let :: std :: option :: Option :: Some"));
    assert!(out.contains("length :: chars :: apply"));
}

#[test]
fn min_max_items_on_vec_emits_length_simple() {
    let s: DeriveInput = parse_quote! {
        struct Post {
            #[schema(min_items = 1, max_items = 5)]
            pub tags: Vec<String>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("length :: simple :: apply"));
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
    assert!(!out.contains("apply"), "no length rule is emitted: {out}");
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
    // one `length::chars` rule (both ends) and one `length::simple` rule
    assert_eq!(out.matches("apply").count(), 2, "{out}");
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

// ── nested validation (`#[schema(dive)]`) emission ──────────────

#[test]
fn dive_on_plain_field_emits_validate_into_call() {
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(dive)]
            pub address: Address,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("impl :: vespera :: __validation :: garde :: Validate for Order"));
    assert!(out.contains("Validate :: validate_into"));
    assert!(out.contains("\"address\""));
}

#[test]
fn dive_on_option_wraps_in_if_let_some() {
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(dive)]
            pub address: Option<Address>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("if let :: std :: option :: Option :: Some"));
    assert!(out.contains("Validate :: validate_into"));
}

#[test]
fn dive_on_vec_emits_single_validate_into_call() {
    // garde's runtime `Vec<T>: Validate` impl iterates and pushes
    // `[idx]` path components automatically — the macro only emits
    // one `validate_into` call regardless of container kind.
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(dive)]
            pub items: Vec<LineItem>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("Validate :: validate_into"));
    // `validate_into` appears twice: once as the outer fn declaration
    // (`fn validate_into(...)`) and once as the inner trait dispatch
    // (`Validate :: validate_into(...)`).  Anything more would mean
    // the macro is iterating itself, which is what we explicitly
    // delegate to garde's runtime `Vec<T>: Validate` impl.
    assert_eq!(
        out.matches("validate_into").count(),
        2,
        "expected outer fn + one inner trait call; iteration is garde-runtime, \
             so the macro must NOT emit a `for` loop"
    );
    // `for` keyword appears in `impl ... for Order` — count only
    // tokens that look like loop iteration (`for <ident> in `).
    let loop_count = out.matches("in __garde_binding").count();
    assert_eq!(loop_count, 0, "macro must not emit explicit iteration");
}

#[test]
fn dive_combined_with_length_emits_both_rules() {
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(min_items = 1, max_items = 10, dive)]
            pub items: Vec<LineItem>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("length :: simple :: apply"));
    assert!(out.contains("Validate :: validate_into"));
}

#[test]
fn dive_false_disables_emission() {
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(dive = false)]
            pub address: Address,
        }
    };
    // `dive = false` is the same as no annotation — no rule
    // produced means no `impl Validate` emitted.
    assert_eq!(emit_to_string(s), "");
}

// ── format=ipv6 / format=ip / unknown format ────────────────────

#[test]
fn format_ipv6_emits_ip_apply_with_v6_kind() {
    let s: DeriveInput = parse_quote! {
        struct Host {
            #[schema(format = "ipv6")]
            pub addr: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("ip :: apply"));
    assert!(out.contains("IpKind :: V6"));
}

#[test]
fn format_ip_emits_ip_apply_with_any_kind() {
    let s: DeriveInput = parse_quote! {
        struct Host {
            #[schema(format = "ip")]
            pub addr: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("ip :: apply"));
    assert!(out.contains("IpKind :: Any"));
}

#[test]
fn format_url_alias_emits_url_apply() {
    // `format = "url"` is the documented alias for `"uri"` —
    // both must dispatch to garde's `url::apply`.
    let s: DeriveInput = parse_quote! {
        struct Site {
            #[schema(format = "url")]
            pub home: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("url :: apply"));
}

#[test]
fn unknown_format_with_other_rule_skips_format_branch() {
    // Combining an unsupported `format = "custom"` with a known
    // runtime rule (`min_length = 3`) forces the emitter to enter
    // `emit_rule_blocks` AND fall through the unknown-format
    // branch — exercising the `_ => {}` arm.
    let s: DeriveInput = parse_quote! {
        struct Doc {
            #[schema(min_length = 3, format = "custom-thing")]
            pub id: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("length :: chars :: apply"));
    // The unknown format MUST NOT produce any `ip::`/`email::`/
    // `url::` call — confirms the `_ => {}` arm took effect.
    assert!(!out.contains("ip :: apply"));
    assert!(!out.contains("email :: apply"));
    assert!(!out.contains("url :: apply"));
}

// ── mixed-field structs exercising the no-runtime-rule early exit
//    inside emit_field_block ────────────────────────────────────

#[test]
fn mixed_validated_and_unvalidated_fields_emit_only_validated_blocks() {
    // `a` has a runtime rule; `b` does not.  emit_field_block must
    // hit its early `return None` for `b` while still emitting `a`.
    let s: DeriveInput = parse_quote! {
        struct Mixed {
            #[schema(min_length = 3)]
            pub a: String,
            pub b: String,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("impl :: vespera :: __validation :: garde :: Validate for Mixed"));
    assert!(out.contains("\"a\""));
    // Field `b` has no constraint — no path literal should appear.
    assert!(!out.contains("\"b\""));
}

// ── one-sided numeric bounds exercising numeric_some(None, _) ───

#[test]
fn only_minimum_set_emits_none_for_max_bound() {
    let s: DeriveInput = parse_quote! {
        struct N {
            #[schema(minimum = 0)]
            pub n: u32,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("range :: apply"));
    // The missing upper bound must serialize as Option::None.
    assert!(out.contains("Option :: None"));
}

#[test]
fn only_maximum_set_emits_none_for_min_bound() {
    let s: DeriveInput = parse_quote! {
        struct N {
            #[schema(maximum = 100)]
            pub n: u32,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("range :: apply"));
    assert!(out.contains("Option :: None"));
}

// ── numeric_some with unknown numeric_kind (non-primitive field) ─

#[test]
fn minimum_on_non_primitive_field_falls_back_to_range_bound() {
    // Field type is a user-defined `Money` newtype — the `Option` peel
    // (`type_utils::option_inner`) returns None and rust_numeric_kind returns
    // None.  A fractional bound goes through `RangeBound`, which rounds it
    // toward the valid range for an integer alias instead of truncating it
    // with `as _`.
    let s: DeriveInput = parse_quote! {
        struct Order {
            #[schema(minimum = 0.5)]
            pub price: Money,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("range :: apply"));
    assert!(
        out.contains("RangeBound > :: min (0.5f64)") && !out.contains("as _"),
        "non-primitive field should emit the `RangeBound` fallback, got: {out}"
    );
}

#[test]
fn tuple_typed_field_does_not_trip_option_or_numeric_helpers() {
    let s: DeriveInput = parse_quote! {
        struct WithTuple {
            #[schema(min_length = 3)]
            pub x: (String,),
        }
    };
    let out = emit_to_string(s);
    assert!(!out.contains("if let :: std :: option :: Option :: Some"));
    assert!(out.contains("length :: chars :: apply"));
}

#[test]
fn bare_option_without_angle_brackets_falls_through_peel() {
    let s: DeriveInput = parse_quote! {
        struct BareOption {
            #[schema(min_length = 3)]
            pub x: Option,
        }
    };
    let out = emit_to_string(s);
    assert!(!out.contains("if let :: std :: option :: Option :: Some"));
    assert!(out.contains("length :: chars :: apply"));
}

#[test]
fn option_with_lifetime_only_arg_falls_through_find_map() {
    let s: DeriveInput = parse_quote! {
        struct WithLifetime {
            #[schema(min_length = 3)]
            pub x: Option<'static>,
        }
    };
    let out = emit_to_string(s);
    assert!(out.contains("length :: chars :: apply"));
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
                numeric_some(Some(copy), exact, bound, Some(kind)).map(|tokens| tokens.to_string())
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
