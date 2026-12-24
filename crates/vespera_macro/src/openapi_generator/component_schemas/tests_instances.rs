//! The recursive generic instances (`Folder_u8`) a type's fields materialise.

use rstest::rstest;
use serde_json::{Value, json};

use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::openapi_generator::generate_openapi_doc_with_metadata;

/// The component schemas of a crate declaring `types` (name, definition).
fn schemas<'a>(types: impl IntoIterator<Item = (&'a str, &'a str)>) -> Value {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = types
        .into_iter()
        .map(|(name, definition)| StructMetadata::new(name.to_string(), definition.to_string()))
        .collect();
    let document = generate_openapi_doc_with_metadata(None, None, None, None, &metadata, None, &[]);
    serde_json::to_value(&document).unwrap()["components"]["schemas"].take()
}

/// `Folder<T>` and `File<T>` name each other. Whether a field is documented as
/// a reference to one of them or as an inlined one naming the other depends on
/// that field alone, not on the types built before it (on the same thread: on
/// the number of cores).
#[test]
fn a_types_instances_do_not_depend_on_the_other_types() {
    let types = [
        ("Drive", "struct Drive { root: Folder<u8> }"),
        ("Upload", "struct Upload { file: File<u8> }"),
        ("Folder", "struct Folder<T> { files: Vec<File<T>>, tag: T }"),
        (
            "File",
            "struct File<T> { parent: Option<Box<Folder<T>>>, tag: T }",
        ),
    ];
    let built = schemas(types);
    assert_eq!(
        built["Drive"]["properties"]["root"]["$ref"],
        "#/components/schemas/Folder_u8"
    );
    assert_eq!(
        built["Upload"]["properties"]["file"]["$ref"],
        "#/components/schemas/File_u8"
    );
    assert_eq!(schemas(types.into_iter().rev()), built);
}

/// The default of a field in an instance is its type's: a type of the crate's
/// own called `Date` or `Time` has none, the builtin of that name has its zero.
#[test]
fn an_instance_defaults_no_type_of_the_crate_like_a_builtin() {
    let page = "struct Page<T> { #[serde(default)] on: Date, #[serde(default)] item: T }";
    let built = schemas([
        (
            "Holder",
            "struct Holder { date: Page<Date>, time: Page<Time<u8>>, naive: Page<NaiveDate> }",
        ),
        ("Page", page),
        ("Date", "struct Date { year: u8 }"),
        ("Time", "struct Time<T> { at: T }"),
    ]);
    let date = json!({ "$ref": "#/components/schemas/Date" });
    let number = json!({ "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 });
    let time = json!({ "type": "object", "properties": { "at": number }, "required": ["at"] });
    let naive = json!({ "type": "string", "format": "date", "default": "1970-01-01" });
    let pages = &built["Holder"]["properties"];
    for (page, item) in [("date", &date), ("time", &time), ("naive", &naive)] {
        let fields = &pages[page]["properties"];
        assert_eq!((&fields["on"], &fields["item"]), (&date, item), "{page}");
    }
}

/// `Node_u8` of a crate whose `Holder` names it or the `Part` it flattens.
fn node(holder: &str, part: &str) -> Value {
    let node = "struct Node<T> { id: String, #[serde(flatten)] part: Part<T> }";
    schemas([("Holder", holder), ("Node", node), ("Part", part)])["Node_u8"].take()
}

/// A flattened member is written into its object: an enum takes the other keys
/// too and a unit variant is a key, a closed struct is not closed, a key of
/// both may be either's. That holds as well where the recursion was entered at
/// the member's type, which is then still being built.
#[rstest]
#[case::an_enum("enum Part<T> { Empty, Text(T), Many(Vec<Node<T>>) }")]
#[case::a_closed_struct(
    "#[serde(deny_unknown_fields)] struct Part<T> { nodes: Vec<Node<T>>, tag: T }"
)]
#[case::a_key_of_both("struct Part<T> { nodes: Vec<Node<T>>, id: T }")]
#[case::a_map("struct Part<T> { nodes: Vec<Node<T>>, #[serde(flatten)] rest: HashMap<String, T> }")]
fn a_flattened_instance_is_opened_wherever_the_recursion_starts(#[case] part: &str) {
    let expected = node("struct Holder { it: Node<u8> }", part);
    assert!(expected.is_object());
    for holder in [
        "struct Holder { it: Part<u8> }",
        "struct Holder { it: Vec<Option<Part<u8>>>, node: Node<u8> }",
        "struct Holder { n: u8, #[serde(flatten)] it: Part<u8> }",
    ] {
        assert_eq!(node(holder, part), expected, "{holder}");
    }
}

/// A type flattening itself ends: the inner object's keys are its own.
#[test]
fn an_instance_flattened_into_itself_has_its_own_keys() {
    let own = "struct Own<T> { a: T, #[serde(flatten)] own: Option<Box<Own<T>>> }";
    assert_eq!(
        schemas([("Holder", "struct Holder { it: Own<u8> }"), ("Own", own)])["Own_u8"],
        json!({
            "type": "object",
            "properties": {
                "a": { "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 }
            },
            "required": ["a"]
        })
    );
}

/// Nor do types flattening each other double the schema at every level: an
/// object holds the keys of each of them once.
#[test]
fn instances_flattened_into_each_other_stay_small() {
    let wide = "struct Wide<T> { a: T, #[serde(flatten)] one: Option<Box<Wide<u8>>>, \
                #[serde(flatten)] two: Option<Box<Wide<i64>>>, \
                #[serde(flatten)] three: Option<Box<Wide<bool>>> }";
    let built = schemas([
        ("Holder", "struct Holder { it: Wide<char> }"),
        ("Wide", wide),
    ]);
    let size = built.to_string().len();
    assert!(size < 10_000, "{size}");
}

/// What serde writes for a node: `{"id": "a", "Empty": null}`,
/// `{"id": "a", "Text": 1}` or `{"id": "a", "Many": [..]}`.
#[test]
fn a_flattened_recursive_enum_has_a_key_per_variant() {
    let key = |name: &str, value: Value| json!({ "type": "object", "properties": { name: value }, "required": [name] });
    let number = json!({ "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 });
    let nodes = json!({ "type": "array", "items": { "$ref": "#/components/schemas/Node_u8" } });
    assert_eq!(
        node(
            "struct Holder { it: Part<u8> }",
            "enum Part<T> { Empty, Text(T), Many(Vec<Node<T>>) }"
        ),
        json!({ "allOf": [
            key("id", json!({ "type": "string" })),
            { "oneOf": [
                key("Empty", json!({ "type": "null" })),
                key("Text", number),
                key("Many", nodes),
            ] },
        ] })
    );
}
