//! Deserialization of `Schema` in every position: boolean schemas and the
//! OpenAPI 3.0 boolean `exclusiveMinimum` / `exclusiveMaximum`.

use super::*;
use rstest::rstest;
use serde_json::json;

#[test]
fn boolean_schemas_deserialize_as_their_object_equivalents() {
    let accept_all: Schema = serde_json::from_value(json!(true)).unwrap();
    assert_eq!(serde_json::to_value(&accept_all).unwrap(), json!({}));

    let reject_all: Schema = serde_json::from_value(json!(false)).unwrap();
    assert_eq!(
        serde_json::to_value(&reject_all).unwrap(),
        json!({"not": {}})
    );
}

#[test]
fn pure_ref_object_deserializes_into_ref_path() {
    let schema: Schema =
        serde_json::from_value(json!({"$ref": "#/components/schemas/User"})).unwrap();
    assert_eq!(
        schema.ref_path.as_deref(),
        Some("#/components/schemas/User")
    );
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"$ref": "#/components/schemas/User"})
    );
}

#[test]
fn boolean_schemas_round_trip_in_components_and_defs() {
    let components: Components = serde_json::from_value(json!({
        "schemas": {
            "Anything": true,
            "Nothing": false,
            "Holder": {"type": "object", "$defs": {"Any": true, "None": false}},
        }
    }))
    .unwrap();

    assert_eq!(
        serde_json::to_value(&components).unwrap(),
        json!({
            "schemas": {
                "Anything": {},
                "Nothing": {"not": {}},
                "Holder": {"type": "object", "$defs": {"Any": {}, "None": {"not": {}}}},
            }
        })
    );
}

#[rstest]
#[case::flag_true_moves_minimum(json!({"minimum": 5, "exclusiveMinimum": true}), None, Some(5.0))]
#[case::flag_before_minimum(json!({"exclusiveMinimum": true, "minimum": 5}), None, Some(5.0))]
#[case::flag_false_keeps_minimum(json!({"minimum": 5, "exclusiveMinimum": false}), Some(5.0), None)]
#[case::flag_without_minimum(json!({"exclusiveMinimum": true}), None, None)]
#[case::unsigned_number(json!({"exclusiveMinimum": 3}), None, Some(3.0))]
#[case::negative_number(json!({"exclusiveMinimum": -3}), None, Some(-3.0))]
#[case::float_number(json!({"minimum": 1, "exclusiveMinimum": 1.5}), Some(1.0), Some(1.5))]
fn exclusive_minimum_accepts_openapi_30_flag_and_31_number(
    #[case] input: serde_json::Value,
    #[case] minimum: Option<f64>,
    #[case] exclusive_minimum: Option<f64>,
) {
    let schema: Schema = serde_json::from_value(input).unwrap();
    assert_eq!(schema.minimum, minimum);
    assert_eq!(schema.exclusive_minimum, exclusive_minimum);
}

#[rstest]
#[case::flag_true_moves_maximum(json!({"maximum": 9, "exclusiveMaximum": true}), None, Some(9.0))]
#[case::flag_false_keeps_maximum(json!({"maximum": 9, "exclusiveMaximum": false}), Some(9.0), None)]
#[case::number(json!({"exclusiveMaximum": 9}), None, Some(9.0))]
fn exclusive_maximum_accepts_openapi_30_flag_and_31_number(
    #[case] input: serde_json::Value,
    #[case] maximum: Option<f64>,
    #[case] exclusive_maximum: Option<f64>,
) {
    let schema: Schema = serde_json::from_value(input).unwrap();
    assert_eq!(schema.maximum, maximum);
    assert_eq!(schema.exclusive_maximum, exclusive_maximum);
}

#[test]
fn openapi_30_exclusive_flag_serializes_in_31_form() {
    let schema: SchemaRef =
        serde_json::from_value(json!({"type": "integer", "minimum": 0, "exclusiveMinimum": true}))
            .unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"type": "integer", "exclusiveMinimum": 0})
    );
}

#[test]
fn exclusive_bound_rejects_a_non_number_non_boolean() {
    let error = serde_json::from_value::<Schema>(json!({"exclusiveMinimum": "5"})).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("a number or (OpenAPI 3.0) a boolean"),
        "unexpected error: {error}"
    );
}

