use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use vespera_core::schema::{Reference, Schema, SchemaRef};

use super::*;

fn parse_expr(src: &str) -> syn::Expr {
    syn::parse_str(src).expect("expr parses")
}

fn parse_fn(src: &str) -> syn::ItemFn {
    syn::parse_str(src).expect("fn parses")
}

fn parse_type(src: &str) -> syn::Type {
    syn::parse_str(src).expect("type parses")
}

// ---------- extract_value_from_expr ----------

#[rstest]
#[case::int("42", Some(Value::Number(42.into())))]
#[case::string(r#""hello""#, Some(Value::String("hello".to_string())))]
#[case::bool_true("true", Some(Value::Bool(true)))]
#[case::bool_false("false", Some(Value::Bool(false)))]
#[case::to_string(r#""hello".to_string()"#, Some(Value::String("hello".to_string())))]
#[case::string_from(r#"String::from("hello")"#, Some(Value::String("hello".to_string())))]
#[case::string_from_non_string("String::from(42)", None)]
#[case::vec_macro("vec![]", Some(Value::Array(vec![])))]
#[case::vec_macro_nonempty("vec![1, 2, 3]", Some(json!([1, 2, 3])))]
#[case::vec_macro_strings(r#"vec!["a", "b"]"#, Some(json!(["a", "b"])))]
#[case::vec_macro_unresolvable("vec![some_var]", None)]
#[case::int_to_string("42.to_string()", Some(json!("42")))]
// Rust's `Display`, not serde_json's float formatting.
#[case::whole_float_to_string("1.0.to_string()", Some(json!("1")))]
#[case::exponent_float_to_string("1e20.to_string()", Some(json!("100000000000000000000")))]
#[case::fraction_to_string("0.25f64.to_string()", Some(json!("0.25")))]
#[case::bool_to_string("true.to_string()", Some(json!("true")))]
#[case::f32_to_string("16777217f32.to_string()", None)]
#[case::negated_f32_to_string("(-1.5f32).to_string()", None)]
// `Vec` has no `Display`: not a default the code could compile with.
#[case::vec_of_strings_to_string(r#"vec!["a"].to_string()"#, None)]
#[case::negative_int("-1", Some(json!(-1)))]
#[case::negative_float("-0.5", Some(json!(-0.5)))]
#[case::negative_non_number("-true", None)]
#[case::negative_unresolvable("-x", None)]
#[case::negative_i64_min("-9223372036854775808", Some(json!(i64::MIN)))]
#[case::negated_paren_i64_min("-(9223372036854775808)", Some(json!(i64::MIN)))]
#[case::negative_below_i64_min("-9223372036854775809", None)]
#[case::negative_u64_overflow("-99999999999999999999999", None)]
#[case::f32_literal_rounds_to_f32_precision("16777217.0f32", Some(json!(16_777_216.0)))]
#[case::negated_f32_literal_rounds_to_f32_precision("-16777217.0f32", Some(json!(-16_777_216.0)))]
#[case::f32_decimal_is_its_shortest_form("0.1f32", Some(json!(0.1)))]
#[case::double_negation("-(-1)", Some(json!(1)))]
#[case::parenthesized("(5)", Some(json!(5)))]
#[case::nested_parens(r#"(("x"))"#, Some(json!("x")))]
#[case::negated_negation("- -1", Some(json!(1)))]
#[case::to_owned(r#""x".to_owned()"#, Some(json!("x")))]
#[case::into(r#""x".into()"#, Some(json!("x")))]
#[case::into_non_literal("x.into()", None)]
#[case::conversion_with_arguments(r#""x".into(1)"#, None)]
#[case::string_new("String::new()", Some(json!("")))]
#[case::vec_new("Vec::new()", Some(json!([])))]
#[case::other_new("HashMap::new()", None)]
#[case::binary_unsupported("1 + 2", None)]
#[case::method_call_non_to_string(r#""hello".len()"#, None)]
#[case::byte_lit_unsupported("b'a'", None)]
#[case::non_vec_macro(r#"println!("test")"#, None)]
#[case::nested_paren_receiver(r#"("hello").to_string()"#, Some(json!("hello")))]
#[case::paren_negative_receiver("(-1).to_string()", Some(json!("-1")))]
#[case::non_literal_receiver("some_var.to_string()", None)]
#[case::int_overflow("999999999999999999999999999999", None)]
fn extract_value_from_expr_cases(#[case] src: &str, #[case] expected: Option<Value>) {
    assert_eq!(extract_value_from_expr(&parse_expr(src)), expected);
}

