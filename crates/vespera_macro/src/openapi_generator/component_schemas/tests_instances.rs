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

/// `Event_u8` of a crate whose `Holder` names it or the `Part` that is the
/// payload of one of its variants.
fn event(holder: &str, part: &str) -> Value {
    let event = "#[serde(tag = \"kind\")] enum Event<T> { Moved(Part<T>), Gone }";
    schemas([("Holder", holder), ("Event", event), ("Part", part)])["Event_u8"].take()
}

/// The payload of an internally tagged variant stands beside the tag: an enum
/// takes one key more, a closed struct and a map list the tag, a unit is the
/// tag alone. That holds as well where the recursion was entered at the
/// payload's type, which is then still being built.
#[rstest]
#[case::an_enum("enum Part<T> { Empty, Text(T), Many(Vec<Event<T>>) }")]
#[case::a_closed_struct(
    "#[serde(deny_unknown_fields)] struct Part<T> { events: Vec<Event<T>>, tag: T }"
)]
#[case::a_newtype_of_a_map("struct Part<T>(HashMap<String, Event<T>>);")]
fn a_tagged_payload_is_opened_wherever_the_recursion_starts(#[case] part: &str) {
    let expected = event("struct Holder { it: Event<u8> }", part);
    assert!(expected.is_object());
    for holder in [
        "struct Holder { it: Part<u8> }",
        "struct Holder { it: Vec<Option<Part<u8>>>, event: Event<u8> }",
        "struct Holder { n: u8, #[serde(flatten)] it: Option<Part<u8>> }",
    ] {
        assert_eq!(event(holder, part), expected, "{holder}");
    }
}

/// A closed payload is written out with the tag among its keys: a reference to
/// it would refuse the tag.
#[test]
fn a_closed_recursive_payload_lists_the_tag() {
    let part = "#[serde(deny_unknown_fields)] struct Part<T> { tag: T, last: Option<Event<T>> }";
    let event = event("struct Holder { it: Part<u8> }", part);
    let last = json!({ "anyOf": [
        { "$ref": "#/components/schemas/Event_u8" },
        { "type": "null" },
    ] });
    assert_eq!(
        event["oneOf"][0],
        json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["Moved"] },
                "last": last,
                "tag": { "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 },
            },
            "required": ["kind", "tag", "last"],
            "additionalProperties": false,
        })
    );
}

/// A payload the tag can stand beside stays a reference, and looking at it
/// leaves nothing behind: no component nobody names.
#[test]
fn an_open_recursive_payload_stays_a_reference() {
    let built = schemas([
        ("Holder", "struct Holder { it: Part<u8> }"),
        ("Part", "struct Part<T> { tag: T, last: Option<Event<T>> }"),
        (
            "Event",
            "#[serde(tag = \"kind\")] enum Event<T> { Moved(Part<T>), Gone }",
        ),
    ]);
    let names: Vec<&String> = built.as_object().unwrap().keys().collect();
    assert_eq!(names, ["Event", "Holder", "Part", "Part_u8"]);
    let last = &built["Part_u8"]["properties"]["last"]["anyOf"][0];
    assert_eq!(
        last["oneOf"][0]["allOf"][1],
        json!({ "$ref": "#/components/schemas/Part_u8" }),
        "{last}"
    );
}

/// An event that is the payload of one of its own variants ends.
#[test]
fn a_tagged_instance_inside_itself_is_written_once() {
    let own = "#[serde(tag = \"kind\")] enum Own<T> { Again(Box<Own<T>>), Text { it: T } }";
    let built = schemas([("Holder", "struct Holder { it: Own<u8> }"), ("Own", own)]);
    assert_eq!(
        built["Own_u8"]["oneOf"][0]["allOf"][1],
        json!({ "$ref": "#/components/schemas/Own_u8" })
    );
}

/// The pages (objects with an `item`) in `schema` that lack the `related` of the
/// links every page flattens. A page is one object, or the `allOf` of its own
/// keys and what it flattens.
fn pages_without_links(schema: &Value, of_a_page: bool, found: &mut Vec<Value>) {
    let item = |object: &Value| object["properties"]["item"].is_object();
    let page = item(schema) || item(&schema["allOf"][0]);
    if page && !of_a_page && !schema.to_string().contains("\"related\"") {
        found.push(schema.clone());
    }
    match schema {
        Value::Object(keywords) => {
            for (keyword, value) in keywords {
                pages_without_links(value, page && keyword == "allOf", found);
            }
        }
        Value::Array(schemas) => {
            for schema in schemas {
                pages_without_links(schema, of_a_page, found);
            }
        }
        _ => {}
    }
}

/// What a page flattens is part of each page, also of one inside what another
/// page flattens: it was left out there, since the type was being written into
/// the outer page.
#[rstest]
#[case::an_optional_struct("Option<Links>", "struct Links { related: Vec<Page<bool>> }")]
#[case::a_closed_struct(
    "Links",
    "#[serde(deny_unknown_fields)] struct Links { related: Vec<Page<bool>> }"
)]
#[case::a_struct_with_a_key_of_the_page(
    "Links",
    "struct Links { item: u8, related: Vec<Page<bool>> }"
)]
#[case::an_enum(
    "Links",
    "#[serde(rename_all = \"lowercase\")] enum Links { Related(Vec<Page<bool>>), Next(Box<Page<bool>>) }"
)]
fn a_page_inside_the_links_of_a_page_has_links(
    #[case] member: &str,
    #[case] links: &str,
    #[values("", "#[serde(deny_unknown_fields)] ")] container: &str,
    #[values("Page<u8>", "Option<Vec<Page<u8>>>", "Page<bool>")] held: &str,
) {
    let page =
        format!("{container}struct Page<T> {{ item: T, #[serde(flatten)] links: {member} }}");
    let holder = format!("struct Holder {{ it: {held} }}");
    let built = schemas([("Holder", &*holder), ("Page", &*page), ("Links", links)]);
    assert!(built["Page_bool"].is_object(), "{built}");
    let mut found = Vec::new();
    pages_without_links(&built, false, &mut found);
    assert_eq!(found, Vec::<Value>::new());
}

/// Pages of many items in the links of each page: every one is written out, or
/// (when they would nest too deep) without its links, and no bound is met.
#[test]
fn pages_of_many_items_meet_no_bound() {
    use std::fmt::Write as _;
    let items = 40;
    let mut types = vec![
        (
            "Holder".to_string(),
            "struct Holder { it: Page<u8> }".to_string(),
        ),
        (
            "Page".to_string(),
            "struct Page<T> { item: T, #[serde(flatten)] links: Links }".to_string(),
        ),
    ];
    let mut links = "enum Links {".to_string();
    for item in 0..items {
        let _ = write!(links, " V{item}(Vec<Page<I{item}>>),");
        types.push((
            format!("I{item}"),
            format!("struct I{item} {{ v{item}: u8 }}"),
        ));
    }
    types.push(("Links".to_string(), links + " }"));
    let built = schemas(
        types
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str())),
    );
    for item in 0..items {
        let page = built[format!("Page_I{item}")].to_string();
        assert!(page.contains("\"item\""), "{item}: {page}");
    }
    let document = built.to_string();
    assert!(!document.contains("Schema generation stopped"));
    assert!(document.len() < 2_000_000, "{}", document.len());
}
