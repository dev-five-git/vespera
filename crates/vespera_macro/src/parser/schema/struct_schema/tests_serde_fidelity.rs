//! The schema of a struct accepts exactly what serde writes (response view)
//! and reads (request view): `flatten` merging, `alias`, tuple codecs and
//! one-sided skips, sets, `Duration`. Each snapshot holds both views.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use rstest::rstest;

use super::*;
use crate::parser::schema::request_view::{install, with_request_view};

const DEFINITIONS: &[(&str, &str)] = &[
    (
        "Page",
        "struct Page { page: u32, #[serde(default)] size: u32 }",
    ),
    (
        "Strict",
        "#[serde(deny_unknown_fields)] struct Strict { token: String }",
    ),
    (
        "Mid",
        "struct Mid { mid: u8, #[serde(flatten)] strict: Strict }",
    ),
    ("TagPage", "struct TagPage { tag: String, page: u32 }"),
    ("TagNum", "struct TagNum { tag: u8 }"),
    (
        "Kind",
        r#"#[serde(tag = "kind")] enum Kind { A { x: u8 }, B }"#,
    ),
    ("Marker", "struct Marker;"),
    (
        "Named",
        r#"#[schema(name = "NamedDto")] struct Named { n: u8 }"#,
    ),
    (
        "Aliased",
        r#"struct Aliased { #[serde(alias = "nm")] name: String }"#,
    ),
    (
        "Node",
        "struct Node { id: i32, #[serde(flatten)] next: Option<Box<Node>> }",
    ),
    ("Audit", "struct Audit { by: String }"),
    (
        "Meta",
        "struct Meta { tag: String, #[serde(flatten)] audit: Audit }",
    ),
    (
        "Tagged",
        "struct Tagged { t: u8, #[serde(flatten)] kind: Kind }",
    ),
    ("Tree", "struct Tree<T> { v: T, kids: Vec<Tree<T>> }"),
    ("Shape", "enum Shape { Square(u8), Point }"),
    ("DataOnly", "enum DataOnly { Text(String), Bytes(String) }"),
    (
        "Adjacent",
        r#"#[serde(tag = "t", content = "c")] enum Adjacent { A(u8), B(String) }"#,
    ),
    (
        "Nested",
        "struct Nested { id2: u8, #[serde(flatten)] data: DataOnly }",
    ),
    ("WrapData", "struct WrapData(DataOnly);"),
    ("WrapNested", "struct WrapNested(Nested);"),
    ("GenKind", "enum GenKind<T> { A(T), B(String) }"),
    ("UnitKind", "enum UnitKind { A, B }"),
    ("Mode", r#"enum Mode { On, #[serde(rename = "off")] Off }"#),
    ("Wrapper", "struct Wrapper(Strict);"),
    ("Attrs", "struct Attrs(HashMap<String, u8>);"),
    ("Open", "enum Open { Square(u8), #[serde(other)] Unknown }"),
    (
        "Transparent",
        "#[serde(transparent)] struct Transparent { inner: Strict }",
    ),
    (
        "StrictKind",
        r#"#[serde(tag = "kind", deny_unknown_fields)] enum StrictKind { A { x: u8 }, B { y: u8 } }"#,
    ),
    (
        "StrictUntagged",
        "#[serde(untagged, deny_unknown_fields)] enum StrictUntagged { A { x: u8 }, B { y: String } }",
    ),
    (
        "StrictTree",
        "#[serde(deny_unknown_fields)] struct StrictTree<T> { v: T, kids: Vec<StrictTree<T>> }",
    ),
];

fn known() -> HashSet<String> {
    let mut known: HashSet<String> = DEFINITIONS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    known.insert("Ghost".to_string());
    known
}

fn definitions() -> HashMap<String, String> {
    DEFINITIONS
        .iter()
        .map(|(name, def)| ((*name).to_string(), (*def).to_string()))
        .collect()
}

/// `response:` / `request:` JSON of `src`.
fn both_views(src: &str) -> String {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let (known, definitions) = (known(), definitions());
    let response = parse_struct_to_schema(&item, &known, &definitions);
    let request = with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    super::super::generic_instances::take_materialized();
    format!(
        "{src}\nresponse: {}\nrequest: {}",
        serde_json::to_string_pretty(&response).unwrap(),
        serde_json::to_string_pretty(&request).unwrap()
    )
}

#[rstest]
// H1: a flattened map types the keys the struct does not list itself.
#[case::flatten_map(
    "flatten_map",
    "struct Req { id: i32, #[serde(flatten)] extra: HashMap<String, String> }"
)]
#[case::flatten_map_and_struct(
    "flatten_map_and_struct",
    "struct Req { id: i32, #[serde(flatten)] page: Page, #[serde(flatten)] extra: BTreeMap<String, i64> }"
)]
// A map declared BEFORE a struct also reads the struct's keys (request view).
#[case::flatten_map_before_struct(
    "flatten_map_before_struct",
    "struct Req { id: i32, #[serde(flatten)] extra: BTreeMap<String, i64>, #[serde(flatten)] page: Page }"
)]
#[case::flatten_two_maps_before_optional_struct(
    "flatten_two_maps_before_optional_struct",
    "struct Req { #[serde(flatten)] a: HashMap<String, u8>, #[serde(flatten)] b: HashMap<String, u16>, #[serde(flatten)] page: Option<Page> }"
)]
#[case::flatten_optional_map_before_struct(
    "flatten_optional_map_before_struct",
    "struct Req { #[serde(flatten)] extra: Option<HashMap<String, String>>, #[serde(flatten)] page: Page }"
)]
#[case::flatten_map_deny(
    "flatten_map_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] extra: HashMap<String, String> }"
)]
#[case::flatten_two_maps(
    "flatten_two_maps",
    "struct Req { #[serde(flatten)] a: HashMap<String, u8>, #[serde(flatten)] b: HashMap<String, u16> }"
)]
// The opaque enum keeps the object open, so the map's value type is not
// documented in either view (`additionalProperties` cannot see the enum's
// keys; see the flatten module doc). Nothing is rejected.
#[case::flatten_map_and_enum(
    "flatten_map_and_enum",
    "struct Req { id: i32, #[serde(flatten)] kind: Kind, #[serde(flatten)] extra: HashMap<String, String> }"
)]
#[case::flatten_value_type_map(
    "flatten_value_type_map",
    "struct Req { id: i32, #[serde(flatten)] #[schema(value_type = HashMap<String, u8>)] extra: Custom }"
)]
// Round 14: `value_type` wins over a custom codec on a flattened field too.
#[case::flatten_value_type_over_codec(
    "flatten_value_type_over_codec",
    "struct Req { id: i32, #[serde(flatten, with = \"m\")] #[schema(value_type = HashMap<String, u8>)] extra: Custom }"
)]
// H2: a flattened `deny_unknown_fields` struct never rejects the outer keys.
#[case::flatten_closed_struct(
    "flatten_closed_struct",
    "struct Req { id: i32, #[serde(flatten)] strict: Strict }"
)]
// Round 47: a deny-closed request view lists the keys serde takes from a
// flattened enum (one variant key, the tag and content of an adjacently tagged
// one, or the variant keys of a struct flattening an enum).
#[case::flatten_option_enum_outer_deny(
    "flatten_option_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] data: Option<DataOnly> }"
)]
#[case::flatten_adjacent_enum_outer_deny(
    "flatten_adjacent_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] adj: Adjacent }"
)]
#[case::flatten_nested_enum_outer_deny(
    "flatten_nested_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] nested: Nested }"
)]
#[case::flatten_newtype_enum_outer_deny(
    "flatten_newtype_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] w: WrapData }"
)]
#[case::flatten_newtype_nested_outer_deny(
    "flatten_newtype_nested_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] w: WrapNested }"
)]
#[case::flatten_generic_enum_outer_deny(
    "flatten_generic_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] g: GenKind<u8> }"
)]
#[case::flatten_closed_struct_outer_deny(
    "flatten_closed_struct_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] strict: Strict }"
)]
#[case::flatten_nested_closed_outer_deny(
    "flatten_nested_closed_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] mid: Mid }"
)]
#[case::flatten_plain_struct_keeps_ref(
    "flatten_plain_struct_keeps_ref",
    "struct Req { id: i32, #[serde(flatten)] page: Page }"
)]
#[case::flatten_plain_struct_outer_deny(
    "flatten_plain_struct_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] meta: Meta }"
)]
// Round 18 M-A: `Meta` (it flattens `Audit`) and the internally tagged
// `Kind` leave their keys in serde's buffer: the outer `deny_unknown_fields`
// rejects them, and a map declared after them reads them.
#[case::flatten_leaving_struct_then_map(
    "flatten_leaving_struct_then_map",
    "struct Req { #[serde(flatten)] meta: Meta, #[serde(flatten)] extra: HashMap<String, u8> }"
)]
#[case::flatten_leaving_optional_outer_deny(
    "flatten_leaving_optional_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] meta: Option<Meta> }"
)]
#[case::flatten_leaving_enum_outer_deny(
    "flatten_leaving_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] kind: Kind }"
)]
// Meta borrows `tag` and TagPage (declared after it) takes it: serde accepts
// `{"tag": "x", "page": 1}`, so `tag` is the String both read, not `{not: {}}`.
// Declared the other way round, Meta finds `tag` already taken (missing).
// Declared after TagPage (the earlier-taker case below), Meta never gets its
// required `tag`: the request view refuses it (`{not: {}}` joined, R83-P3-1).
#[case::flatten_leaving_key_taken_later_deny(
    "flatten_leaving_key_taken_later_deny",
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] meta: Meta, #[serde(flatten)] page: TagPage }"
)]
#[case::flatten_leaving_key_taken_earlier_deny(
    "flatten_leaving_key_taken_earlier_deny",
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Meta }"
)]
// Both members read `tag` (a value must satisfy both schemas): the merged
// object joins the two `tag` schemas (`allOf`) instead of keeping the first.
#[case::flatten_leaving_key_taken_later_differing(
    "flatten_leaving_key_taken_later_differing",
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] meta: Meta, #[serde(flatten)] num: TagNum }"
)]
// serde matches an own named field first: the flattened `tag` never reaches
// `TagNum`, which requires it, so every body with a `tag` is refused (R83-P3-2;
// the serde proof is `vespera`'s `flatten_request_fidelity_r83.rs`).
#[case::flatten_own_key_shadows_flattened_one(
    "flatten_own_key_shadows_flattened_one",
    "#[serde(deny_unknown_fields)] struct Req { tag: String, #[serde(flatten)] num: TagNum }"
)]
// Round 18 M-B: a flattened newtype around a map reads every buffered key.
#[case::flatten_newtype_map_outer_deny(
    "flatten_newtype_map_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: u8, #[serde(flatten)] attrs: Attrs }"
)]
// M5: a flattened unit struct contributes nothing.
#[case::flatten_unit_struct(
    "flatten_unit_struct",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] marker: Marker }"
)]
// M8: a flattened `Option` never requires a key, resolved by Rust type.
#[case::flatten_option_renamed_component(
    "flatten_option_renamed_component",
    "struct Req { id: i32, #[serde(flatten)] named: Option<Named> }"
)]
#[case::flatten_option_enum(
    "flatten_option_enum",
    "struct Req { id: i32, #[serde(flatten)] kind: Option<Kind> }"
)]
#[case::flatten_option_unresolvable(
    "flatten_option_unresolvable",
    "struct Req { id: i32, #[serde(flatten)] ghost: Option<Ghost> }"
)]
#[case::flatten_option_nested_ref(
    "flatten_option_nested_ref",
    "struct Req { #[serde(flatten)] meta: Option<Meta> }"
)]
#[case::flatten_option_with_unknown_member(
    "flatten_option_with_unknown_member",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] tagged: Option<Tagged> }"
)]
#[case::flatten_option_closed(
    "flatten_option_closed",
    "struct Req { id: i32, #[serde(flatten)] strict: Option<Strict> }"
)]
// L6: flattening itself through `Option<Box<Self>>` terminates.
#[case::flatten_self_option(
    "flatten_self_option",
    "struct Node { id: i32, #[serde(flatten)] next: Option<Box<Node>> }"
)]
#[case::flatten_recursive_generic(
    "flatten_recursive_generic",
    "struct Req { id: i32, #[serde(flatten)] tree: Tree<u8> }"
)]
// Round 15 M1: a closed member that is not a plain struct never rejects the
// outer keys either (serde never shows them to it).
#[case::flatten_newtype_closed(
    "flatten_newtype_closed",
    "struct Req { id: i32, #[serde(flatten)] w: Wrapper }"
)]
#[case::flatten_transparent_closed(
    "flatten_transparent_closed",
    "struct Req { id: i32, #[serde(flatten)] w: Transparent }"
)]
#[case::flatten_internal_enum_closed(
    "flatten_internal_enum_closed",
    "struct Req { id: i32, #[serde(flatten)] kind: StrictKind }"
)]
#[case::flatten_untagged_enum_closed(
    "flatten_untagged_enum_closed",
    "struct Req { id: i32, #[serde(flatten)] u: StrictUntagged }"
)]
#[case::flatten_recursive_generic_closed(
    "flatten_recursive_generic_closed",
    "struct Req { id: i32, #[serde(flatten)] tree: StrictTree<u8> }"
)]
// Round 15 L1: a flattened enum never reads an unknown key as its
// `#[serde(other)]` variant.
#[case::flatten_other_enum(
    "flatten_other_enum",
    "struct Req { a: Option<String>, #[serde(flatten)] o: Open }"
)]
// Round 15 L3: a boxed flattened `Option` is still optional.
#[case::flatten_boxed_option(
    "flatten_boxed_option",
    "struct Req { id: i32, #[serde(flatten)] page: Box<Option<Page>> }"
)]
#[case::flatten_custom_codec(
    "flatten_custom_codec",
    r#"struct Req { id: i32, #[serde(flatten, with = "m")] extra: Extra }"#
)]
#[case::flatten_scalar(
    "flatten_scalar",
    "struct Req { id: i32, #[serde(flatten)] #[schema(value_type = String)] raw: Custom }"
)]
// M1: aliases are accepted keys of the request view.
#[case::alias_fields(
    "alias_fields",
    r#"#[serde(deny_unknown_fields)] struct A { #[serde(alias = "nm", alias = "n")] name: String, #[serde(alias = "yrs", default)] age: u8, #[serde(alias = "ident")] id: u64, note: Option<String> }"#
)]
#[case::alias_single_group(
    "alias_single_group",
    r#"struct A { #[serde(alias = "nm")] name: String, id: u8 }"#
)]
// Round 15: an optional aliased field still accepts only one of its names.
#[case::alias_optional(
    "alias_optional",
    r#"struct A { #[serde(alias = "nm")] name: Option<String>, #[serde(alias = "a", alias = "b", default)] x: u8 }"#
)]
// Round 16 S-L1: an alias equal to the wire name, or repeated, is that one
// name (see `serde_accepts_duplicate_aliases`).
#[case::alias_duplicates(
    "alias_duplicates",
    r#"#[serde(rename_all = "camelCase")] struct A { #[serde(alias = "userId")] user_id: u64, #[serde(alias = "a", alias = "a")] b: Option<u8>, #[serde(alias = "c", alias = "c")] d: u8 }"#
)]
#[case::flatten_aliased(
    "flatten_aliased",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] a: Aliased }"
)]
#[case::flatten_option_aliased(
    "flatten_option_aliased",
    "struct Req { id: i32, #[serde(flatten)] a: Option<Aliased> }"
)]
// M9: a `skip_serializing_if` field is optional on output only.
#[case::skip_serializing_if(
    "skip_serializing_if",
    r#"struct S { #[serde(skip_serializing_if = "Vec::is_empty")] v: Vec<u8> }"#
)]
// M6 / L1: tuple positions honour codecs, `value_type` and one-sided skips.
#[case::tuple_codecs(
    "tuple_codecs",
    r#"struct P(#[serde(with = "ts")] DateTime<Utc>, #[schema(value_type = String)] Id, #[serde(serialize_with = "f")] u8);"#
)]
#[case::tuple_one_sided_skips(
    "tuple_one_sided_skips",
    "struct P(u8, #[serde(skip_serializing)] u16, #[serde(skip_deserializing)] u32);"
)]
// Round 11: serde leaves out a tuple position whose `skip_serializing_if`
// holds, shifting later elements left (`P(1, None, 2)` → `[1, 2]`).
#[case::tuple_skip_serializing_if(
    "tuple_skip_serializing_if",
    r#"struct P(u8, #[serde(skip_serializing_if = "Option::is_none")] Option<u16>, u32);"#
)]
#[case::tuple_trailing_skip_serializing_if(
    "tuple_trailing_skip_serializing_if",
    r#"struct P(u8, #[serde(skip_serializing_if = "Option::is_none")] Option<u16>);"#
)]
// L3 / L5: sets only promise unique items on output; std `Duration` is also
// read from `[secs, nanos]`.
#[case::sets("sets", "struct S { tags: HashSet<String>, ids: BTreeSet<u8> }")]
#[case::std_duration("std_duration", "struct S { ttl: std::time::Duration }")]
// Round 10: defaulted tuple positions (or a container `default`) may be
// omitted on input.
#[case::tuple_position_defaults(
    "tuple_position_defaults",
    "struct Range(u32, #[serde(default)] u32, #[serde(skip)] u8);"
)]
#[case::tuple_container_default(
    "tuple_container_default",
    "#[serde(default)] struct Range(u32, u32);"
)]
// Round 10: a flattened externally tagged enum's variant key sits among the
// struct's keys (no `maxProperties: 1`).
#[case::flatten_external_enum(
    "flatten_external_enum",
    "struct Req { id: i32, #[serde(flatten)] shape: Shape }"
)]
// R46-P3-L1: serde takes the FIRST variant key of a flattened externally
// tagged enum. Without the outer `deny_unknown_fields` the other variant keys
// stay for the outer struct (`anyOf`); with it they are rejected (`oneOf`),
// for a data-only enum and a unit-only one alike.
#[case::flatten_data_enum(
    "flatten_data_enum",
    "struct Req { id: i32, #[serde(flatten)] data: DataOnly }"
)]
#[case::flatten_data_enum_outer_deny(
    "flatten_data_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] data: DataOnly }"
)]
#[case::flatten_unit_enum(
    "flatten_unit_enum",
    "struct Req { id: i32, #[serde(flatten)] kind: UnitKind }"
)]
#[case::flatten_unit_enum_outer_deny(
    "flatten_unit_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] kind: UnitKind }"
)]
// R55-P3-L1: a flattened `Option` of an externally tagged enum without the
// outer `deny_unknown_fields` keeps the `anyOf` of the branches (the lenient
// `{}` wrap must not turn it into `anyOf [oneOf [..], {}]`); with the outer
// deny the `oneOf` stays exclusive.
#[case::flatten_option_unit_enum(
    "flatten_option_unit_enum",
    "struct Req { id: u8, #[serde(flatten)] mode: Option<Mode> }"
)]
#[case::flatten_option_data_enum(
    "flatten_option_data_enum",
    "struct Req { id: u8, #[serde(flatten)] data: Option<DataOnly> }"
)]
#[case::flatten_option_unit_enum_outer_deny(
    "flatten_option_unit_enum_outer_deny",
    "#[serde(deny_unknown_fields)] struct Req { id: u8, #[serde(flatten)] mode: Option<Mode> }"
)]
// M4: `transparent` after another key.
#[case::transparent_after_crate(
    "transparent_after_crate",
    r#"#[serde(crate = "my_serde", transparent)] struct W { v: u32 }"#
)]
fn struct_views(#[case] name: &str, #[case] src: &str) {
    insta::assert_snapshot!(format!("struct_views_{name}"), both_views(src));
}

