//! Round trips of a loaded `type: [T, "null"]` next to composition keywords:
//! the `null` is kept exactly when the composition admits it, which needs the
//! admission checks to recurse through `allOf` / `anyOf` / `oneOf` / `not`.

use super::*;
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
