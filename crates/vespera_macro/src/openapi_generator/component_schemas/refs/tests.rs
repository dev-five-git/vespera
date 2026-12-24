//! Differential tests: the typed walk finds exactly the `$ref`s the JSON walk
//! of the serialized model finds (the walk it replaces), and the typed rename
//! writes what the JSON rewrite of the serialized model writes, over the
//! committed example documents and hand-built edge cases.

use rstest::rstest;
use serde_json::{Value, json};
use vespera_core::{openapi::OpenApi, route::PathItem, schema::Schema};

use super::*;

/// The JSON walk of `schema`'s serialization (nothing when it does not
/// serialize), sorted.
fn json_schema_refs(schema: &Schema) -> Vec<String> {
    let mut out = Vec::new();
    let serialized = serde_json::to_value(schema).unwrap_or_default();
    collect_component_refs(&serialized, &mut out);
    sorted(out)
}

fn sorted(names: Vec<Name<'_>>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().map(Cow::into_owned).collect();
    names.sort();
    names
}

/// The text of `map` once it was serialized, its `$ref`s were rewritten and it
/// was read back: how the generator renamed components before. Nothing when it
/// does not serialize.
fn read_back<T: serde::Serialize + serde::de::DeserializeOwned>(
    map: &BTreeMap<String, T>,
    renames: &BTreeMap<String, String>,
) -> Option<String> {
    let mut value = serde_json::to_value(map).ok()?;
    crate::router_codegen::rewrite_schema_refs(&mut value, renames);
    let map: BTreeMap<String, T> = serde_json::from_value(value).unwrap();
    Some(serde_json::to_string(&map).unwrap())
}

/// The typed rename of `names` writes the text [`read_back`] does, the order of
/// the keywords included. The new names need escapes in a `$ref`.
fn assert_renames_agree(
    mut schemas: BTreeMap<String, Schema>,
    mut paths: BTreeMap<String, PathItem>,
    names: Vec<String>,
) {
    let renames: BTreeMap<String, String> = names
        .into_iter()
        .map(|name| (name.clone(), format!("{name}/New é")))
        .collect();
    let expected = (read_back(&schemas, &renames), read_back(&paths, &renames));
    rename_refs(&mut schemas, &mut paths, &renames);
    let typed = (
        serde_json::to_string(&schemas).ok(),
        serde_json::to_string(&paths).ok(),
    );
    assert_eq!(typed, expected);
}

/// The typed walk of `schema`, sorted; nothing when it does not serialize.
fn typed_schema_refs(schema: &Schema) -> Vec<String> {
    let mut out = Vec::new();
    if !schema_refs(schema, &mut out) {
        out.clear();
    }
    sorted(out)
}

/// `(request, other)` of the JSON walk over `item`'s serialization, sorted.
fn json_item_refs(item: &PathItem) -> (Vec<String>, Vec<String>) {
    let mut refs = PathRefs {
        request: Vec::new(),
        other: Vec::new(),
    };
    let serialized = serde_json::to_value(item).unwrap_or_default();
    json_path_item_refs(&serialized, &mut refs);
    (sorted(refs.request), sorted(refs.other))
}

/// `(request, other)` of [`path_refs`] over `item` alone, sorted.
fn typed_item_refs(item: &PathItem) -> (Vec<String>, Vec<String>) {
    let paths = BTreeMap::from([("/".to_owned(), item.clone())]);
    let refs = path_refs(&paths);
    (sorted(refs.request), sorted(refs.other))
}

/// Every component and path item of a document.
fn assert_document_agrees(document: &OpenApi) {
    let schemas = document
        .components
        .as_ref()
        .and_then(|components| components.schemas.as_ref());
    for (name, schema) in schemas.into_iter().flatten() {
        assert_eq!(
            typed_schema_refs(schema),
            json_schema_refs(schema),
            "component {name}"
        );
    }
    for (path, item) in &document.paths {
        assert_eq!(typed_item_refs(item), json_item_refs(item), "path {path}");
    }
    let schemas = schemas.cloned().unwrap_or_default();
    let names = schemas.keys().cloned().collect();
    assert_renames_agree(schemas, document.paths.clone(), names);
}

/// The committed example documents (every schema shape the generator emits
/// for them).
#[rstest]
#[case::axum_example("examples/axum-example/openapi.json")]
#[case::landing("apps/landing/openapi.json")]
fn committed_documents_agree(#[case] relative: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    let text = std::fs::read_to_string(path).unwrap();
    let document: OpenApi = serde_json::from_str(&text).unwrap();
    assert!(!document.paths.is_empty());
    assert_document_agrees(&document);
}

fn schema(value: Value) -> Schema {
    serde_json::from_value(value).unwrap()
}