/// A flattened `Option` of a type whose request view is an `Input`
/// component is merged from its Rust type (the `$ref` names `PageInput`),
/// and a kept `$ref` member of a flattened struct maps back from its
/// `Input` name.
#[test]
fn flattened_input_components_are_resolved() {
    install(Arc::new(
        BTreeMap::from([
            ("Page".to_string(), "PageInput".to_string()),
            ("Holder".to_string(), "HolderInput".to_string()),
        ])
        .into(),
    ));
    let mut definitions = definitions();
    definitions.insert(
        "Holder".to_string(),
        "struct Holder { h: u8, #[serde(flatten)] page: Page }".to_string(),
    );
    let mut known = known();
    known.insert("Holder".to_string());
    let render = |src: &str| {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        serde_json::to_string_pretty(&with_request_view(|| {
            parse_struct_to_schema(&item, &known, &definitions)
        }))
        .unwrap()
    };
    let optional = render("struct Req { id: i32, #[serde(flatten)] page: Option<Page> }");
    let nested = render(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] holder: Holder }",
    );
    install(Arc::default());
    insta::assert_snapshot!(
        "struct_views_flattened_input_components",
        format!("{optional}\n{nested}")
    );
}

/// serde_derive keeps a field's accepted names in a set: an alias equal to
/// the wire name, or given twice, compiles and is just that name.
#[test]
#[allow(dead_code, clippy::duplicated_attributes)]
fn serde_accepts_duplicate_aliases() {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct A {
        #[serde(alias = "userId")]
        user_id: u64,
        #[serde(alias = "a", alias = "a")]
        b: Option<u8>,
    }
    assert!(serde_json::from_str::<A>(r#"{"userId":1}"#).is_ok());
    assert!(serde_json::from_str::<A>(r#"{"userId":1,"a":2}"#).is_ok());
    assert!(serde_json::from_str::<A>(r#"{"userId":1,"a":2,"b":3}"#).is_err());
}

/// Whether `value` is one of the JSON types `kind` names. An unknown kind
/// panics: a silent `false` would make a `!accepts(..)` assertion pass
/// vacuously against a schema whose type this helper does not know.
fn is_kind(kind: &str, value: &serde_json::Value) -> bool {
    match kind {
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        "number" => value.is_number(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        "object" => value.is_object(),
        other => panic!("is_kind: unknown JSON Schema type `{other}`"),
    }
}

/// R92-PS3B-L1: every kind `is_kind` knows accepts a matching value and
/// refuses a mismatched one; `integer` refuses a fractional number.
#[test]
fn is_kind_pins_each_json_type() {
    use serde_json::json;
    let cases = [
        ("integer", json!(3), json!(3.5)),
        ("number", json!(3.5), json!("3.5")),
        ("string", json!("s"), json!(1)),
        ("boolean", json!(true), json!(0)),
        ("array", json!([1]), json!({})),
        ("null", json!(null), json!("")),
        ("object", json!({}), json!([])),
    ];
    for (kind, matching, mismatched) in cases {
        assert!(is_kind(kind, &matching), "{kind} must accept {matching}");
        assert!(
            !is_kind(kind, &mismatched),
            "{kind} must refuse {mismatched}"
        );
    }
    assert!(is_kind("integer", &json!(-7)));
    assert!(is_kind("integer", &json!(3.0)));
    assert!(!is_kind("integer", &json!(1.5)));
}

#[test]
#[should_panic(expected = "unknown JSON Schema type `bogus`")]
fn is_kind_panics_on_an_unknown_kind() {
    is_kind("bogus", &serde_json::json!(1));
}

/// Whether `value` is valid under `schema`, for the JSON Schema keywords the
/// request view emits (`$ref` into `components`, `type`, `properties`,
/// `required`, `additionalProperties`, `allOf`, `anyOf`, `oneOf`, `not`).
pub(super) fn accepts(
    schema: &serde_json::Value,
    value: &serde_json::Value,
    components: &HashMap<String, serde_json::Value>,
) -> bool {
    use serde_json::Value;
    // Every schema the request view emits is an object (`{}` for "any").
    let schema = schema.as_object().expect("schemas are objects");
    // A `$ref` node is not a shortcut: its target AND the keywords beside it
    // must all accept the value, so a constraint placed next to a `$ref` counts.
    let target_accepts = schema
        .get("$ref")
        .and_then(Value::as_str)
        .is_none_or(|reference| {
            let name = reference.trim_start_matches("#/components/schemas/");
            components
                .get(name)
                .is_some_and(|target| accepts(target, value, components))
        });
    let list = |key: &str| {
        schema
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let holds = |member: &Value| accepts(member, value, components);
    let kinds: Vec<String> = match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.clone()],
        _ => list("type")
            .iter()
            .filter_map(|kind| kind.as_str().map(str::to_string))
            .collect(),
    };
    let object = value.as_object();
    let required = list("required");
    let properties = schema.get("properties").and_then(Value::as_object);
    target_accepts
        && list("allOf").iter().all(holds)
        && (list("anyOf").is_empty() || list("anyOf").iter().any(holds))
        && (list("oneOf").is_empty() || list("oneOf").iter().filter(|m| holds(m)).count() == 1)
        && !schema.get("not").is_some_and(holds)
        && (kinds.is_empty() || kinds.iter().any(|kind| is_kind(kind, value)))
        && object.is_none_or(|object| {
            required
                .iter()
                .filter_map(Value::as_str)
                .all(|key| object.contains_key(key))
                && object.iter().all(|(key, child)| {
                    properties.and_then(|p| p.get(key)).map_or_else(
                        // A key no property names: `false` refuses it, an object
                        // schema (a flattened map's value type) must accept it.
                        || match schema.get("additionalProperties") {
                            Some(Value::Bool(false)) => false,
                            Some(extra @ Value::Object(_)) => accepts(extra, child, components),
                            _ => true,
                        },
                        |child_schema| accepts(child_schema, child, components),
                    )
                })
        })
}

/// R90-3B-L2: a keyword beside a `$ref` constrains the value too. The target
/// (`{}`) accepts everything, so only the sibling `not` / `required` refuses.
#[test]
fn accepts_checks_the_keywords_beside_a_ref() {
    use serde_json::json;
    let components: HashMap<String, serde_json::Value> =
        HashMap::from([("Any".to_string(), json!({}))]);
    let value = json!({"a": 1});
    let by_ref = |sibling: serde_json::Value| {
        let mut schema = json!({"$ref": "#/components/schemas/Any"});
        schema
            .as_object_mut()
            .unwrap()
            .extend(sibling.as_object().unwrap().clone());
        schema
    };
    assert!(accepts(&by_ref(json!({})), &value, &components));
    assert!(!accepts(&by_ref(json!({"not": {}})), &value, &components));
    assert!(!accepts(
        &by_ref(json!({"required": ["b"]})),
        &value,
        &components
    ));
    assert!(!accepts(
        &json!({"$ref": "#/components/schemas/Missing"}),
        &value,
        &components
    ));
}

/// serde reads `{"limit": 5}` into a struct whose earlier flattened member takes
/// `limit` (`u32`) while a later one declares `limit: Option<String>` (it never
/// sees the key). The request schema must accept that body too, closed or not
/// (R82-P3-M1).
#[test]
#[allow(dead_code)]
fn request_schema_accepts_a_key_an_earlier_member_took() {
    #[derive(serde::Deserialize)]
    struct Limit {
        limit: u32,
    }
    #[derive(serde::Deserialize)]
    struct OptLimit {
        limit: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Open {
        #[serde(flatten)]
        a: Limit,
        #[serde(flatten)]
        b: OptLimit,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Closed {
        #[serde(flatten)]
        a: Limit,
        #[serde(flatten)]
        b: OptLimit,
    }
    let body = serde_json::json!({"limit": 5});
    assert!(serde_json::from_value::<Open>(body.clone()).is_ok());
    assert!(serde_json::from_value::<Closed>(body.clone()).is_ok());

    let mut definitions = definitions();
    definitions.insert(
        "Limit".to_string(),
        "struct Limit { limit: u32 }".to_string(),
    );
    definitions.insert(
        "OptLimit".to_string(),
        "struct OptLimit { limit: Option<String> }".to_string(),
    );
    let mut known = known();
    known.extend(["Limit", "OptLimit"].map(str::to_string));
    let render = |src: &str| {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        serde_json::to_value(with_request_view(|| {
            parse_struct_to_schema(&item, &known, &definitions)
        }))
        .unwrap()
    };
    let components: HashMap<String, serde_json::Value> = [
        ("Limit", "struct Limit { limit: u32 }"),
        ("OptLimit", "struct OptLimit { limit: Option<String> }"),
    ]
    .into_iter()
    .map(|(name, def)| (name.to_string(), render(def)))
    .collect();
    // An unlisted key: the open object takes it (serde ignores it), the closed
    // one rejects it (serde refuses it too).
    let extra = serde_json::json!({"limit": 5, "extra": 1});
    assert!(serde_json::from_value::<Open>(extra.clone()).is_ok());
    assert!(serde_json::from_value::<Closed>(extra.clone()).is_err());
    for (src, closed) in [
        (
            "struct Req { #[serde(flatten)] a: Limit, #[serde(flatten)] b: OptLimit }",
            false,
        ),
        (
            "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] a: Limit, #[serde(flatten)] b: OptLimit }",
            true,
        ),
    ] {
        let schema = render(src);
        assert!(accepts(&schema, &body, &components), "{src}: {schema}");
        assert_eq!(
            accepts(&schema, &extra, &components),
            !closed,
            "{src}: {schema}"
        );
    }
}

/// R83-P3-1 and R83-P3-2 as bodies: the request schema refuses every body serde
/// refuses for a required key no member can be given (an earlier taker took it,
/// or an own field consumed it first), with and without the outer deny, and
/// still accepts the body an optional member makes valid (R83-P3-2).
#[test]
fn request_schema_refuses_a_required_key_serde_never_gives() {
    let mut definitions = definitions();
    definitions.insert(
        "OptBy".to_string(),
        "struct OptBy { by: Option<String> }".to_string(),
    );
    definitions.insert(
        "Meta2".to_string(),
        "struct Meta2 { tag: String, #[serde(flatten)] opt: OptBy }".to_string(),
    );
    let mut known = known();
    known.extend(["OptBy", "Meta2"].map(str::to_string));
    let render = |src: &str| {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        serde_json::to_value(with_request_view(|| {
            parse_struct_to_schema(&item, &known, &definitions)
        }))
        .unwrap()
    };
    let components: HashMap<String, serde_json::Value> = ["TagPage", "TagNum", "OptBy", "Meta2"]
        .into_iter()
        .map(|name| (name.to_string(), render(&definitions[name])))
        .collect();
    let leaver_body = serde_json::json!({"tag": "x", "page": 1});
    for src in [
        "struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Meta2 }",
        "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Meta2 }",
    ] {
        let schema = render(src);
        assert!(
            !accepts(&schema, &leaver_body, &components),
            "{src}: {schema}"
        );
    }
    let shadow_body = serde_json::json!({"tag": "x"});
    let shadow = render(
        "#[serde(deny_unknown_fields)] struct Shadow { tag: String, #[serde(flatten)] num: TagNum }",
    );
    assert!(!accepts(&shadow, &shadow_body, &components), "{shadow}");
    let optional = render(
        "#[serde(deny_unknown_fields)] struct Shadow { tag: String, #[serde(flatten)] num: Option<TagNum> }",
    );
    assert!(accepts(&optional, &shadow_body, &components), "{optional}");
}

/// The request-view schema of one struct or enum declaration `src`.
fn render_struct_or_enum(
    src: &str,
    known: &HashSet<String>,
    definitions: &HashMap<String, String>,
) -> serde_json::Value {
    let item: syn::Item = syn::parse_str(src).unwrap();
    let schema = with_request_view(|| match &item {
        syn::Item::Struct(item) => parse_struct_to_schema(item, known, definitions),
        syn::Item::Enum(item) => {
            crate::parser::schema::enum_schema::parse_enum_to_schema(item, known, definitions)
        }
        _ => unreachable!("only structs and enums are defined here"),
    });
    serde_json::to_value(schema).unwrap()
}

/// R87-P3-M1 and R87-P3-L1 as bodies. A key an own field pins, or an earlier
/// externally tagged enum lists, is merged into the object instead of referenced,
/// so the request schema accepts exactly the bodies serde accepts (serde's side is
/// pinned by `crates/vespera/tests/flatten_request_fidelity_r87.rs`). The `MetaTag`
/// member is a LEAVING one (its own flattened `Audit`) that requires the enum's
/// `tag`: the enum takes it first, so the body is refused.
#[test]
fn request_schema_matches_serde_for_a_key_an_own_field_or_enum_takes() {
    let mut definitions = definitions();
    for (name, def) in [
        ("KindNum", "struct KindNum { kind: u8 }"),
        ("KindOpt", "struct KindOpt { kind: Option<u8> }"),
        (
            "TagExt",
            r#"enum TagExt { #[serde(rename = "tag")] Tag(u8), Other(String) }"#,
        ),
        ("MetaOpt", "struct MetaOpt { tag: Option<String> }"),
        ("MetaU8", "struct MetaU8 { tag: u8 }"),
        (
            "MetaTag",
            "struct MetaTag { tag: u8, #[serde(flatten)] audit: Audit }",
        ),
    ] {
        definitions.insert(name.to_string(), def.to_string());
    }
    // `Audit` is the flattened target of `MetaTag`: its component must exist,
    // or `accepts` refuses every `MetaTag` body for a missing `$ref`.
    let names = [
        "Audit", "KindNum", "KindOpt", "TagExt", "MetaOpt", "MetaU8", "MetaTag",
    ];
    let mut known = known();
    known.extend(names.map(str::to_string));
    let render = |src: &str| render_struct_or_enum(src, &known, &definitions);
    let components: HashMap<String, serde_json::Value> = names
        .into_iter()
        .map(|name| (name.to_string(), render(&definitions[name])))
        .collect();
    // (request struct, body, whether serde accepts the body)
    let cases = [
        (
            "struct Own { kind: String, #[serde(flatten)] num: KindNum }",
            serde_json::json!({"kind": "x"}),
            false,
        ),
        (
            "#[serde(deny_unknown_fields)] struct Own { kind: String, #[serde(flatten)] num: KindNum }",
            serde_json::json!({"kind": "x"}),
            false,
        ),
        (
            "struct Own { kind: String, #[serde(flatten)] opt: KindOpt }",
            serde_json::json!({"kind": "x"}),
            true,
        ),
        (
            "struct Own { kind: String, #[serde(flatten)] opt: KindOpt }",
            serde_json::json!({"kind": 5}),
            false,
        ),
        (
            "struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaOpt }",
            serde_json::json!({"tag": 5}),
            true,
        ),
        (
            "struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaOpt }",
            serde_json::json!({"tag": "x"}),
            false,
        ),
        (
            "struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaU8 }",
            serde_json::json!({"tag": 5}),
            false,
        ),
        (
            "struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }",
            serde_json::json!({"tag": 5}),
            false,
        ),
        (
            "#[serde(deny_unknown_fields)] struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }",
            serde_json::json!({"tag": 5}),
            false,
        ),
        // Controls: `by` satisfies `Audit`, so only the enum's `tag` rule can
        // refuse these bodies (serde: the enum takes `tag`, `MetaTag` then misses it).
        (
            "struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }",
            serde_json::json!({"tag": 5, "by": "x"}),
            false,
        ),
        (
            "#[serde(deny_unknown_fields)] struct Own { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }",
            serde_json::json!({"tag": 5, "by": "x"}),
            false,
        ),
    ];
    for (src, body, serde_accepts) in cases {
        let schema = render(src);
        assert_eq!(
            accepts(&schema, &body, &components),
            serde_accepts,
            "{src} {body}: {schema}"
        );
    }
}

/// R91-3B-L2: a flattened map gives the request schema a schema-valued
/// `additionalProperties` (its value type). A key no property names must satisfy
/// it, as serde's `u8` value does: `{"x": "s"}` is refused, `{"x": 1}` accepted.
#[test]
#[allow(dead_code)]
fn request_schema_checks_a_flattened_map_value_type() {
    #[derive(serde::Deserialize)]
    struct Req {
        #[serde(flatten)]
        extra: HashMap<String, u8>,
    }
    assert!(serde_json::from_value::<Req>(serde_json::json!({"x": 1})).is_ok());
    assert!(serde_json::from_value::<Req>(serde_json::json!({"x": "s"})).is_err());

    let item: syn::ItemStruct =
        syn::parse_str("struct Req { #[serde(flatten)] extra: HashMap<String, u8> }").unwrap();
    let known = known();
    let definitions = definitions();
    let schema = serde_json::to_value(with_request_view(|| {
        parse_struct_to_schema(&item, &known, &definitions)
    }))
    .unwrap();
    assert!(schema["additionalProperties"].is_object(), "{schema}");
    let components = HashMap::new();
    assert!(
        accepts(&schema, &serde_json::json!({"x": 1}), &components),
        "{schema}"
    );
    assert!(
        !accepts(&schema, &serde_json::json!({"x": "s"}), &components),
        "{schema}"
    );
}
