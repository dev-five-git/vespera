//! What serde and the server make of a type decides what its component says:
//! the names a map key is written as.

use serde_json::{Value, json};

use super::{generate, post, renamed, schema, stored_post};
use crate::metadata::{CollectedMetadata, StructMetadata};

/// The components of a document in which `Asked` is a request and a response
/// body (`Both`) or a request body alone.
fn components(types: &[(&str, &str)], used: Used) -> Value {
    components_of(types.iter().map(|(name, item)| schema(name, item)), used)
}

#[derive(Clone, Copy)]
enum Used {
    Request,
    Both,
}

fn components_of(types: impl IntoIterator<Item = StructMetadata>, used: Used) -> Value {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.extend(types);
    metadata.routes.push(post("/asked", "ask"));
    let answer = match used {
        Used::Request => "u8",
        Used::Both => "Asked",
    };
    let signature = format!("async fn ask(Json(asked): Json<Asked>) -> Json<{answer}>");
    let document = generate(&metadata, &[stored_post("ask", &signature)]);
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