/// Round 11: a `"null"` in the `type` array must not widen a schema whose
/// `enum` / composition rejects `null` — re-serializing it used to append
/// `null` to the enum or wrap it in `anyOf [.., {type: null}]`.
#[rstest]
#[case::enum_without_null(
    json!({"type": ["string", "null"], "enum": ["a", "b"]}),
    json!({"type": "string", "enum": ["a", "b"]})
)]
#[case::all_of(
    json!({"type": ["object", "null"], "allOf": [{"type": "object"}]}),
    json!({"type": "object", "allOf": [{"type": "object"}]})
)]
#[case::enum_with_null(
    json!({"type": "string", "enum": ["a", null]}),
    json!({"type": "string", "enum": ["a", null]})
)]
#[case::any_of_with_null_branch(
    json!({"type": ["object", "null"], "anyOf": [{"type": "object"}, {"type": "null"}]}),
    json!({"type": ["object", "null"], "anyOf": [{"type": "object"}, {"type": "null"}]})
)]
#[case::plain(json!({"type": ["integer", "null"]}), json!({"type": ["integer", "null"]}))]
fn type_array_null_never_widens_a_schema_that_rejects_null(
    #[case] input: serde_json::Value,
    #[case] expected: serde_json::Value,
) {
    let schema: Schema = serde_json::from_value(input).unwrap();
    assert_eq!(serde_json::to_value(&schema).unwrap(), expected);
}

/// Round 12: a `"null"` in the `type` array next to a `oneOf` / `not` /
/// `allOf` that admits `null` is kept (as `nullable`, re-serialized through
/// the `anyOf [.., {type: null}]` wrapper, the same accepted set); it used
/// to be dropped for every `oneOf` / `allOf` / `not`, narrowing the schema.
#[rstest]
#[case::not_of_non_null_type(json!({"type": ["string", "null"], "not": {"type": "integer"}}), Some(true))]
#[case::not_of_enum_without_null(json!({"type": ["string", "null"], "not": {"enum": ["x"]}}), Some(true))]
#[case::not_of_enum_with_null(json!({"type": ["string", "null"], "not": {"enum": ["x", null]}}), None)]
#[case::not_of_nullable_type(
    json!({"type": ["string", "null"], "not": {"type": ["integer", "null"]}}),
    None
)]
#[case::not_of_null_type(json!({"type": ["string", "null"], "not": {"type": "null"}}), None)]
#[case::not_of_empty(json!({"type": ["string", "null"], "not": {}}), None)]
#[case::all_of_only_null(json!({"type": ["object", "null"], "allOf": [{"type": "null"}]}), Some(true))]
// Round 14: a member admits `null` when it is nullable or type-less, not only
// when it is exactly `{type: null}`.
#[case::all_of_nullable_member(
    json!({"type": ["integer", "null"], "allOf": [{"type": ["integer", "null"]}]}),
    Some(true)
)]
#[case::all_of_typeless_member(json!({"type": ["integer", "null"], "allOf": [{"description": "d"}]}), Some(true))]
#[case::all_of_typeless_enum_without_null(json!({"type": ["string", "null"], "allOf": [{"enum": ["a"]}]}), None)]
#[case::any_of_nullable_member(
    json!({"type": ["string", "null"], "anyOf": [{"type": ["string", "null"]}]}),
    Some(true)
)]
#[case::any_of_empty_member(json!({"type": ["string", "null"], "anyOf": [{"type": "integer"}, {}]}), Some(true))]
#[case::one_of_nullable_member(
    json!({"type": ["string", "null"], "oneOf": [{"type": ["string", "null"]}, {"type": "integer"}]}),
    Some(true)
)]
#[case::one_of_two_null_branches(
    json!({"type": ["string", "null"], "oneOf": [{"type": "null"}, {"type": ["string", "null"]}]}),
    None
)]
fn type_array_null_kept_when_the_composition_admits_null(
    #[case] input: serde_json::Value,
    #[case] nullable: Option<bool>,
) {
    let schema: Schema = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(schema.nullable, nullable, "{input}");
    let output = serde_json::to_value(&schema).unwrap();
    if nullable == Some(true) {
        // The wrapper's `{type: null}` branch keeps `null` accepted.
        assert_eq!(output["anyOf"][1], json!({"type": "null"}), "{output}");
    } else {
        assert!(output.get("anyOf").is_none(), "{output}");
    }
}