/// Hand-built schemas covering every keyword that can carry a `$ref`, the
/// literal-data keys, and the shapes whose serialization fails.
#[rstest]
#[case::plain_ref(Schema { ref_path: Some("#/components/schemas/A".into()), ..Schema::default() })]
#[case::nullable_ref(Schema::nullable_reference("#/components/schemas/A".into()))]
#[case::nullable_ref_with_siblings(Schema {
    description: Some("the parent".into()),
    default: Some(Value::Null),
    read_only: Some(true),
    ..Schema::nullable_reference("#/components/schemas/A".into())
})]
#[case::nullable_ref_with_composition(Schema {
    description: Some("the parent".into()),
    all_of: Some(vec![SchemaRef::Ref(vespera_core::schema::Reference::new("#/components/schemas/B".into()))]),
    ..Schema::nullable_reference("#/components/schemas/A".into())
})]
#[case::nullable_ref_with_type(Schema {
    schema_type: Some(vespera_core::schema::SchemaType::String),
    ..Schema::nullable_reference("#/components/schemas/A".into())
})]
#[case::nullable_ref_with_any_of(Schema {
    any_of: Some(vec![SchemaRef::Ref(vespera_core::schema::Reference::new("#/components/schemas/B".into()))]),
    ..Schema::nullable_reference("#/components/schemas/A".into())
})]
#[case::non_finite_constraint(Schema {
    minimum: Some(f64::NAN),
    items: Some(SchemaRef::Ref(vespera_core::schema::Reference::new("#/components/schemas/A".into()))),
    ..Schema::default()
})]
#[case::nested_non_finite(Schema {
    properties: Some(BTreeMap::from([("a".to_owned(), SchemaRef::Inline(Box::new(Schema {
        maximum: Some(f64::INFINITY),
        ..Schema::default()
    })))])),
    ref_path: Some("#/components/schemas/A".into()),
    ..Schema::default()
})]
#[case::every_keyword(schema(json!({
    "$ref": "#/components/schemas/Self",
    "items": {"$ref": "#/components/schemas/Item"},
    "prefixItems": [{"$ref": "#/components/schemas/First"}, {"type": "string"}],
    "properties": {
        "example": {"$ref": "#/components/schemas/NamedExample"},
        "$ref": {"$ref": "#/components/schemas/NamedRef"},
        "nested": {"type": "object", "additionalProperties": {"$ref": "#/components/schemas/Extra"}}
    },
    "propertyNames": {"$ref": "#/components/schemas/Key"},
    "allOf": [{"$ref": "#/components/schemas/All"}],
    "anyOf": [{"$ref": "#/components/schemas/Any"}, {"type": "null"}],
    "oneOf": [{"$ref": "#/components/schemas/One"}],
    "not": {"$ref": "#/components/schemas/Not"},
    "discriminator": {"propertyName": "kind", "mapping": {
        "$ref": "#/components/schemas/Mapped", "value": "#/components/schemas/Literal"
    }},
    "$defs": {"default": {"$ref": "#/components/schemas/Def", "description": "kept inline"}},
    "default": {"$ref": "#/components/schemas/Default"},
    "examples": [{"$ref": "#/components/schemas/Example"}],
    "enum": [{"$ref": "#/components/schemas/Enum"}],
    "minimum": 1,
    "description": "#/components/schemas/Text",
    "$dynamicRef": "#/components/schemas/Dynamic"
})))]
#[case::nullable_composition(Schema {
    nullable: Some(true),
    one_of: Some(vec![SchemaRef::Ref(vespera_core::schema::Reference::new("#/components/schemas/A".into()))]),
    ..Schema::default()
})]
#[case::other_prefix(schema(json!({"$ref": "#/components/responses/A", "items": {"$ref": "other.json#/A"}})))]
#[case::boolean_additional(schema(json!({"type": "object", "additionalProperties": false})))]
#[case::escapes_and_suffixes(schema(json!({
    "$ref": "#/components/schemas/A~1B/properties/x",
    "items": {"$ref": "#/components/schemas/C%20D"},
    "not": {"$ref": "#/components/schemas/E%2Fy"},
    "propertyNames": {"$ref": "#/components/schemas/F/items"}
})))]
fn schemas_agree(#[case] schema: Schema) {
    let names = json_schema_refs(&schema);
    assert_eq!(typed_schema_refs(&schema), names);
    let schemas = BTreeMap::from([("default".to_owned(), schema)]);
    assert_renames_agree(schemas, BTreeMap::new(), names);
}

fn path_item(value: Value) -> PathItem {
    serde_json::from_value(value).unwrap()
}

