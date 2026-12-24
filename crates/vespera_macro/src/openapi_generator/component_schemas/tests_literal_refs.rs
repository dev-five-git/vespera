//! `$ref`s inside literal data (an `example`, `default`, `enum`, ...) are not
//! references, while a property or response named like such a key still is.

use serde_json::{Value, json};

use super::refs::{PathRefs, collect_component_refs, json_path_item_refs};
use super::*;

fn refs_of(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_component_refs(value, &mut out);
    out.sort();
    out.into_iter().map(Cow::into_owned).collect()
}

#[test]
fn literal_data_refs_are_not_references() {
    let order = json!({"$ref": "#/components/schemas/Order"});
    let value = json!({
        "type": "object",
        "example": order,
        "examples": [order],
        "default": order,
        "const": order,
        "enum": [order],
        "allOf": [{"description": "literal", "value": order}],
    });
    assert_eq!(refs_of(&value), Vec::<String>::new());
}

#[test]
fn name_maps_keep_keys_named_like_literal_data() {
    let value = json!({
        "type": "object",
        "properties": {
            "example": {"$ref": "#/components/schemas/Order"},
            "default": {"$ref": "#/components/schemas/Customer"},
            "value": {"$ref": "#/components/schemas/Item"},
        },
        "$defs": {"enum": {"patternProperties": {"const": {"$ref": "#/components/schemas/Tag"}}}},
    });
    assert_eq!(refs_of(&value), ["Customer", "Item", "Order", "Tag"]);
}

#[test]
fn a_real_ref_beside_literal_data_still_counts() {
    let value = json!({
        "$ref": "#/components/schemas/Order",
        "example": {"$ref": "#/components/schemas/Customer"},
    });
    assert_eq!(refs_of(&value), ["Order"]);
}

/// Operation `responses` (keyed by status, so `default` is a name) and the
/// media types under `content` are name maps; their examples are data.
#[test]
fn path_item_refs_split_request_and_response_sides() {
    let item = json!({
        "parameters": [{"name": "q", "in": "query",
            "schema": {"$ref": "#/components/schemas/Query"}}],
        "post": {
            "requestBody": {"content": {"application/json": {
                "schema": {"$ref": "#/components/schemas/Body"},
                "example": {"$ref": "#/components/schemas/Ghost"},
            }}},
            "responses": {
                "default": {"description": "error", "content": {"application/json": {
                    "schema": {"$ref": "#/components/schemas/Error"},
                    "example": {"$ref": "#/components/schemas/Ghost"},
                }}},
                "200": {"description": "ok", "content": {"example": {
                    "schema": {"$ref": "#/components/schemas/Ok"},
                }}},
            },
        },
    });
    let mut refs = PathRefs {
        request: Vec::new(),
        other: Vec::new(),
    };
    json_path_item_refs(&item, &mut refs);
    refs.request.sort();
    refs.other.sort();
    assert_eq!(refs.request, ["Body", "Query"]);
    assert_eq!(refs.other, ["Error", "Ok"]);
    // The typed walk of the same item agrees.
    let typed_item: vespera_core::route::PathItem = serde_json::from_value(item.clone()).unwrap();
    let paths = BTreeMap::from([("/".to_owned(), typed_item)]);
    let mut typed = path_refs(&paths);
    typed.request.sort();
    typed.other.sort();
    assert_eq!((typed.request, typed.other), (refs.request, refs.other));
}

/// A `$ref` in an `example` is not a request-side reference, so the
/// `{Name}Input` view it names is pruned; a property literally named
/// `example` that references the same view keeps it.
#[test]
fn literal_data_ref_does_not_keep_an_input_view() {
    let schema =
        |value: Value| serde_json::from_value::<vespera_core::schema::Schema>(value).unwrap();
    let base = |holder: Value| {
        BTreeMap::from([
            ("Holder".to_string(), schema(holder)),
            ("OrderInput".to_string(), schema(json!({"type": "object"}))),
        ])
    };
    let paths: BTreeMap<String, vespera_core::route::PathItem> = BTreeMap::from([(
        "/orders".to_string(),
        serde_json::from_value(json!({"post": {"requestBody": {"content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/Holder"}}
        }}, "responses": {}}}))
        .unwrap(),
    )]);
    let generated = BTreeSet::from(["OrderInput".to_string()]);

    let mut schemas = base(json!({"type": "object",
        "example": {"$ref": "#/components/schemas/OrderInput"}}));
    prune_unreferenced_inputs(&mut schemas, &paths, &generated);
    assert_eq!(schemas.keys().collect::<Vec<_>>(), ["Holder"]);

    let mut schemas = base(json!({"type": "object", "properties": {
        "example": {"$ref": "#/components/schemas/OrderInput"}}}));
    prune_unreferenced_inputs(&mut schemas, &paths, &generated);
    assert_eq!(schemas.keys().collect::<Vec<_>>(), ["Holder", "OrderInput"]);
}