/// Round 13: a `$ref` next to `type: [T, "null"]` (or an explicit 3.0
/// `nullable` next to `$ref` plus `type` / `anyOf`) used to deserialize into
/// a nullable `$ref` with a sibling `type` / `anyOf`, which serialization
/// rejects — the loaded document could not be written back.  A type array
/// whose `null` cannot be proven rejected (a `$ref`, sibling or inside
/// `allOf` / `oneOf` / `not`) is kept as the equivalent
/// `anyOf: [{type: T}, {type: null}]`, so the `$ref` stays ANDed with `T` or
/// `null` as written; the explicit `nullable` keeps widening through
/// `anyOf [.., {type: null}]`.
#[rstest]
#[case::ref_with_type_array_null(
    json!({"$ref": "#/components/schemas/User", "type": ["object", "null"]}),
    json!({"$ref": "#/components/schemas/User", "anyOf": [{"type": "object"}, {"type": "null"}]})
)]
#[case::type_array_null_before_ref(
    json!({"type": ["object", "null"], "$ref": "#/components/schemas/User"}),
    json!({"$ref": "#/components/schemas/User", "anyOf": [{"type": "object"}, {"type": "null"}]})
)]
#[case::ref_type_array_null_with_any_of(
    json!({"$ref": "#/components/schemas/User", "type": ["object", "null"], "anyOf": [{"type": "object"}]}),
    json!({
        "$ref": "#/components/schemas/User",
        "anyOf": [{"type": "object"}],
        "allOf": [{"anyOf": [{"type": "object"}, {"type": "null"}]}]
    })
)]
#[case::all_of_ref_type_array_null(
    json!({"type": ["object", "null"], "allOf": [{"$ref": "#/components/schemas/A"}]}),
    json!({
        "allOf": [{"$ref": "#/components/schemas/A"}],
        "anyOf": [{"type": "object"}, {"type": "null"}]
    })
)]
#[case::one_of_ref_type_array_null(
    json!({"type": ["object", "null"], "oneOf": [{"$ref": "#/components/schemas/A"}]}),
    json!({
        "oneOf": [{"$ref": "#/components/schemas/A"}],
        "anyOf": [{"type": "object"}, {"type": "null"}]
    })
)]
#[case::not_ref_type_array_null(
    json!({"type": ["string", "null"], "not": {"$ref": "#/components/schemas/B"}}),
    json!({
        "not": {"$ref": "#/components/schemas/B"},
        "anyOf": [{"type": "string"}, {"type": "null"}]
    })
)]
#[case::all_of_null_and_ref_type_array_null(
    json!({"type": ["object", "null"], "allOf": [{"type": "null"}, {"$ref": "#/components/schemas/A"}]}),
    json!({
        "allOf": [{"type": "null"}, {"$ref": "#/components/schemas/A"}],
        "anyOf": [{"type": "object"}, {"type": "null"}]
    })
)]
#[case::nested_all_of_ref_type_array_null(
    json!({"type": ["string", "null"], "allOf": [{"allOf": [{"$ref": "#/components/schemas/A"}]}]}),
    json!({
        "allOf": [{"allOf": [{"$ref": "#/components/schemas/A"}]}],
        "anyOf": [{"type": "string"}, {"type": "null"}]
    })
)]
// Round 34: the `{type: null}` branch of a `oneOf` next to a `$ref` member is
// not proof of null admission (the `$ref` may admit it too), so the `null`
// is re-expressed as an `anyOf` next to the `oneOf`, not kept as `nullable`.
#[case::one_of_ref_and_null_branch_type_array_null(
    json!({"type": ["object", "null"], "oneOf": [{"$ref": "#/components/schemas/A"}, {"type": "null"}]}),
    json!({
        "oneOf": [{"$ref": "#/components/schemas/A"}, {"type": "null"}],
        "anyOf": [{"type": "object"}, {"type": "null"}]
    })
)]
#[case::explicit_nullable_with_type(
    json!({"$ref": "#/components/schemas/User", "nullable": true, "type": "object"}),
    json!({"anyOf": [{"$ref": "#/components/schemas/User", "type": "object"}, {"type": "null"}]})
)]
#[case::explicit_nullable_with_any_of(
    json!({"$ref": "#/components/schemas/User", "nullable": true, "anyOf": [{"type": "object"}, {"type": "null"}]}),
    json!({"anyOf": [
        {"$ref": "#/components/schemas/User", "anyOf": [{"type": "object"}, {"type": "null"}]},
        {"type": "null"}
    ]})
)]
#[case::explicit_nullable_ref_only(
    json!({"$ref": "#/components/schemas/User", "nullable": true}),
    json!({"anyOf": [{"$ref": "#/components/schemas/User"}, {"type": "null"}]})
)]
fn ref_with_sibling_type_or_any_of_round_trips(
    #[case] input: serde_json::Value,
    #[case] expected: serde_json::Value,
) {
    let schema: Schema = serde_json::from_value(input).unwrap();
    let output = serde_json::to_value(&schema).unwrap();
    assert_eq!(output, expected);
    // The output is a fixed point: it reads back into the same document.
    let again: Schema = serde_json::from_value(output.clone()).unwrap();
    assert_eq!(serde_json::to_value(&again).unwrap(), output);
}

