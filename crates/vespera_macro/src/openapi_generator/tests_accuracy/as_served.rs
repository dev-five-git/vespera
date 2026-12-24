//! What serde and the server make of a type decides what its component says:
//! the names a map key is written as, the `Option` garde asks a request for.

use serde_json::{Value, json};

use super::{generate, post, renamed, schema, stored_post};
use crate::metadata::{CollectedMetadata, StructMetadata};

/// The components of a document whose handler reads `Asked`, answers it, or both.
fn components(types: &[(&str, &str)], used: Used) -> Value {
    components_of(types.iter().map(|(name, item)| schema(name, item)), used)
}

#[derive(Clone, Copy)]
enum Used {
    Request,
    Response,
    Both,
}

fn components_of(types: impl IntoIterator<Item = StructMetadata>, used: Used) -> Value {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.extend(types);
    metadata.routes.push(post("/asked", "ask"));
    let signature = match used {
        Used::Request => "async fn ask(Json(asked): Json<Asked>) -> Json<u8>",
        Used::Response => "async fn ask() -> Json<Asked>",
        Used::Both => "async fn ask(Json(asked): Json<Asked>) -> Json<Asked>",
    };
    let document = generate(&metadata, &[stored_post("ask", signature)]);
    let document = serde_json::to_value(document).unwrap();
    let text = document.to_string();
    let components = &document["components"]["schemas"];
    for reference in text.split("#/components/schemas/").skip(1) {
        let name = reference.split('"').next().unwrap();
        assert!(components.get(name).is_some(), "{name} in {text}");
    }
    components.clone()
}

/// The key of a map is of the view its map is in, and a type a document names
/// only as a key has its component.
#[test]
fn the_names_of_a_map_are_of_its_view() {
    let types = || {
        [
            schema("Asked", "struct Asked { by: BTreeMap<Kind, u8> }"),
            renamed(
                "Sort",
                "Kind",
                "#[schema(name = \"Sort\")] enum Kind { #[serde(alias = \"a\")] A, B }",
            ),
        ]
    };
    let names = |components: &Value, component: &str| {
        components[component]["properties"]["by"]["propertyNames"].clone()
    };
    let reference = |name: &str| json!({ "$ref": format!("#/components/schemas/{name}") });

    let both = components_of(types(), Used::Both);
    assert_eq!(names(&both, "Asked"), reference("Sort"));
    assert_eq!(names(&both, "AskedInput"), reference("SortInput"));
    assert_eq!(both["Sort"]["enum"], json!(["A", "B"]));
    assert_eq!(both["SortInput"]["enum"], json!(["A", "a", "B"]));

    let request = components_of(types(), Used::Request);
    assert_eq!(names(&request, "Asked"), reference("Sort"));
    assert_eq!(request["Sort"], both["SortInput"]);
    assert_eq!(request.as_object().unwrap().len(), 2);
}

/// A key adds no component: what is written of a newtype is in its map.
#[test]
fn the_names_of_a_newtype_key_are_written_out() {
    let types = [
        (
            "Asked",
            "struct Asked { by: HashMap<UserId, HashMap<Code, u8>> }",
        ),
        ("UserId", "struct UserId(i64);"),
        (
            "Code",
            "#[serde(try_from = \"Raw\", into = \"Raw\")] struct Code(u8);",
        ),
        ("Raw", "#[serde(transparent)] struct Raw { of: Uuid }"),
    ];
    for used in [Used::Request, Used::Both] {
        let components = components(&types, used);
        assert_eq!(
            components["Asked"]["properties"]["by"],
            json!({
                "type": "object",
                "propertyNames": { "type": "string", "pattern": "^(0|-?[1-9][0-9]*)$" },
                "additionalProperties": {
                    "type": "object",
                    "propertyNames": { "type": "string", "format": "uuid" },
                    "additionalProperties": {
                        "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255
                    }
                }
            })
        );
    }
}

/// `#[garde(required)]` refuses a request without the value: the component of a
/// request requires it, and a response may still hold a `null`. A type used one
/// way has one component.
#[test]
fn a_required_option_is_one_of_requests_alone() {
    let ruled = [(
        "Asked",
        "struct Asked { #[garde(required)] by: Option<String> }",
    )];
    let plain = [("Asked", "struct Asked { by: Option<String> }")];
    let request = json!({
        "type": "object",
        "properties": { "by": { "type": "string" } },
        "required": ["by"]
    });
    let response = components(&plain, Used::Response);
    assert_eq!(components(&ruled, Used::Response), response);
    assert_eq!(
        components(&ruled, Used::Request),
        json!({ "Asked": request })
    );
    let both = json!({ "Asked": response["Asked"], "AskedInput": request });
    assert_eq!(components(&ruled, Used::Both), both);
}

/// Where a request may leave the value out and a response does so for a `None`,
/// both say the same: a value that is never `null`.
#[test]
fn a_required_option_with_a_default_of_its_own_has_one_component() {
    let asked = "struct Asked {
        #[garde(required)]
        #[serde(default = \"by\", skip_serializing_if = \"Option::is_none\")]
        by: Option<String>,
    }";
    let components = components(&[("Asked", asked)], Used::Both);
    let asked = json!({ "type": "object", "properties": { "by": { "type": "string" } } });
    assert_eq!(components, json!({ "Asked": asked }));
}