#[test]
fn extract_value_from_expr_float_in_range() {
    // Float equality probe is separate — 12.34 round-trips but the assertion
    // needs a tolerance check rather than direct equality.
    let value = extract_value_from_expr(&parse_expr("12.34"));
    match value {
        Some(Value::Number(n)) => assert!((n.as_f64().unwrap() - 12.34).abs() < 0.001),
        other => panic!("expected number, got {other:?}"),
    }
}

#[test]
fn extract_value_from_expr_float_parse_failure_does_not_panic() {
    // 1e999999 parses to infinity, which JSON cannot hold: no default.
    assert_eq!(extract_value_from_expr(&parse_expr("1e999999")), None);
    assert_eq!(extract_value_from_expr(&parse_expr("-1e999999")), None);
}

// ---------- get_type_default (re-exported helper) ----------

#[rstest]
#[case::string("String", Some(Value::String(String::new())))]
#[case::i8("i8", Some(Value::Number(0.into())))]
#[case::i16("i16", Some(Value::Number(0.into())))]
#[case::i32("i32", Some(Value::Number(0.into())))]
#[case::i64("i64", Some(Value::Number(0.into())))]
#[case::u8("u8", Some(Value::Number(0.into())))]
#[case::u16("u16", Some(Value::Number(0.into())))]
#[case::u32("u32", Some(Value::Number(0.into())))]
#[case::u64("u64", Some(Value::Number(0.into())))]
#[case::bool("bool", Some(Value::Bool(false)))]
#[case::unknown_custom("CustomType", None)]
#[case::non_path_ref("&str", None)]
#[case::tuple("(i32, String)", None)]
#[case::array("[i32; 3]", None)]
fn get_type_default_cases(#[case] src: &str, #[case] expected: Option<Value>) {
    assert_eq!(utils_get_type_default(&parse_type(src), &[]), expected);
}

#[rstest]
#[case::f32("f32")]
#[case::f64("f64")]
fn get_type_default_floats_present(#[case] src: &str) {
    assert!(utils_get_type_default(&parse_type(src), &[]).is_some());
}

#[test]
fn get_type_default_global_path_still_resolved() {
    // `::String` has a leading colon-colon but the last segment is still `String`.
    assert!(utils_get_type_default(&parse_type("::String"), &[]).is_some());
}

// ---------- find_function_in_file ----------

#[rstest]
#[case("foo", true)]
// A qualified path names another module's function: never the local `foo`.
#[case("defaults::foo", false)]
#[case("crate::config::foo", false)]
#[case("bar", true)]
#[case("baz", true)]
#[case("nonexistent", false)]
fn find_function_in_file_cases(#[case] needle: &str, #[case] expected: bool) {
    let file: syn::File = syn::parse_str(
        r"
        fn foo() {}
        fn bar() -> i32 { 42 }
        fn baz(x: i32) -> i32 { x }
        ",
    )
    .unwrap();
    assert_eq!(find_function_in_file(&file, needle).is_some(), expected);
}

/// A name declared twice (`#[cfg]` twins) is ambiguous in every lookup: the
/// file does not say which twin the build keeps, so nothing is documented.
#[test]
fn cfg_twin_functions_are_ambiguous() {
    let file: syn::File = syn::parse_str(
        r"
        #[cfg(test)]
        fn limit() -> u32 { 1 }
        fn limit() -> u32 { 20 }
        fn once() -> u32 { 3 }
        ",
    )
    .unwrap();
    assert!(find_function_in_file(&file, "limit").is_none());
    assert!(find_function_in_file(&file, "once").is_some());
}

