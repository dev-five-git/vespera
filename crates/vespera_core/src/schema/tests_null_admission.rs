//! Round trips of a loaded `type: [T, "null"]` next to composition keywords:
//! the `null` is kept exactly when the composition admits it, which needs the
//! admission checks to recurse through `allOf` / `anyOf` / `oneOf` / `not`.

use super::*;
use rstest::rstest;
use serde_json::json;

fn round_trip(input: serde_json::Value) -> serde_json::Value {
    let schema: Schema = serde_json::from_value(input).unwrap();
    serde_json::to_value(&schema).unwrap()
}

#[test]
fn not_of_a_non_null_anyof_keeps_the_loaded_null() {
    // `not` of a schema that rejects null admits null, so the type array's
    // `null` survives as the usual nullable-composition wrapper (it was
    // narrowed to `type: string`, rejecting `null`, before).
    let out = round_trip(json!({
        "type": ["string", "null"],
        "not": {"anyOf": [{"type": "integer"}]}
    }));
    assert_eq!(
        out,
        json!({
            "anyOf": [
                {"type": "string", "not": {"anyOf": [{"type": "integer"}]}},
                {"type": "null"}
            ]
        })
    );
}

#[test]
fn allof_with_a_not_of_a_non_null_allof_keeps_the_loaded_null() {
    let out = round_trip(json!({
        "type": ["string", "null"],
        "allOf": [{"not": {"allOf": [{"type": "string"}]}}]
    }));
    assert_eq!(
        out,
        json!({
            "anyOf": [
                {"type": "string", "allOf": [{"not": {"allOf": [{"type": "string"}]}}]},
                {"type": "null"}
            ]
        })
    );
}

#[test]
fn oneof_with_two_null_admitting_branches_drops_the_loaded_null() {
    // `null` matches both the `{type: null}` branch and the `not` branch, so
    // the `oneOf` rejects it: the loaded `null` must not be re-admitted by a
    // wrapper.  Strings fail the `not` branch too, so the schema is empty.
    let out = round_trip(json!({
        "type": ["string", "null"],
        "oneOf": [
            {"type": "null"},
            {"not": {"allOf": [{"type": "string"}]}}
        ]
    }));
    assert_eq!(
        out,
        json!({
            "type": "string",
            "oneOf": [
                {"type": "null"},
                {"not": {"allOf": [{"type": "string"}]}}
            ]
        })
    );
}

#[test]
fn allof_with_a_rejecting_member_drops_the_loaded_null() {
    let out = round_trip(json!({
        "type": ["string", "null"],
        "allOf": [{"type": "integer"}]
    }));
    assert_eq!(
        out,
        json!({"type": "string", "allOf": [{"type": "integer"}]})
    );
}

#[test]
fn allof_with_a_oneof_of_rejecting_members_drops_the_loaded_null() {
    let out = round_trip(json!({
        "type": ["string", "null"],
        "allOf": [{"oneOf": [{"type": "integer"}, {"type": "number"}]}]
    }));
    assert_eq!(
        out,
        json!({
            "type": "string",
            "allOf": [{"oneOf": [{"type": "integer"}, {"type": "number"}]}]
        })
    );
}

#[test]
fn allof_with_a_not_of_null_drops_the_loaded_null() {
    let out = round_trip(json!({
        "type": ["string", "null"],
        "allOf": [{"not": {"type": "null"}}]
    }));
    assert_eq!(
        out,
        json!({"type": "string", "allOf": [{"not": {"type": "null"}}]})
    );
}

#[test]
fn not_of_a_oneof_that_two_null_admitting_members_reject_keeps_the_loaded_null() {
    // `{required: [..]}` admits `null` (keywords for objects only), so the
    // `oneOf` matches twice for `null` and rejects it; its `not` admits it.
    let out = round_trip(json!({
        "type": ["object", "null"],
        "not": {"oneOf": [{"required": ["a"]}, {"required": ["b"]}]}
    }));
    assert_eq!(
        out,
        json!({
            "anyOf": [
                {"type": "object", "not": {"oneOf": [{"required": ["a"]}, {"required": ["b"]}]}},
                {"type": "null"}
            ]
        })
    );
}

#[test]
fn oneof_whose_not_branch_admits_null_drops_the_loaded_null() {
    // Both branches admit `null` (`{type: null}`, and `not` of a `oneOf` that
    // `null` fails to match twice), so the outer `oneOf` rejects it.
    let out = round_trip(json!({
        "type": ["string", "null"],
        "oneOf": [
            {"type": "null"},
            {"not": {"oneOf": [{"minLength": 1}, {"maxLength": 5}]}}
        ]
    }));
    assert_eq!(
        out,
        json!({
            "type": "string",
            "oneOf": [
                {"type": "null"},
                {"not": {"oneOf": [{"minLength": 1}, {"maxLength": 5}]}}
            ]
        })
    );
}

#[test]
fn anyof_of_rejecting_members_drops_the_loaded_null() {
    let out = round_trip(json!({
        "type": ["string", "null"],
        "anyOf": [{"type": "integer"}]
    }));
    assert_eq!(
        out,
        json!({"type": "string", "anyOf": [{"type": "integer"}]})
    );
}

/// An unresolvable `$ref` makes the composition `Unknown`: the loaded type
/// array is kept as the equivalent `anyOf [{type: T}, {type: null}]`, neither
/// narrowed nor widened.
#[rstest]
#[case::one_of(json!({
    "type": ["string", "null"],
    "oneOf": [{"$ref": "#/components/schemas/Other"}, {"type": "string"}]
}))]
#[case::any_of(json!({
    "type": ["string", "null"],
    "anyOf": [{"$ref": "#/components/schemas/Other"}, {"type": "integer"}]
}))]
#[case::all_of(json!({
    "type": ["string", "null"],
    "allOf": [{"$ref": "#/components/schemas/Other"}]
}))]
#[case::not(json!({
    "type": ["string", "null"],
    "not": {"$ref": "#/components/schemas/Other"}
}))]
#[case::inline_ref_with_a_sibling(json!({
    "type": ["string", "null"],
    "allOf": [{"$ref": "#/components/schemas/Other", "description": "d"}]
}))]
#[case::ref_with_a_rejecting_member(json!({
    "type": ["string", "null"],
    "allOf": [{"$ref": "#/components/schemas/Other"}, {"type": "integer"}]
}))]
fn type_array_is_kept_when_a_ref_makes_null_unknown(#[case] input: serde_json::Value) {
    // The wrapper is the top-level `anyOf`, or an `allOf` member when the
    // schema already has an `anyOf`.
    let out = round_trip(input.clone());
    let text = out.to_string();
    assert!(
        text.contains(r#"[{"type":"string"},{"type":"null"}]"#),
        "{out}"
    );
    assert!(out.get("type").is_none(), "{input}");
}