/// `propertyNames` reads into [`Schema::property_names`] and writes back in
/// place (after `maxProperties`); a schema without it never emits the key.
#[test]
fn property_names_round_trips() {
    let input = json!({
        "type": "object",
        "additionalProperties": {"type": "null"},
        "maxProperties": 1,
        "propertyNames": {"not": {"enum": ["A", "B"]}}
    });
    let schema: Schema = serde_json::from_value(input.clone()).unwrap();
    let Some(SchemaRef::Inline(names)) = &schema.property_names else {
        panic!("propertyNames must deserialize inline: {schema:?}");
    };
    assert!(names.not.is_some());
    assert_eq!(serde_json::to_value(&schema).unwrap(), input);
    assert!(
        !serde_json::to_string(&Schema::object())
            .unwrap()
            .contains("propertyNames")
    );
}

#[rstest]
#[case::unknown_name(
    json!("strng"),
    "invalid value: string \"strng\", expected a JSON Schema type name or an array of type names"
)]
#[case::number(
    json!(3),
    "invalid type: integer `3`, expected a JSON Schema type name or an array of type names"
)]
#[case::unknown_array_member(
    json!(["string", "strng"]),
    "invalid value: string \"strng\", expected a JSON Schema type name"
)]
#[case::number_array_member(
    json!(["string", 3]),
    "invalid type: integer `3`, expected a JSON Schema type name"
)]
#[case::empty_array(json!([]), "invalid length 0, expected at least one type name")]
fn bad_type_keyword_names_the_expected_shape_and_value(
    #[case] type_keyword: serde_json::Value,
    #[case] expected: &str,
) {
    let err = serde_json::from_value::<Schema>(json!({ "type": type_keyword })).unwrap_err();

    assert!(
        err.to_string().contains(expected),
        "unexpected error: {err}"
    );
}

/// Round 46 (CJ2-L1): a repeated keyword is refused (`duplicate field`) in a
/// `Schema` and in an inline `SchemaRef`, where it used to keep the last value.
#[rstest]
#[case::type_keyword(r#"{"type":"string","type":"integer"}"#, "type")]
#[case::description_after_inline(
    r#"{"description":"a","type":"string","description":"b"}"#,
    "description"
)]
#[case::nullable(r#"{"nullable":true,"nullable":false}"#, "nullable")]
#[case::exclusive_minimum(
    r#"{"exclusiveMinimum":true,"exclusiveMinimum":false}"#,
    "exclusiveMinimum"
)]
fn repeated_schema_keyword_is_refused(#[case] json: &str, #[case] key: &str) {
    // The message names the repeated keyword, as the derived reads do.
    let expected = format!("duplicate field `{key}`");
    let schema_error = serde_json::from_str::<Schema>(json)
        .expect_err("a repeated keyword must be refused")
        .to_string();
    assert!(schema_error.contains(&expected), "{schema_error}");

    let ref_error = serde_json::from_str::<SchemaRef>(json)
        .expect_err("a repeated keyword must be refused")
        .to_string();
    assert!(ref_error.contains(&expected), "{ref_error}");
}