#[test]
fn process_default_functions_omits_a_cfg_twin_default() {
    let file_ast: syn::File = syn::parse_str(
        r"
        #[cfg(test)]
        fn default_limit() -> u32 { 1 }
        fn default_limit() -> u32 { 20 }
        ",
    )
    .unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct Test {
            #[serde(default = "default_limit")]
            pub limit: u32,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    schema.properties.get_or_insert_with(BTreeMap::new).insert(
        "limit".to_string(),
        SchemaRef::Inline(Box::new(Schema::integer())),
    );

    process_default_functions(&struct_item, Some(&file_ast), &mut schema, &BTreeMap::new());

    let properties = schema.properties.as_ref().unwrap();
    let SchemaRef::Inline(limit) = &properties["limit"] else {
        panic!("inline schema expected");
    };
    assert_eq!(limit.default, None);
}

// ---------- extract_default_value_from_function ----------

#[test]
fn extract_default_value_from_function_direct_expr() {
    let func = parse_fn("fn default_value() -> i32 { 42 }");
    assert_eq!(
        extract_default_value_from_function(&func.block),
        Some(Value::Number(42.into()))
    );
}

#[test]
fn extract_default_value_from_function_explicit_return() {
    let func = parse_fn(r#"fn default_value() -> String { return "hello".to_string() }"#);
    assert_eq!(
        extract_default_value_from_function(&func.block),
        Some(Value::String("hello".to_string()))
    );
}

#[test]
fn process_default_functions_applies_string_default_fn_value() {
    let file_ast: syn::File = syn::parse_str(
        r#"
        fn default_sort() -> String { "asc".to_string() }
        fn default_direction() -> String { String::from("desc") }
        "#,
    )
    .unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct Test {
            #[serde(default = "default_sort")]
            pub sort: String,
            #[serde(default = "default_direction")]
            pub direction: String,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "sort".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    props.insert(
        "direction".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );

    process_default_functions(&struct_item, Some(&file_ast), &mut schema, &BTreeMap::new());

    let properties = schema.properties.as_ref().unwrap();
    assert_inline_default(properties, "sort", &json!("asc"));
    assert_inline_default(properties, "direction", &json!("desc"));
}

#[test]
fn process_default_functions_preserves_lexical_string_default() {
    // A `#[schema(default = "...")]` on a string field must keep the literal
    // verbatim — a numeric-looking default like a zero-padded id must NOT be
    // parsed to a number and back (which dropped leading zeroes:
    // "00123" -> "123").
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct Test {
            #[schema(default = "00123")]
            pub zip: String,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "zip".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );

    process_default_functions(&struct_item, None, &mut schema, &BTreeMap::new());

    let properties = schema.properties.as_ref().unwrap();
    assert_inline_default(properties, "zip", &json!("00123"));
}

#[test]
fn extract_default_value_from_function_no_value() {
    let func = parse_fn("fn default_value() { let x = 1; }");
    assert!(extract_default_value_from_function(&func.block).is_none());
}

/// Only the last statement is the function's value. A literal statement
/// before it is not the result, and a `return` or branch before it means the
/// literal is not the only outcome (documenting it would be wrong).
#[rstest]
#[case::early_return_in_if("fn d() -> u32 { if std::env::var(\"S\").is_ok() { return 1; } 3 }")]
#[case::early_return_in_match("fn d() -> u32 { match 0 { 0 => return 1, _ => {} } 3 }")]
#[case::try_operator("fn d() -> u32 { maybe()?; 3 }")]
#[case::branch_in_let("fn d() -> u32 { let _x = if true { 1 } else { 2 }; 3 }")]
#[case::literal_statement_before_a_non_literal_tail("fn d() -> u32 { 9; compute() }")]
#[case::macro_statement_may_return("fn d() -> u32 { bail_early!(flag); 3 }")]
#[case::macro_expression_may_return("fn d() -> u32 { let _x = early!(flag); 3 }")]
fn extract_default_value_from_function_rejects_non_tail_values(#[case] src: &str) {
    let func = parse_fn(src);
    assert_eq!(
        extract_default_value_from_function(&func.block),
        None,
        "{src}"
    );
}

#[rstest]
#[case::tail("fn d() -> u32 { let _x = 1; 3 }", Value::Number(3.into()))]
#[case::semicolon_tail("fn d() -> u32 { 3; }", Value::Number(3.into()))]
#[case::literal_statement_before_tail("fn d() -> u32 { 9; 3 }", Value::Number(3.into()))]
#[case::tail_return("fn d() -> u32 { return 3; }", Value::Number(3.into()))]
#[case::u64_beyond_i64(
    "fn d() -> u64 { 12345678901234567890 }",
    Value::Number(12_345_678_901_234_567_890_u64.into())
)]
fn extract_default_value_from_function_reads_the_tail(#[case] src: &str, #[case] expected: Value) {
    let func = parse_fn(src);
    assert_eq!(
        extract_default_value_from_function(&func.block),
        Some(expected)
    );
}

// ---------- extract_schema_default_attr ----------

#[rstest]
#[case::with_value(
    syn::parse_quote!(#[schema(default = "42")]),
    Some("42".to_string()),
)]
#[case::after_other_key(
    syn::parse_quote!(#[schema(format = "int64", default = "7")]),
    Some("7".to_string()),
)]
#[case::non_string_value(syn::parse_quote!(#[schema(default = 7)]), None)]
#[case::no_default(syn::parse_quote!(#[schema(rename = "foo")]), None)]
#[case::non_schema(syn::parse_quote!(#[serde(default)]), None)]
fn extract_schema_default_attr_cases(
    #[case] attr: syn::Attribute,
    #[case] expected: Option<String>,
) {
    assert_eq!(extract_schema_default_attr(&[attr]), expected);
}