/// A generic type named alone is the one of its parameters' defaults, in both
/// views and wherever the name stands.
#[test]
fn a_type_named_without_arguments_has_those_of_its_defaults() {
    let types = [
        ("User", "struct User { #[serde(default)] name: String }"),
        (
            "Asked",
            "struct Asked<T = User, M = Vec<T>, const N: usize = 2> { data: T, more: M, pair: [T; N] }",
        ),
    ];
    let of = |user: &str| {
        let user = json!({ "$ref": format!("#/components/schemas/{user}") });
        json!({
            "type": "object",
            "properties": {
                "data": user,
                "more": { "type": "array", "items": user },
                "pair": { "type": "array", "items": user, "minItems": 2, "maxItems": 2 }
            },
            "required": ["data", "more", "pair"]
        })
    };
    let both = components(&types, Used::Both);
    assert_eq!(both["Asked"], of("User"));
    assert_eq!(both["AskedInput"], of("UserInput"));
    for used in [Used::Request, Used::Response] {
        let components = components(&types, used);
        assert_eq!(components["Asked"], of("User"));
        assert_eq!(components.as_object().unwrap().len(), 2);
    }
}

/// The type with its defaults is still itself where it names itself, and what it
/// has is there for whoever flattens it.
#[test]
fn a_type_named_without_arguments_is_itself_and_may_be_flattened() {
    let types = [
        (
            "Asked",
            "struct Asked { #[serde(flatten)] tree: Tree, by: BTreeMap<String, Node<u8>> }",
        ),
        (
            "Tree",
            "#[serde(deny_unknown_fields)] struct Tree<T = u16> { value: T, kids: Vec<Tree<T>>, all: Vec<Self> }",
        ),
        (
            "Node",
            "enum Node<T = String> { Leaf(T), Pair(Box<Node<T>>, Box<Node>) }",
        ),
    ];
    let components = components(&types, Used::Response);
    let tree = json!({ "type": "array", "items": { "$ref": "#/components/schemas/Tree" } });
    let value = json!({ "type": "integer", "format": "uint16", "minimum": 0, "maximum": 65535 });
    assert_eq!(
        components["Tree"]["properties"],
        json!({ "value": value, "kids": tree, "all": tree })
    );
    assert_eq!(components["Asked"]["properties"]["value"], value);
    let leaf = |component: &str| components[component]["oneOf"][0]["properties"]["Leaf"].clone();
    let pair = |component: &str| {
        let pair = &components[component]["oneOf"][1]["properties"]["Pair"];
        pair["prefixItems"].clone()
    };
    let reference = |name: &str| json!({ "$ref": format!("#/components/schemas/{name}") });
    assert_eq!(leaf("Node"), json!({ "type": "string" }));
    assert_eq!(pair("Node"), json!([reference("Node"), reference("Node")]));
    assert_eq!(leaf("Node_u8")["maximum"], 255);
    assert_eq!(
        pair("Node_u8"),
        json!([reference("Node_u8"), reference("Node")])
    );
    assert_eq!(components.as_object().unwrap().len(), 4);
}

/// A parameter without a default is any value in the component of its type, which
/// nothing names alone.
#[test]
fn a_parameter_without_a_default_is_any_value() {
    let types = [
        ("Asked", "struct Asked { page: Page<u8> }"),
        ("Page", "struct Page<T, M = String> { data: T, meta: M }"),
    ];
    let components = components(&types, Used::Response);
    let any = json!({ "data": {}, "meta": {} });
    assert_eq!(components["Page"]["properties"], any);
    let page = &components["Asked"]["properties"]["page"]["properties"];
    assert_eq!(page["meta"], json!({ "type": "string" }));
}

/// A type serde converts on its way in and out is the one it is converted
/// through, on each side as that one is.
#[test]
fn a_converted_type_has_the_views_of_the_other() {
    let asked = r#"#[serde(from = "Decimal", into = "Decimal")] struct Asked { cents: i64 }"#;
    let text = json!({ "type": "string", "format": "decimal" });
    let read = json!({ "anyOf": [&text, { "type": "number" }] });
    let both = json!({ "Asked": &text, "AskedInput": read });
    assert_eq!(components(&[("Asked", asked)], Used::Both), both);
}

/// serde writes a `PhantomData` as `null` and asks a request for it, and a
/// flattened one is no key at all.
#[test]
fn a_marker_is_a_null_of_both_views() {
    let asked = "struct Asked<T = u8> {
        of: PhantomData<T>,
        #[serde(flatten)]
        also: std::marker::PhantomData<T>,
        #[serde(default)]
        by: PhantomData<T>,
    }";
    let null = json!({ "type": "null" });
    let of = |required: Value| {
        json!({
            "type": "object",
            "properties": { "of": &null, "by": { "type": "null", "default": null } },
            "required": required
        })
    };
    let components = components(&[("Asked", asked)], Used::Both);
    let both = json!({ "Asked": of(json!(["of", "by"])), "AskedInput": of(json!(["of"])) });
    assert_eq!(components, both);
}