/// The keywords the refusal does not cover keep their reads: an `x-*` key or
/// an unknown key may repeat, and a repeated `$ref` keeps the latest path.
#[test]
fn repeatable_schema_keys_still_load() {
    let schema: Schema =
        serde_json::from_str(r#"{"x-a":1,"x-a":2,"unknown":1,"unknown":2,"type":"string"}"#)
            .unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"type":"string"})
    );

    let reference: SchemaRef = serde_json::from_str(r##"{"$ref":"#/a","$ref":"#/b"}"##).unwrap();
    assert!(
        matches!(reference, SchemaRef::Inline(schema) if schema.ref_path.as_deref() == Some("#/b"))
    );
}

#[test]
fn unmodelled_schema_keywords_are_dropped_on_load() {
    // Keywords the model does not represent are ignored on load, so a
    // re-serialised spec loses them. Pinned so a change to that is deliberate.
    let schema: Schema = serde_json::from_value(json!({
        "type": "string",
        "const": "a",
        "contentMediaType": "text/plain",
        "$comment": "note",
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"type": "string"})
    );
}

#[rstest]
#[case::description("description")]
#[case::title("title")]
#[case::format("format")]
#[case::pattern("pattern")]
#[case::required("required")]
#[case::items("items")]
#[case::minimum("minimum")]
#[case::nullable("nullable")]
#[case::enum_values("enum")]
#[case::examples("examples")]
#[case::properties("properties")]
#[case::defs("$defs")]
fn null_typed_keyword_reads_as_absent(#[case] key: &str) {
    // The derived reader took `null` as "absent" for these `Option` fields;
    // a typed keyword must not fail the whole document instead.
    let schema: Schema = serde_json::from_value(json!({"type": "string", key: null})).unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"type": "string"})
    );
}

// Round 98 (CJ2-L1): `type` is a typed keyword too, so `null` is absent. It is
// not in the list above because that template already sets `type`.
#[test]
fn null_type_reads_as_absent() {
    let schema: Schema = serde_json::from_value(json!({"type": null, "description": "x"})).unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"description": "x"})
    );
}

// Round 98 (CJ2-L2): a `null` `$ref` is absent whichever key order the object
// is written in, so the object is an ordinary inline schema.
#[rstest]
#[case::null_ref_first(r#"{"$ref":null,"title":"t"}"#)]
#[case::null_ref_last(r#"{"title":"t","$ref":null}"#)]
fn null_ref_with_sibling_keyword_is_inline_schema(#[case] text: &str) {
    let reference: SchemaRef = serde_json::from_str(text).unwrap();
    assert_eq!(
        serde_json::to_value(&reference).unwrap(),
        json!({"title": "t"})
    );
}

#[test]
fn null_ref_alone_is_empty_inline_schema() {
    let reference: SchemaRef = serde_json::from_str(r#"{"$ref":null}"#).unwrap();
    assert!(matches!(reference, SchemaRef::Inline(_)));
    assert_eq!(serde_json::to_value(&reference).unwrap(), json!({}));
}

#[test]
fn null_default_and_example_are_values_not_absence() {
    let schema: Schema =
        serde_json::from_value(json!({"type": "string", "default": null, "examples": [null]}))
            .unwrap();
    assert_eq!(
        serde_json::to_value(&schema).unwrap(),
        json!({"type": "string", "default": null, "examples": [null]})
    );
}

#[test]
fn null_array_element_in_enum_is_still_a_value() {
    let schema: Schema =
        serde_json::from_value(json!({"type": "string", "enum": ["a", null]})).unwrap();
    assert_eq!(
        schema.r#enum,
        Some(vec![json!("a"), serde_json::Value::Null])
    );
}
