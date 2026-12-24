//! Internally tagged newtype variants over closed (`deny_unknown_fields`)
//! payloads: serde accepts the tag next to the payload's fields, so the tag
//! must be part of the closed object — `allOf` with a closed member would
//! reject the tag itself.

use std::collections::{HashMap, HashSet};

use rstest::rstest;

use crate::parser::schema::enum_schema::parse_enum_to_schema;

#[rstest]
#[case::closed_ref(
    "closed_ref",
    "#[serde(tag = \"type\")] enum Event { /// Created\n Created(Payload), Open(Other) }"
)]
#[case::closed_with_variant_rename(
    "closed_with_variant_rename",
    "#[serde(tag = \"kind\", rename_all = \"snake_case\")] enum Event { PayloadSent(Payload) }"
)]
#[case::unknown_ref("unknown_ref", "#[serde(tag = \"type\")] enum Event { Ext(External) }")]
#[case::borrowed_ref(
    "borrowed_ref",
    "#[serde(tag = \"type\")] enum Event { Borrowed(&'static Payload) }"
)]
#[case::closed_generic_inline(
    "closed_generic_inline",
    "#[serde(tag = \"type\")] enum Event { Wrapped(Closed<u8>), Map(std::collections::HashMap<String, u8>), Fieldless(Empty) }"
)]
// `value_type` documents (and classifies) the payload as the closed `Payload`.
#[case::value_type_closed(
    "value_type_closed",
    "#[serde(tag = \"type\")] enum Event { Created(#[schema(value_type = Payload)] Other) }"
)]
fn closed_newtype_payload_merges_the_tag(#[case] name: &str, #[case] src: &str) {
    let enum_item: syn::ItemEnum = syn::parse_str(src).unwrap();
    let known = HashSet::from([
        "Payload".to_string(),
        "Other".to_string(),
        "Closed".to_string(),
        "Empty".to_string(),
    ]);
    let definitions = HashMap::from([
        (
            "Payload".to_string(),
            "#[serde(deny_unknown_fields)] pub struct Payload { pub id: u32, pub note: Option<String> }"
                .to_string(),
        ),
        (
            "Other".to_string(),
            "pub struct Other { pub id: u32 }".to_string(),
        ),
        (
            "Closed".to_string(),
            "#[serde(deny_unknown_fields)] pub struct Closed<T> { pub v: T }".to_string(),
        ),
        (
            "Empty".to_string(),
            "#[serde(deny_unknown_fields)] pub struct Empty {}".to_string(),
        ),
    ]);
    let schema = parse_enum_to_schema(&enum_item, &known, &definitions);
    insta::assert_snapshot!(
        format!("internally_tagged_closed_{name}"),
        serde_json::to_string_pretty(&schema).unwrap()
    );
}

/// Enum-level `#[serde(deny_unknown_fields)]` closes every struct variant
/// (serde's struct-variant visitors read the enum's container attributes),
/// in every representation; adjacently tagged enums also reject keys other
/// than the tag and the content. Newtype payloads keep their own setting.
#[rstest]
#[case::external(
    "external",
    "#[serde(deny_unknown_fields)] enum E { S { a: u8 }, T(u8, u8), N(Open), U }"
)]
#[case::internal(
    "internal",
    "#[serde(tag = \"t\", deny_unknown_fields)] enum E { S { a: u8 }, N(Open), U }"
)]
#[case::adjacent(
    "adjacent",
    "#[serde(tag = \"t\", content = \"c\", deny_unknown_fields)] enum E { S { a: u8 }, U }"
)]
#[case::untagged(
    "untagged",
    "#[serde(untagged, deny_unknown_fields)] enum E { S { a: u8 }, N(Open) }"
)]
#[case::adjacent_open(
    "adjacent_open",
    "#[serde(tag = \"t\", content = \"c\")] enum E { S { a: u8 } }"
)]
fn enum_deny_unknown_fields_closes_struct_variants(#[case] name: &str, #[case] src: &str) {
    let enum_item: syn::ItemEnum = syn::parse_str(src).unwrap();
    let known = HashSet::from(["Open".to_string()]);
    let definitions = HashMap::from([(
        "Open".to_string(),
        "pub struct Open { pub id: u32 }".to_string(),
    )]);
    let schema = parse_enum_to_schema(&enum_item, &known, &definitions);
    insta::assert_snapshot!(
        format!("enum_deny_unknown_fields_{name}"),
        serde_json::to_string_pretty(&schema).unwrap()
    );
}

/// Two renames sharing the ident `Foo`: the bare `Foo` aliases `a::Foo`
/// (open), while `b::Foo` names the closed `B`.
fn shared_ident_lookups() -> (HashSet<String>, HashMap<String, String>) {
    let open = "#[schema(name = \"A\")] pub struct Foo { pub a_field: u8 }";
    let closed =
        "#[serde(deny_unknown_fields)] #[schema(name = \"B\")] pub struct Foo { pub b_field: u8 }";
    let definitions = HashMap::from([
        ("A".to_string(), open.to_string()),
        ("B".to_string(), closed.to_string()),
        ("a::Foo".to_string(), open.to_string()),
        ("b::Foo".to_string(), closed.to_string()),
        ("Foo".to_string(), open.to_string()),
    ]);
    (definitions.keys().cloned().collect(), definitions)
}

/// A module-qualified payload is classified by the definition its module
/// declares, not by the bare ident's alias: `b::Foo` is closed, so the tag
/// joins its object instead of an `allOf` the closed `$ref` rejects.
#[test]
fn qualified_closed_payload_uses_its_module_definition() {
    let (known, definitions) = shared_ident_lookups();
    let enum_item: syn::ItemEnum =
        syn::parse_str("#[serde(tag = \"t\")] enum E { V(b::Foo) }").unwrap();
    let schema = parse_enum_to_schema(&enum_item, &known, &definitions);
    let json = serde_json::to_string(&schema).unwrap();
    assert!(json.contains("\"b_field\""), "{json}");
    assert!(!json.contains("a_field"), "{json}");
    assert!(!json.contains("allOf"), "{json}");
}

/// A flattened module-qualified field contributes the keys of the type its
/// module declares.
#[test]
fn qualified_flatten_uses_its_module_definition() {
    let (known, definitions) = shared_ident_lookups();
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Outer { x: u8, #[serde(flatten)] inner: b::Foo }",
    )
    .unwrap();
    let schema =
        crate::parser::schema::struct_schema::parse_struct_to_schema(&item, &known, &definitions);
    let json = serde_json::to_string(&schema).unwrap();
    assert!(json.contains("\"b_field\""), "{json}");
    assert!(!json.contains("a_field"), "{json}");
}

/// A closed payload with a field called like the tag: the object the tag joins
/// requires the key once, and it is the tag that is read there.
#[test]
fn a_payload_field_called_like_the_tag_is_required_once() {
    let known = HashSet::from(["Closed".to_string()]);
    let definitions = HashMap::from([(
        "Closed".to_string(),
        "#[serde(deny_unknown_fields)] struct Closed { id: u8, kind: bool }".to_string(),
    )]);
    let item: syn::ItemEnum =
        syn::parse_str("#[serde(tag = \"kind\")] enum E { V(Closed) }").unwrap();
    let schema = serde_json::to_value(parse_enum_to_schema(&item, &known, &definitions)).unwrap();
    let variant = &schema["oneOf"][0];
    assert_eq!(
        variant["required"],
        serde_json::json!(["id", "kind"]),
        "{schema}"
    );
    assert_eq!(
        variant["properties"]["kind"],
        serde_json::json!({ "type": "string", "enum": ["V"] }),
        "{schema}"
    );
}