/// Hand-built path items: request and response sides, headers, encodings,
/// links, callbacks, extensions and a schema that does not serialize.
#[rstest]
#[case::every_slot(path_item(json!({
    "parameters": [{"name": "q", "in": "query", "schema": {"$ref": "#/components/schemas/PathQuery"}}],
    "summary": "#/components/schemas/Ignored",
    "post": {
        "parameters": [{"name": "h", "in": "header", "content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/HeaderContent"}}
        }, "examples": {"x": {"value": {"$ref": "#/components/schemas/ParamExample"}}}}],
        "requestBody": {"content": {"multipart/form-data": {
            "schema": {"$ref": "#/components/schemas/Body"},
            "example": {"$ref": "#/components/schemas/BodyExample"},
            "encoding": {"file": {"headers": {"X-Part": {"schema": {"$ref": "#/components/schemas/PartHeader"}}}}}
        }}},
        "responses": {
            "default": {"description": "error", "content": {
                "application/json": {"schema": {"$ref": "#/components/schemas/Error"}}
            }},
            "200": {
                "description": "ok",
                "headers": {"X-Rate": {
                    "schema": {"$ref": "#/components/schemas/Rate"},
                    "content": {"text/plain": {"schema": {"$ref": "#/components/schemas/RateText"}}}
                }},
                "links": {
                    "$ref": "#/components/schemas/LinkKey",
                    "value": {"$ref": "#/components/schemas/LinkLiteral"},
                    "content": {"next": {"$ref": "#/components/schemas/LinkName"}},
                    "next": {"operationId": "get", "requestBody": {"$ref": "#/components/schemas/LinkBody"}}
                }
            }
        },
        "callbacks": {"onEvent": {"{$request.body#/url}": {"post": {
            "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Event"}}}},
            "responses": {"200": {"description": "ok"}}
        }}}},
        "security": [{"$ref": ["scope"]}],
        "x-extra": {"$ref": "#/components/schemas/Extension", "properties": {"a": {"$ref": "#/components/schemas/ExtensionProp"}}}
    },
    "get": {"responses": {"200": {"description": "ok", "content": {
        "application/json": {"schema": {"type": "array", "items": {"$ref": "#/components/schemas/Item"}}}
    }}}}
})))]
#[case::empty(path_item(json!({})))]
fn path_items_agree(#[case] item: PathItem) {
    let (mut names, other) = json_item_refs(&item);
    assert_eq!(typed_item_refs(&item), (names.clone(), other.clone()));
    names.extend(other);
    let paths = BTreeMap::from([("/default".to_owned(), item)]);
    assert_renames_agree(BTreeMap::new(), paths, names);
}

/// A path item holding a schema that does not serialize contributes nothing,
/// on either side, as the JSON walk of its failed serialization did.
#[test]
fn unserializable_path_item_contributes_nothing() {
    let mut item = path_item(json!({
        "parameters": [{"name": "q", "in": "query", "schema": {"$ref": "#/components/schemas/Query"}}],
        "get": {"responses": {"200": {"description": "ok", "content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/Ok"}}
        }}}}
    }));
    let response = item.get.as_mut().unwrap().responses.get_mut("200").unwrap();
    let media = response
        .content
        .as_mut()
        .unwrap()
        .get_mut("application/json")
        .unwrap();
    media.schema = Some(SchemaRef::Inline(Box::new(Schema {
        multiple_of: Some(f64::NAN),
        ..Schema::default()
    })));
    assert_eq!(typed_item_refs(&item), (Vec::new(), Vec::new()));
    assert_eq!(typed_item_refs(&item), json_item_refs(&item));
}

/// `callbacks` that do not serialize fail the whole item too.
#[test]
fn unserializable_callback_fails_the_item() {
    let mut item = path_item(json!({
        "post": {
            "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Body"}}}},
            "responses": {"200": {"description": "ok"}},
            "callbacks": {"onEvent": {"/hook": {"post": {"responses": {"200": {"description": "ok"}}}}}}
        }
    }));
    let hook = item.post.as_mut().unwrap().callbacks.as_mut().unwrap();
    let operation = hook
        .get_mut("onEvent")
        .and_then(|callback| callback.get_mut("/hook"))
        .and_then(|inner| inner.post.as_mut())
        .unwrap();
    let mut body: vespera_core::route::RequestBody =
        serde_json::from_value(json!({"content": {"application/json": {}}})).unwrap();
    body.content.get_mut("application/json").unwrap().schema =
        Some(SchemaRef::Inline(Box::new(Schema {
            exclusive_maximum: Some(f64::NEG_INFINITY),
            ..Schema::default()
        })));
    operation.request_body = Some(body);
    assert_eq!(typed_item_refs(&item), (Vec::new(), Vec::new()));
    assert_eq!(typed_item_refs(&item), json_item_refs(&item));
}

/// `reach` follows the typed refs transitively and skips a component that
/// does not serialize, as the JSON walk did.
#[test]
fn reach_follows_refs_and_skips_unserializable_components() {
    let schemas = BTreeMap::from([
        (
            "A".to_owned(),
            schema(json!({"items": {"$ref": "#/components/schemas/B"}})),
        ),
        (
            "B".to_owned(),
            schema(json!({"$defs": {"x": {"$ref": "#/components/schemas/C"}}})),
        ),
        (
            "C".to_owned(),
            Schema {
                minimum: Some(f64::NAN),
                ref_path: Some("#/components/schemas/D".into()),
                ..Schema::default()
            },
        ),
        ("D".to_owned(), Schema::default()),
    ]);
    let reached = reach(&schemas, vec!["A".into(), "Missing".into()]);
    assert_eq!(reached, BTreeSet::from(["A", "B", "C"]));
}