// ---------- parse_default_string_to_json_value ----------

#[rstest]
#[case::integer("42", json!(42))]
#[case::float("2.72", json!(2.72))]
#[case::bool("true", json!(true))]
#[case::string_fallback("hello world", json!("hello world"))]
#[case::empty_array("[]", json!([]))]
#[case::object(r#"{"a": 1}"#, json!({"a": 1}))]
#[case::null("null", Value::Null)]
#[case::i64_min("-9223372036854775808", json!(i64::MIN))]
#[case::u64_max("18446744073709551615", json!(u64::MAX))]
#[case::u64_beyond_i64("12345678901234567890", json!(12_345_678_901_234_567_890_u64))]
#[case::below_i64_min_stays_text("-9223372036854775809", json!("-9223372036854775809"))]
#[case::beyond_u64_stays_text("18446744073709551616", json!("18446744073709551616"))]
fn parse_default_string_to_json_value_cases(#[case] input: &str, #[case] expected: Value) {
    assert_eq!(parse_default_string_to_json_value(input), expected);
}

/// An integer literal that fits no 64-bit integer is never rounded through
/// `f64` (`18446744073709551615` read as `1.8446744073709552e19`, which is not
/// an integer and is above `u64::MAX`): the literal stays text.
#[test]
fn integer_literal_beyond_u64_is_never_a_float() {
    let value = parse_default_string_to_json_value("18446744073709551615000");
    assert!(value.is_string(), "{value}");
    assert!(!value.is_f64(), "{value}");
}

// ---------- set_property_default ----------

fn inline_prop(default: Option<Value>) -> SchemaRef {
    let mut schema = Schema::object();
    schema.default = default;
    SchemaRef::Inline(Box::new(schema))
}

/// The response view names fields by serde's `rename_all` for an owner that
/// derives `Serialize`; the `try_from_multipart` fallback names form fields.
#[test]
fn response_view_defaults_use_serdes_rename_all_not_the_multipart_fallback() {
    let file_ast: syn::File = syn::parse_str("fn d() -> bool { true }").unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"#[derive(Serialize)] #[serde(rename_all = "camelCase")] #[try_from_multipart(rename_all = "kebab-case")] pub struct R { #[serde(default = "d")] pub on_flag: bool }"#,
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "onFlag".to_string(),
        SchemaRef::Inline(Box::new(Schema::boolean())),
    );
    process_default_functions_for(
        &struct_item,
        Some(&file_ast),
        &mut schema,
        &BTreeMap::new(),
        SerdeSide::Serialize,
        &[],
    );
    assert_inline_default(schema.properties.as_ref().unwrap(), "onFlag", &json!(true));
}

fn assert_inline_default(properties: &BTreeMap<String, SchemaRef>, key: &str, expected: &Value) {
    let SchemaRef::Inline(prop) = properties.get(key).expect("property present") else {
        panic!("expected inline schema for {key}");
    };
    assert_eq!(prop.default.as_ref(), Some(expected));
}

#[test]
fn set_property_default_sets_value_on_inline_schema_with_no_default() {
    let mut properties = BTreeMap::new();
    properties.insert("name".to_string(), inline_prop(None));

    set_property_default(&mut properties, "name", json!("Alice"));

    assert_inline_default(&properties, "name", &json!("Alice"));
}

#[test]
fn set_property_default_does_not_overwrite_existing() {
    let mut properties = BTreeMap::new();
    properties.insert("name".to_string(), inline_prop(Some(json!("existing"))));

    set_property_default(&mut properties, "name", json!("new"));

    assert_inline_default(&properties, "name", &json!("existing"));
}

/// A `$ref` property keeps its reference and gains a sibling `default`.
#[test]
fn set_property_default_documents_a_ref_schema() {
    let mut properties = BTreeMap::new();
    properties.insert(
        "status".to_string(),
        SchemaRef::Ref(Reference::schema("Status")),
    );

    set_property_default(&mut properties, "status", json!("active"));

    assert_eq!(
        serde_json::to_value(&properties["status"]).unwrap(),
        json!({"$ref": "#/components/schemas/Status", "default": "active"})
    );
}

#[test]
fn set_property_default_skips_missing_property() {
    let mut properties = BTreeMap::new();

    set_property_default(&mut properties, "nonexistent", json!(42));

    assert!(properties.is_empty());
}

#[rstest]
#[case::number(json!(42), json!("42"))]
#[case::boolean(json!(true), json!("true"))]
fn string_property_coerces_scalar_default(#[case] input: Value, #[case] expected: Value) {
    let mut properties = BTreeMap::from([(
        "value".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    )]);
    set_property_default(&mut properties, "value", input);
    assert_inline_default(&properties, "value", &expected);
}

// ---------- process_default_functions ----------

#[test]
fn process_default_functions_early_returns_when_properties_none() {
    let struct_item: syn::ItemStruct = syn::parse_str("struct Empty;").unwrap();
    let file_ast: syn::File = syn::parse_str("fn foo() {}").unwrap();
    let mut schema = Schema::object();
    schema.properties = None;

    process_default_functions(&struct_item, Some(&file_ast), &mut schema, &BTreeMap::new());

    assert!(schema.properties.is_none());
}

#[test]
fn process_default_functions_applies_schema_default_attr() {
    let file_ast: syn::File = syn::parse_str("").unwrap();
    let struct_item: syn::ItemStruct =
        syn::parse_str(r#"pub struct Test { #[schema(default = "100")] pub count: i32 }"#).unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "count".to_string(),
        SchemaRef::Inline(Box::new(Schema::integer())),
    );

    process_default_functions(&struct_item, Some(&file_ast), &mut schema, &BTreeMap::new());

    assert_inline_default(schema.properties.as_ref().unwrap(), "count", &json!(100));
}

#[test]
fn process_default_functions_applies_default_into_flatten_allof_member() {
    // Flatten struct: the own field `sort` (defaulted) lives in the inline
    // `allOf[0]` member, `pagination` is flattened to a `$ref`. The default
    // must still land on `sort` even though there is no top-level
    // `properties` map.
    let file_ast: syn::File =
        syn::parse_str(r#"fn default_sort() -> String { "asc".to_string() }"#).unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct UserListRequest {
            #[serde(default = "default_sort")]
            pub sort: String,
            #[serde(flatten)]
            pub pagination: Pagination,
        }
        "#,
    )
    .unwrap();

    let mut inline = Schema::object();
    inline.properties.get_or_insert_with(BTreeMap::new).insert(
        "sort".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    let mut schema = Schema::default();
    schema.all_of = Some(vec![
        SchemaRef::Inline(Box::new(inline)),
        SchemaRef::Ref(Reference::schema("Pagination")),
    ]);

    process_default_functions(&struct_item, Some(&file_ast), &mut schema, &BTreeMap::new());

    let all_of = schema.all_of.as_ref().expect("allOf present");
    let SchemaRef::Inline(inline) = &all_of[0] else {
        panic!("expected inline allOf member");
    };
    assert_inline_default(inline.properties.as_ref().unwrap(), "sort", &json!("asc"));
}

#[test]
fn process_default_functions_demotes_unresolvable_fn_default_from_required() {
    // `#[serde(default = "fn")]` whose body is not a simple literal: no value
    // can be extracted at compile time, so the field must drop out of
    // `required` (a required field with no default is unsatisfiable).
    let file_ast: syn::File =
        syn::parse_str("fn complex() -> Vec<String> { compute_tags() }").unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct Req {
            pub name: String,
            #[serde(default = "complex")]
            pub tags: Vec<String>,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "name".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    props.insert(
        "tags".to_string(),
        SchemaRef::Inline(Box::new(Schema::object())),
    );
    schema.required = Some(vec!["name".to_string(), "tags".to_string()]);

    request_view_defaults(&struct_item, Some(&file_ast), &mut schema);

    let required = schema.required.as_ref().expect("required present");
    assert!(
        required.contains(&"name".to_string()),
        "name stays required"
    );
    assert!(
        !required.contains(&"tags".to_string()),
        "tags must be demoted: its serde default cannot be expressed"
    );
}

#[test]
fn process_default_functions_demotes_simple_default_of_a_collection() {
    // `#[serde(default)]` on `Vec<T>`: the field is demoted from `required`
    // and documents serde's empty-array default.
    let struct_item: syn::ItemStruct = syn::parse_str(
        r"
        pub struct Req {
            pub name: String,
            #[serde(default)]
            pub tags: Vec<String>,
        }
        ",
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "name".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    props.insert(
        "tags".to_string(),
        SchemaRef::Inline(Box::new(Schema::object())),
    );
    schema.required = Some(vec!["name".to_string(), "tags".to_string()]);

    request_view_defaults(&struct_item, None, &mut schema);

    let required = schema.required.as_ref().expect("required present");
    assert!(required.contains(&"name".to_string()));
    assert!(
        !required.contains(&"tags".to_string()),
        "Vec serde default demoted"
    );
    let SchemaRef::Inline(tags) = schema.properties.as_ref().unwrap().get("tags").unwrap() else {
        panic!("expected inline");
    };
    assert_eq!(tags.default, Some(serde_json::json!([])));
}

#[test]
fn process_default_functions_demotes_required_when_default_resolvable() {
    // A resolvable default still means the field is wire-optional: serde
    // accepts the payload with the key omitted and fills the value locally.
    let file_ast: syn::File =
        syn::parse_str(r#"fn default_sort() -> String { "asc".to_string() }"#).unwrap();
    let struct_item: syn::ItemStruct =
        syn::parse_str(r#"pub struct Req { #[serde(default = "default_sort")] pub sort: String }"#)
            .unwrap();
    let mut schema = Schema::object();
    schema.properties.get_or_insert_with(BTreeMap::new).insert(
        "sort".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    schema.required = Some(vec!["sort".to_string()]);

    request_view_defaults(&struct_item, Some(&file_ast), &mut schema);

    assert!(schema.required.is_none(), "serde-default field is optional");
    assert_inline_default(schema.properties.as_ref().unwrap(), "sort", &json!("asc"));
}

/// [`process_default_functions_for`] building the request (`{Name}Input`) view.
fn request_view_defaults(
    struct_item: &syn::ItemStruct,
    file_ast: Option<&syn::File>,
    schema: &mut Schema,
) {
    process_default_functions_for(
        struct_item,
        file_ast,
        schema,
        &BTreeMap::new(),
        SerdeSide::Deserialize,
        &[],
    );
}

#[rstest]
#[case::simple_default(r"pub struct R { #[serde(default)] pub on: bool, pub name: String }")]
#[case::fn_default(r#"pub struct R { #[serde(default = "d")] pub on: bool, pub name: String }"#)]
fn process_default_functions_keeps_required_in_response_view(#[case] src: &str) {
    // serde always WRITES a `#[serde(default)]` field: the response
    // (serialize) view keeps it required; only the request view demotes it.
    let file_ast: syn::File = syn::parse_str("fn d() -> bool { true }").unwrap();
    let struct_item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "on".to_string(),
        SchemaRef::Inline(Box::new(Schema::boolean())),
    );
    props.insert(
        "name".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    schema.required = Some(vec!["on".to_string(), "name".to_string()]);
    let required_before = schema.required.clone();

    process_default_functions_for(
        &struct_item,
        Some(&file_ast),
        &mut schema,
        &BTreeMap::new(),
        SerdeSide::Serialize,
        &[],
    );
    assert_eq!(
        schema.required, required_before,
        "response view keeps required"
    );

    process_default_functions_for(
        &struct_item,
        Some(&file_ast),
        &mut schema,
        &BTreeMap::new(),
        SerdeSide::Deserialize,
        &[],
    );
    assert_eq!(
        schema.required,
        Some(vec!["name".to_string()]),
        "request view demotes"
    );
}

// ---------- any_field_carries_default_relevant_attr ----------

#[rstest]
// No fields / no attrs: nothing to do, helper returns false.
#[case::no_fields("pub struct Empty;", false)]
#[case::tuple_struct("pub struct T(i32, String);", false)]
#[case::unit_struct("pub struct U;", false)]
#[case::plain_fields("pub struct P { pub a: i32, pub b: String }", false)]
// Non-serde/non-schema attrs: helper returns false, early-return fires.
#[case::doc_only("pub struct D { /// docs\n pub a: i32 }", false)]
#[case::garde_only(r"pub struct G { #[garde(length(min = 1))] pub a: String }", false)]
// Serde attrs of ANY kind (rename, default, skip, ...): return true.
#[case::serde_rename(r#"pub struct S { #[serde(rename = "a")] pub field: String }"#, true)]
#[case::serde_default_bare("pub struct S { #[serde(default)] pub field: String }", true)]
#[case::serde_default_fn(r#"pub struct S { #[serde(default = "f")] pub field: String }"#, true)]
// Schema attrs of ANY kind: return true.
#[case::schema_default(r#"pub struct S { #[schema(default = "1")] pub field: i32 }"#, true)]
// Mixed attr lists: any one match is enough.
#[case::serde_on_second_field(
    r#"pub struct M { pub a: i32, #[serde(rename = "x")] pub b: String }"#,
    true
)]
fn any_field_carries_default_relevant_attr_cases(#[case] src: &str, #[case] expected: bool) {
    let struct_item: syn::ItemStruct = syn::parse_str(src).expect("struct parses");
    assert_eq!(
        any_field_carries_default_relevant_attr(&struct_item),
        expected
    );
}

// ---------- early-return short-circuit ----------

#[test]
fn process_default_functions_early_returns_when_no_defaults_possible() {
    // The bench-fixture pattern: empty `stored_defaults`, no serde/schema
    // attrs anywhere. Every priority path is provably a no-op, so the
    // function must early-return WITHOUT mutating the schema and WITHOUT
    // demoting the field from `required`.
    let struct_item: syn::ItemStruct =
        syn::parse_str("pub struct Plain { pub id: i32, pub name: String }").unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "id".to_string(),
        SchemaRef::Inline(Box::new(Schema::integer())),
    );
    props.insert(
        "name".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    schema.required = Some(vec!["id".to_string(), "name".to_string()]);

    process_default_functions(&struct_item, None, &mut schema, &BTreeMap::new());

    let properties = schema.properties.as_ref().unwrap();
    let SchemaRef::Inline(id) = properties.get("id").unwrap() else {
        panic!("expected inline");
    };
    let SchemaRef::Inline(name) = properties.get("name").unwrap() else {
        panic!("expected inline");
    };
    assert!(id.default.is_none(), "no default must be set on `id`");
    assert!(name.default.is_none(), "no default must be set on `name`");
    // `required` must be unchanged — no serde-default field exists.
    assert_eq!(
        schema.required.as_deref(),
        Some(["id".to_string(), "name".to_string()].as_slice())
    );
}

#[test]
fn process_default_functions_falls_through_for_serde_rename_only() {
    // `#[serde(rename = ...)]` is not a default attribute, but the helper
    // intentionally treats ANY `serde` attr as relevant — so the full walk
    // must still run (no early-return). The OUTCOME is the same as the
    // early-return path (no defaults set, `required` unchanged) because
    // `rename` is not a default, but we lock that behaviour here so a
    // future change to the helper (e.g. narrowing to `default`-only attrs)
    // does not silently flip semantics.
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct R {
            #[serde(rename = "n")]
            pub name: String,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    let props = schema.properties.get_or_insert_with(BTreeMap::new);
    props.insert(
        "n".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    schema.required = Some(vec!["n".to_string()]);

    process_default_functions(&struct_item, None, &mut schema, &BTreeMap::new());

    let properties = schema.properties.as_ref().unwrap();
    let SchemaRef::Inline(n) = properties.get("n").unwrap() else {
        panic!("expected inline");
    };
    assert!(n.default.is_none(), "rename-only does not set a default");
    assert_eq!(
        schema.required.as_deref(),
        Some(["n".to_string()].as_slice())
    );
}

#[test]
fn process_default_functions_falls_through_when_stored_defaults_present() {
    // `stored_defaults` populated by `#[derive(Schema)]`: even without any
    // field-level attrs the early-return MUST NOT fire — the Priority-0
    // path must apply the stored default.
    let struct_item: syn::ItemStruct =
        syn::parse_str("pub struct Plain { pub count: i32 }").unwrap();
    let mut schema = Schema::object();
    schema.properties.get_or_insert_with(BTreeMap::new).insert(
        "count".to_string(),
        SchemaRef::Inline(Box::new(Schema::integer())),
    );
    let stored: BTreeMap<String, Value> = BTreeMap::from([("count".to_string(), json!(7))]);

    process_default_functions(&struct_item, None, &mut schema, &stored);

    assert_inline_default(schema.properties.as_ref().unwrap(), "count", &json!(7));
}

#[test]
fn stored_default_still_demotes_a_serde_default_field_from_required() {
    // The stored default (Priority 0) takes the field, but `#[serde(default)]`
    // still makes the request key optional.
    let struct_item: syn::ItemStruct =
        syn::parse_str(r#"pub struct R { #[serde(default = "d")] pub on: bool }"#).unwrap();
    let mut schema = Schema::object();
    schema.properties.get_or_insert_with(BTreeMap::new).insert(
        "on".to_string(),
        SchemaRef::Inline(Box::new(Schema::boolean())),
    );
    schema.required = Some(vec!["on".to_string()]);
    let stored: BTreeMap<String, Value> = BTreeMap::from([("on".to_string(), json!(true))]);

    process_default_functions_for(
        &struct_item,
        None,
        &mut schema,
        &stored,
        SerdeSide::Deserialize,
        &[],
    );

    assert_inline_default(schema.properties.as_ref().unwrap(), "on", &json!(true));
    assert_eq!(schema.required, None);
}

#[test]
fn process_default_functions_falls_through_for_schema_default_attr() {
    // `#[schema(default = "...")]` with empty `stored_defaults`: the
    // early-return MUST NOT fire because Priority-1 needs to run.
    let struct_item: syn::ItemStruct = syn::parse_str(
        r#"
        pub struct S {
            #[schema(default = "42")]
            pub count: i32,
        }
        "#,
    )
    .unwrap();
    let mut schema = Schema::object();
    schema.properties.get_or_insert_with(BTreeMap::new).insert(
        "count".to_string(),
        SchemaRef::Inline(Box::new(Schema::integer())),
    );

    process_default_functions(&struct_item, None, &mut schema, &BTreeMap::new());

    assert_inline_default(schema.properties.as_ref().unwrap(), "count", &json!(42));
}

#[test]
fn process_defaults_returns_when_schema_has_no_field_container() {
    let item: syn::ItemStruct = syn::parse_quote! {
        struct Value { #[serde(default)] value: String }
    };
    let mut schema = Schema::default();
    process_default_functions(&item, None, &mut schema, &BTreeMap::new());
    assert!(schema.properties.is_none());
    assert!(schema.all_of.is_none());
}

#[test]
fn process_defaults_uses_unknown_for_malformed_named_field() {
    let mut item: syn::ItemStruct = syn::parse_quote! {
        struct Value { value: String }
    };
    let syn::Fields::Named(fields) = &mut item.fields else {
        panic!("expected named fields");
    };
    fields.named.first_mut().expect("field").ident = None;
    let mut schema = Schema::object();
    schema.properties.as_mut().expect("properties").insert(
        "unknown".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    let stored = BTreeMap::from([("unknown".to_string(), json!("fallback"))]);
    process_default_functions(&item, None, &mut schema, &stored);
    assert_inline_default(
        schema.properties.as_ref().unwrap(),
        "unknown",
        &json!("fallback"),
    );
}

#[test]
fn field_bearing_schema_skips_ref_before_inline_member() {
    let mut schema = Schema {
        all_of: Some(vec![
            SchemaRef::Ref(Reference::schema("Base")),
            SchemaRef::Inline(Box::new(Schema::object())),
        ]),
        ..Schema::default()
    };
    assert!(field_bearing_schema_mut(&mut schema).is_some());
}

#[rstest]
#[case::parenthesized_callee(r#"(String::from)("value")"#)]
#[case::non_string_argument("String::from(42)")]
#[case::other_function(r#"Other::from("value")"#)]
fn unsupported_call_defaults_are_omitted(#[case] source: &str) {
    assert_eq!(extract_value_from_expr(&parse_expr(source)), None);
}

#[rstest]
#[case::f32_suffix_rounds_to_f32("16777217f32", json!(16_777_216.0))]
#[case::negated_f32_suffix("-16777217f32", json!(-16_777_216.0))]
#[case::f64_suffix_rounds_to_f64("9007199254740993f64", json!(9_007_199_254_740_992.0))]
#[case::plain_integer_stays_integer("42", json!(42))]
fn float_suffixed_integer_literals_read_as_the_float_rust_reads(
    #[case] source: &str,
    #[case] expected: Value,
) {
    assert_eq!(extract_value_from_expr(&parse_expr(source)), Some(expected));
}

/// A `#[schema(default)]` literal on a property whose wire type is not
/// recorded here (`$ref`, allOf wrapper) keeps its lexical form unless it reads
/// back as the same text.
#[rstest]
#[case::ref_leading_zero_stays_a_string(
    Some(SchemaRef::Ref(Reference::schema("Code"))), "007", json!("007")
)]
#[case::ref_canonical_integer_is_a_number(
    Some(SchemaRef::Ref(Reference::schema("Count"))), "7", json!(7)
)]
#[case::ref_bool(Some(SchemaRef::Ref(Reference::schema("Flag"))), "true", json!(true))]
#[case::untyped_wrapper_leading_zero_stays_a_string(
    Some(SchemaRef::Inline(Box::default())), "007", json!("007")
)]
#[case::untyped_wrapper_canonical_float(
    Some(SchemaRef::Inline(Box::default())), "1.5", json!(1.5)
)]
#[case::inline_string_is_verbatim(
    Some(SchemaRef::Inline(Box::new(Schema {
        schema_type: Some(vespera_core::schema::SchemaType::String),
        ..Schema::default()
    }))),
    "007",
    json!("007")
)]
#[case::missing_property_parses(None, "7", json!(7))]
fn schema_default_literal_keeps_its_lexical_form_without_a_wire_type(
    #[case] property: Option<SchemaRef>,
    #[case] literal: &str,
    #[case] expected: Value,
) {
    assert_eq!(
        schema_default_value(property.as_ref(), literal.to_string()),
        expected
    );
}
