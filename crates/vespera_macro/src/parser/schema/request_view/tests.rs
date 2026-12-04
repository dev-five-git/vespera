//! Unit tests for `request_view` (sidecar module; `use super::*` semantics
//! preserved).

use rstest::rstest;

use super::*;

fn names(sources: &[(&str, Option<&str>, &str)], taken: &[&str]) -> Vec<(String, String)> {
    let sources: Vec<_> = sources
        .iter()
        .map(|&(name, ident, src)| (name, ident, None, src))
        .collect();
    scoped_names(&sources, taken)
}

/// `ViewSource`s over `items`, without component names or scoped keys.
pub(super) fn sources_of(items: &[syn::Item]) -> Vec<ViewSource<'_>> {
    items
        .iter()
        .map(|item| ViewSource {
            name: "",
            rust_ident: None,
            scoped_keys: Vec::new(),
            item,
        })
        .collect()
}

/// The [`FlatKind`] of each of `items` that has one, by Rust ident (the test
/// items declare distinct idents).
pub(super) fn kinds_by_ident(items: &[syn::Item]) -> BTreeMap<String, FlatKind> {
    let flat = FlatKinds::of(&sources_of(items));
    items
        .iter()
        .zip(&flat.kinds)
        .filter_map(|(item, kind)| Some((item_ident(item)?, (*kind)?)))
        .collect()
}

/// `names` with a `module::Ident` key per source.
pub(super) fn scoped_names(
    sources: &[(&str, Option<&str>, Option<&str>, &str)],
    taken: &[&str],
) -> Vec<(String, String)> {
    let items: Vec<syn::Item> = sources
        .iter()
        .map(|(_, _, _, src)| syn::parse_str(src).unwrap())
        .collect();
    let views: Vec<ViewSource<'_>> = sources
        .iter()
        .zip(&items)
        .map(|((name, ident, scoped_key, _), item)| ViewSource {
            name,
            rust_ident: *ident,
            scoped_keys: scoped_key.iter().copied().collect(),
            item,
        })
        .collect();
    let mut taken: BTreeSet<String> = taken.iter().map(ToString::to_string).collect();
    taken.extend(sources.iter().map(|(name, _, _, _)| name.to_string()));
    compute_input_names(&views, &taken)
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[rstest]
#[case::plain("struct A { x: i32, y: u8 }", false)]
// An `Option` is written as `null` (required on output) but may be omitted
// on input, unless a `skip_serializing_if` omits it on output too.
#[case::option("struct A { x: i32, y: Option<u8> }", true)]
#[case::option_skip_if(
    r#"struct A { #[serde(skip_serializing_if = "is_zero")] y: Option<u8> }"#,
    false
)]
#[case::flatten_option("struct A { #[serde(flatten)] p: Option<Page> }", true)]
#[case::flatten_map_then_struct(
    "struct A { #[serde(flatten)] m: HashMap<String, u8>, #[serde(flatten)] p: Page }",
    true
)]
#[case::flatten_struct_then_map(
    "struct A { #[serde(flatten)] p: Page, #[serde(flatten)] m: BTreeMap<String, u8> }",
    false
)]
#[case::flatten_non_path("struct A { #[serde(flatten)] p: (Page), q: u8 }", false)]
// Written (the response lists the map) but never read (closed request).
#[case::deny_flatten_map(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] m: HashMap<String, u8> }",
    true
)]
#[case::deny_flatten_map_bearing(
    "#[serde(deny_unknown_fields)] struct A { #[serde(flatten)] h: HasMap }",
    true
)]
#[case::deny_flatten_struct(
    "#[serde(deny_unknown_fields)] struct A { #[serde(flatten)] p: Page }",
    false
)]
// `HasMap` flattens a map, which also reads `Page`'s keys.
#[case::flatten_map_bearing_then_struct(
    "struct A { #[serde(flatten)] h: HasMap, #[serde(flatten)] p: Page }",
    true
)]
#[case::enum_variant_flatten_map_then_struct(
    "enum E { V { #[serde(flatten)] m: HashMap<String, u8>, #[serde(flatten)] p: Page } }",
    true
)]
#[case::enum_deny_variant_flatten_map(
    "#[serde(deny_unknown_fields)] enum E { V { #[serde(flatten)] m: HashMap<String, u8> } }",
    true
)]
#[case::enum_variant_flatten_struct("enum E { V { #[serde(flatten)] p: Page } }", false)]
// Round 18 M-A: a member that leaves its keys in serde's buffer (`Leaving`:
// a struct with a flatten field of its own; `LeavingEnum`: an internally
// tagged enum) has them rejected by the outer `deny_unknown_fields`, and
// read by a map declared after it.
#[case::deny_flatten_leaving_struct(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] l: Leaving }",
    true
)]
#[case::deny_flatten_leaving_enum(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] l: LeavingEnum }",
    true
)]
#[case::flatten_leaving_struct("struct A { id: u8, #[serde(flatten)] l: Leaving }", false)]
#[case::flatten_leaving_struct_then_map(
    "struct A { #[serde(flatten)] l: Leaving, #[serde(flatten)] m: HashMap<String, u8> }",
    true
)]
// The map also reads the enum's keys (its tag included), which stay in the
// buffer: `{"t": "A", ..}` fails the `u8` map, so the views differ.
#[case::flatten_leaving_enum_then_map(
    "struct A { #[serde(flatten)] l: LeavingEnum, #[serde(flatten)] m: HashMap<String, u8> }",
    true
)]
#[case::deny_flatten_tuple(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] t: (Page, u8) }",
    false
)]
// Round 18 M-B: a newtype around a map reads every buffered key.
#[case::deny_flatten_newtype_map(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] attrs: Attrs }",
    true
)]
// M2: members are seen through `Box` / `Arc` / `&` / `value_type`, like the
// schema builder (`struct_schema::flatten::flattened_member`) sees them.
#[case::flatten_boxed_option("struct A { id: i32, #[serde(flatten)] p: Box<Option<Page>> }", true)]
#[case::flatten_arc_option("struct A { #[serde(flatten)] p: Arc<Option<Page>> }", true)]
#[case::flatten_value_type_option(
    "struct A { #[serde(flatten)] #[schema(value_type = Option<Page>)] p: Custom }",
    true
)]
#[case::flatten_value_type_plain(
    "struct A { #[serde(flatten)] #[schema(value_type = Page)] p: Option<Custom> }",
    false
)]
#[case::flatten_boxed_map_then_struct(
    "struct A { #[serde(flatten)] m: Box<HashMap<String, u8>>, #[serde(flatten)] p: Page }",
    true
)]
#[case::deny_flatten_value_type_map(
    "#[serde(deny_unknown_fields)] struct A { #[serde(flatten)] #[schema(value_type = HashMap<String, u8>)] m: Custom }",
    true
)]
// A flattened type parameter may be instantiated with an `Option` / a map.
#[case::flatten_type_param("struct W<T> { id: i32, #[serde(flatten)] x: T }", true)]
#[case::flatten_boxed_type_param("struct W<T> { #[serde(flatten)] x: Box<T> }", true)]
#[case::enum_flatten_type_param("enum E<T> { V { #[serde(flatten)] x: T } }", true)]
#[case::flatten_non_param_generic("struct W<T> { #[serde(flatten)] x: Page, t: T }", false)]
#[case::field_default("struct A { #[serde(default)] x: i32 }", true)]
#[case::container_default("#[serde(default)] struct A { x: i32 }", true)]
#[case::skip_deserializing("struct A { #[serde(skip_deserializing)] id: i32 }", true)]
#[case::skip_serializing("struct A { #[serde(skip_serializing)] pw: String }", true)]
#[case::fully_skipped("struct A { #[serde(skip)] cache: u8, x: i32 }", false)]
#[case::sided_rename(r#"struct A { #[serde(rename(deserialize = "in"))] x: i32 }"#, true)]
#[case::same_rename(r#"struct A { #[serde(rename = "X")] x: i32 }"#, false)]
#[case::sided_rename_all(
    r#"#[serde(rename_all(deserialize = "camelCase"))] struct A { a_b: i32 }"#,
    true
)]
// Optional on output, but serde reads it as a required key.
#[case::skip_serializing_if(
    r#"struct A { #[serde(skip_serializing_if = "Vec::is_empty")] v: Vec<u8> }"#,
    true
)]
// `Option::is_none` never writes `null`; the request view accepts it.
#[case::skip_serializing_if_option(
    r#"struct A { #[serde(skip_serializing_if = "Option::is_none")] v: Option<u8> }"#,
    true
)]
#[case::alias(r#"struct A { #[serde(alias = "b")] a: u8 }"#, true)]
// Round 24: `#[schema(any)]` documents `{}` on both sides, so a one-sided
// codec does not split the view.
#[case::any_one_sided_codec(
    r#"struct A { #[schema(any)] #[serde(serialize_with = "f")] x: u8 }"#,
    false
)]
#[case::hash_set("struct A { tags: std::collections::HashSet<String> }", true)]
#[case::btree_set_value_type("struct A { #[schema(value_type = BTreeSet<u8>)] tags: Bits }", true)]
#[case::std_duration("struct A { ttl: std::time::Duration }", true)]
#[case::bare_duration("struct A { ttl: Duration }", false)]
#[case::empty_container_default("#[serde(default)] struct A {}", false)]
#[case::tuple("struct A(#[serde(default)] u8);", false)]
#[case::tuple_one_sided_skip("struct A(u8, #[serde(skip_serializing)] u8);", true)]
#[case::tuple_both_skips("struct A(u8, #[serde(skip)] u8);", false)]
#[case::tuple_one_sided_codec(r#"struct A(#[serde(serialize_with = "f")] u8);"#, true)]
#[case::tuple_set("struct A(HashSet<u8>);", true)]
#[case::tuple_position_default("struct A(u32, #[serde(default)] u32);", true)]
#[case::tuple_container_default("#[serde(default)] struct A(u32, u32);", true)]
#[case::newtype_container_default("#[serde(default)] struct A(u32);", false)]
#[case::tuple_skipped_default("struct A(u8, #[serde(skip, default)] u8);", false)]
#[case::enum_tuple_default("enum E { P(u8, #[serde(default)] u8) }", true)]
#[case::enum_adjacent_option(
    r#"#[serde(tag = "k", content = "d")] enum E { A(Option<String>), B(String) }"#,
    true
)]
#[case::enum_adjacent_option_deserialize_with(
    r#"#[serde(tag = "k", content = "d")] enum E { #[serde(with = "m")] A(Option<u8>) }"#,
    false
)]
#[case::enum_adjacent_plain(r#"#[serde(tag = "k", content = "d")] enum E { A(u8) }"#, false)]
#[case::enum_external_option("enum E { A(Option<String>) }", false)]
#[case::unit_struct("struct A;", false)]
#[case::enum_variant_alias(r#"enum E { #[serde(alias = "a")] A, B }"#, true)]
#[case::enum_other(r"enum E { A, #[serde(other)] Unknown }", true)]
#[case::enum_variant_one_sided_codec(r#"enum E { #[serde(deserialize_with = "f")] A(u8) }"#, true)]
#[case::enum_variant_with_both(r#"enum E { #[serde(with = "m")] A(u8) }"#, false)]
#[case::enum_tuple_one_sided_skip("enum E { A(u8, #[serde(skip_deserializing)] u8) }", true)]
#[case::enum_variant_field_default("enum E { A { #[serde(default)] x: u8 } }", true)]
#[case::enum_plain("enum E { B(u8), C { x: u8 } }", false)]
#[case::enum_sided_rename_all(
    r#"#[serde(rename_all(deserialize = "lowercase"))] enum E { A }"#,
    true
)]
#[case::enum_same_rename_all(r#"#[serde(rename_all = "lowercase")] enum E { A }"#, false)]
#[case::enum_sided_rename_all_fields(
    r#"#[serde(rename_all_fields(serialize = "camelCase"))] enum E { A { x_y: u8 } }"#,
    true
)]
#[case::enum_variant_sided_rename(r#"enum E { #[serde(rename(deserialize = "a"))] A }"#, true)]
#[case::enum_variant_skip_serializing("enum E { A, #[serde(skip_serializing)] B }", true)]
#[case::enum_variant_skip_deserializing("enum E { A, #[serde(skip_deserializing)] B }", true)]
#[case::enum_variant_skipped("enum E { A, #[serde(skip)] B }", false)]
#[case::enum_serialize_repr_only("#[derive(Serialize_repr)] #[repr(u8)] enum E { A }", true)]
#[case::enum_serde_repr_both(
    "#[derive(Serialize_repr, Deserialize_repr)] #[repr(u8)] enum E { A }",
    false
)]
#[case::into_only(r#"#[serde(into = "W")] struct A { x: u8 }"#, true)]
#[case::from_only(r#"#[serde(from = "W")] struct A(u8);"#, true)]
#[case::into_and_from_same(r#"#[serde(into = "W", from = "W")] struct A { x: u8 }"#, false)]
#[case::container_value_type(
    r#"#[schema(value_type = W)] #[serde(into = "X")] struct A { x: u8 }"#,
    false
)]
#[case::enum_into(r#"#[serde(into = "String")] enum E { A }"#, true)]
// A codec documents the same shape on both sides when it is a well-known
// module (`with` writes and reads it); a codec on one side only documents
// that side's shape, which differs from the Rust type the other side shows.
#[case::with_table_both_sides(
    r#"struct A { #[serde(with = "chrono::serde::ts_seconds")] x: DateTime<Utc> }"#,
    false
)]
#[case::with_string_both_sides(r#"struct A { #[serde(with = "m")] x: String }"#, false)]
#[case::deserialize_with(r#"struct A { #[serde(deserialize_with = "f")] x: u8 }"#, true)]
#[case::tuple_deserialize_with(r#"struct A(#[serde(deserialize_with = "f")] u8);"#, true)]
#[case::serialize_with(r#"struct A { #[serde(serialize_with = "f")] x: u8 }"#, true)]
#[case::deserialize_with_value_type(
    r#"struct A { #[serde(deserialize_with = "f")] #[schema(value_type = u8)] x: u8 }"#,
    false
)]
#[case::option_with(r#"struct A { #[serde(with = "m")] x: Option<u8> }"#, false)]
#[case::option_with_skip_serializing_if(
    r#"struct A { #[serde(with = "m", skip_serializing_if = "f")] x: Option<u8> }"#,
    true
)]
#[case::struct_tag(r#"#[serde(tag = "type")] struct A { x: u8 }"#, true)]
#[case::struct_tag_no_fields(r#"#[serde(tag = "type")] struct A {}"#, true)]
#[case::struct_tag_value_type(
    r#"#[schema(value_type = W)] #[serde(tag = "type")] struct A { x: u8 }"#,
    false
)]
#[case::struct_tag_into(r#"#[serde(tag = "type", into = "W")] struct A { x: u8 }"#, true)]
#[case::form_data_over_serde_rename(
    r#"struct A { #[serde(rename = "a")] #[form_data(field_name = "b")] x: u8 }"#,
    true
)]
#[case::form_data_only(r#"struct A { #[form_data(field_name = "b")] x: u8 }"#, false)]
#[case::mixed_external_enum("enum Shape { Point, Square(u8) }", true)]
#[case::mixed_struct_variant_enum("enum Shape { Point, Rect { w: u8 } }", true)]
#[case::all_unit_enum("enum Color { Red, Green }", false)]
#[case::all_data_enum("enum E { A(u8), B { x: u8 } }", false)]
#[case::mixed_unit_skipped_on_input(
    "enum Shape { #[serde(skip_deserializing)] Point, Square(u8) }",
    true
)]
// Round 15: a unit variant with a variant codec is a newtype on the wire.
#[case::unit_codec_makes_mixed(r#"enum E { #[serde(with = "m")] Now, Later }"#, true)]
#[case::unit_codec_only(r#"enum E { #[serde(with = "m")] Now }"#, false)]
#[case::adjacent_unit_codec(
    r#"#[serde(tag = "t", content = "c")] enum E { #[serde(with = "m")] Now, Later }"#,
    true
)]
#[case::adjacent_unit_plain(r#"#[serde(tag = "t", content = "c")] enum E { Now }"#, false)]
#[case::mixed_unit_fully_skipped("enum Shape { #[serde(skip)] Point, Square(u8) }", false)]
#[case::mixed_untagged_unit("enum Shape { #[serde(untagged)] Point, Square(u8) }", false)]
#[case::mixed_internally_tagged(
    r#"#[serde(tag = "t")] enum Shape { Point, Rect { w: u8 } }"#,
    false
)]
#[case::tuple_skip_serializing_if(
    r#"struct P(u8, #[serde(skip_serializing_if = "Option::is_none")] Option<u8>);"#,
    true
)]
#[case::tuple_variant_skip_serializing_if(
    r#"enum E { V(u8, #[serde(skip_serializing_if = "Option::is_none")] Option<u8>) }"#,
    true
)]
#[case::newtype_skip_serializing_if(
    r#"struct P(#[serde(skip_serializing_if = "Option::is_none")] Option<u8>);"#,
    false
)]
#[case::decimal_field("struct A { price: Decimal }", true)]
#[case::decimal_tuple("struct A(rust_decimal::Decimal);", true)]
// A flattened member skipped on both sides is in neither view: an optional
// one does not make the request view differ.
#[case::fully_skipped_flatten_option(
    "struct A { id: u8, #[serde(flatten, skip)] p: Option<Page> }",
    false
)]
#[case::fully_skipped_flatten_then_map(
    "struct A { #[serde(flatten, skip)] p: Option<Page>, #[serde(flatten)] m: HashMap<String, u8> }",
    false
)]
#[case::side_skipped_flatten_option(
    "struct A { id: u8, #[serde(flatten, skip_deserializing)] p: Option<Page> }",
    true
)]
// R32-P2-1: a newtype whose only field is skipped is a unit variant (serde's
// `effective_style`), so it is not a data variant that mixes with the units.
#[case::skipped_field_newtype_is_unit("enum E { W, V(#[serde(skip)] u8) }", false)]
#[case::skip_serializing_newtype_differs("enum E { W, V(#[serde(skip_serializing)] u8) }", true)]
#[case::adjacent_skipped_option_newtype_is_unit(
    r#"#[serde(tag = "t", content = "c")] enum E { V(#[serde(skip)] Option<u8>), W }"#,
    false
)]
// R32-P2-2: serde reads an `Option` through the flat buffer, so an `Option`
// inside a flattened newtype around a map reads every key too.
#[case::deny_flatten_option_newtype_map(
    "#[serde(deny_unknown_fields)] struct A { id: u8, #[serde(flatten)] o: OptMap }",
    true
)]
// A variant skipped in both directions is in neither view, so its one-sided
// rename or alias does not make the enum differ (a variant skipped on one side
// still does, see `skip_serializing_newtype_differs`).
#[case::both_skipped_variant_rename(
    r#"enum E { W, #[serde(skip_serializing, skip_deserializing, rename(serialize = "x"))] V { a: u8 } }"#,
    false
)]
#[case::both_skipped_variant_alias(
    r#"enum E { #[serde(skip_serializing, skip_deserializing, alias = "x")] V { a: u8 } }"#,
    false
)]
fn direct_differences(#[case] src: &str, #[case] expected: bool) {
    let items: Vec<syn::Item> = [
        "struct HasMap { #[serde(flatten)] m: HashMap<String, u8> }",
        "struct Attrs { #[serde(flatten)] m: BTreeMap<String, String> }",
        "struct OptMap(Option<HashMap<String, u8>>);",
        "struct Leaving { #[serde(flatten)] p: Page }",
        r#"#[serde(tag = "t")] enum LeavingEnum { A }"#,
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let flat = FlatKinds::of(&sources_of(&items));
    assert_eq!(
        directly_differs(&syn::parse_str(src).unwrap(), &flat),
        expected
    );
}

/// Structs flattening a map — directly, through an `Option`, or through
/// another such struct — and newtype / transparent wrappers around a map
/// read every buffered key; a struct with any other flatten field and an
/// internally tagged / untagged enum leave their keys in the buffer.
/// A generic newtype reads what its argument reads: `W<HashMap<..>>` is a map
/// (every key), `W<Page>` is not.
#[test]
fn generic_newtype_reads_like_its_argument() {
    let items: Vec<syn::Item> = [
        "struct Wrap<T>(T);",
        "struct Pair((u8, u8));",
        "struct Bare { #[serde(flatten)] w: Wrap }",
        "struct Page { page: u32 }",
        "struct Holds { #[serde(flatten)] w: Wrap<std::collections::HashMap<String, u8>> }",
        "struct Keeps { #[serde(flatten)] w: Wrap<Page> }",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let kinds = kinds_by_ident(&items);
    assert_eq!(kinds.get("Holds"), Some(&FlatKind::Map));
    // `Page` is no map: `Keeps` only leaves its own keys (a struct flattening one).
    assert_eq!(
        kinds.get("Keeps"),
        Some(&FlatKind::Leaves { known_keys: true })
    );
}

/// A const parameter takes a position too: `W<N, HashMap<..>>` over
/// `struct W<const N: usize, T>` reads the map (`T` is the second argument),
/// not the const argument `N` that comes first.
#[test]
fn const_parameter_keeps_argument_positions() {
    let items: Vec<syn::Item> = [
        "struct W<const N: usize, T>(T);",
        "struct Holds { #[serde(flatten)] w: W<N, std::collections::HashMap<String, u8>> }",
        "struct Literal { #[serde(flatten)] w: W<3, std::collections::HashMap<String, u8>> }",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let kinds = kinds_by_ident(&items);
    assert_eq!(kinds.get("Holds"), Some(&FlatKind::Map));
    assert_eq!(kinds.get("Literal"), Some(&FlatKind::Map));
}

#[test]
fn flat_kinds_are_transitive() {
    let items: Vec<syn::Item> = [
        "struct Outer { #[serde(flatten)] h: Option<HasMap> }",
        "struct HasMap { #[serde(flatten)] m: HashMap<String, u8> }",
        "struct Boxed { #[serde(flatten)] m: Box<Option<BTreeMap<String, u8>>> }",
        "struct Plain { #[serde(flatten)] p: Page, m: HashMap<String, u8> }",
        "struct Tuple(HashMap<String, u8>);",
        "struct WrapsWrapper(Tuple);",
        "struct OptNewtype(Option<HashMap<String, u8>>);",
        // Options and wrappers nest: each layer is peeled until the map shows.
        "struct OptBoxed(Option<Box<HashMap<String, u8>>>);",
        "struct OptOpt(Option<Option<HashMap<String, u8>>>);",
        "struct WrapsOptOpt { #[serde(flatten)] n: Option<Option<OptOpt>> }",
        "#[serde(transparent)] struct Clear { #[serde(skip)] marker: (), m: HashMap<String, u8> }",
        "#[serde(transparent)] struct Skipped { #[serde(skip)] marker: () }",
        "struct Pair(HashMap<String, u8>, u8);",
        "struct Flat { #[serde(flatten)] p: Page }",
        "struct SkippedFlat { #[serde(flatten, skip_deserializing)] p: Page }",
        "struct Page { page: u32 }",
        "enum E { V { #[serde(flatten)] m: HashMap<String, u8> } }",
        r#"#[serde(tag = "t")] enum Internal { A }"#,
        "#[serde(untagged)] enum Untagged { A(u8) }",
        "enum WithUntagged { A, #[serde(untagged)] B(u8) }",
        r#"#[serde(tag = "t", content = "c")] enum Adjacent { A(u8) }"#,
        "struct NewInternal(Internal);",
        "fn not_a_type() {}",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let leaves = |known_keys| FlatKind::Leaves { known_keys };
    assert_eq!(
        kinds_by_ident(&items),
        BTreeMap::from([
            ("Adjacent".to_string(), FlatKind::Variant),
            ("Boxed".to_string(), FlatKind::Map),
            ("Clear".to_string(), FlatKind::Map),
            ("E".to_string(), FlatKind::Variant),
            ("Flat".to_string(), leaves(true)),
            ("HasMap".to_string(), FlatKind::Map),
            ("Internal".to_string(), leaves(false)),
            ("NewInternal".to_string(), leaves(false)),
            ("OptBoxed".to_string(), FlatKind::Map),
            ("OptNewtype".to_string(), FlatKind::Map),
            ("OptOpt".to_string(), FlatKind::Map),
            ("Outer".to_string(), FlatKind::Map),
            ("Plain".to_string(), leaves(true)),
            ("Tuple".to_string(), FlatKind::Map),
            ("Untagged".to_string(), leaves(false)),
            ("WithUntagged".to_string(), leaves(false)),
            ("WrapsOptOpt".to_string(), FlatKind::Map),
            ("WrapsWrapper".to_string(), FlatKind::Map),
        ])
    );
}

/// A flattened map that serde skips on input (`skip`, or `skip_deserializing`)
/// reads no keys, so the struct holding it is not a map, and a struct flattening
/// it is not one either.
#[test]
fn skipped_flattened_map_reads_no_keys() {
    let items: Vec<syn::Item> = [
        "struct Skips { #[serde(flatten, skip)] m: HashMap<String, u8>, id: u8 }",
        "struct SkipsDe { #[serde(flatten, skip_deserializing)] m: HashMap<String, u8>, id: u8 }",
        "struct Wraps { #[serde(flatten)] s: Skips }",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let kinds = kinds_by_ident(&items);
    assert!(!kinds.contains_key("Skips"), "{kinds:?}");
    assert!(!kinds.contains_key("SkipsDe"), "{kinds:?}");
    // `Wraps` leaves the keys it reads in the buffer, as any flattened struct
    // with a flatten field of its own does; it is not a map.
    assert_eq!(
        kinds.get("Wraps"),
        Some(&FlatKind::Leaves { known_keys: true }),
        "{kinds:?}"
    );
}

/// Round 18 M-A / M-B, checked against serde itself: a flattened struct
/// with a flatten field of its own leaves its keys for the outer
/// `deny_unknown_fields` and for a later map, and a flattened newtype
/// around a map reads every buffered key.
#[test]
#[allow(dead_code)]
fn serde_leaves_keys_of_a_flattened_struct_with_flatten() {
    #[derive(serde::Deserialize)]
    struct Audit {
        by: String,
    }
    #[derive(serde::Deserialize)]
    struct Meta {
        tag: String,
        #[serde(flatten)]
        audit: Audit,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Denied {
        id: i32,
        #[serde(flatten)]
        meta: Meta,
    }
    #[derive(serde::Deserialize)]
    struct WithMap {
        #[serde(flatten)]
        meta: Meta,
        #[serde(flatten)]
        extra: std::collections::HashMap<String, u8>,
    }
    #[derive(serde::Deserialize)]
    struct Attrs(std::collections::HashMap<String, u8>);
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DeniedAttrs {
        id: u8,
        #[serde(flatten)]
        attrs: Attrs,
    }
    let denied = serde_json::from_str::<Denied>(r#"{"id":1,"tag":"a","by":"b"}"#);
    assert!(denied.is_err_and(|err| err.to_string().contains("unknown field `tag`")));
    assert!(serde_json::from_str::<WithMap>(r#"{"tag":"a","by":"b"}"#).is_err());
    assert!(serde_json::from_str::<DeniedAttrs>(r#"{"id":1,"x":2}"#).is_err());
    assert!(serde_json::from_str::<DeniedAttrs>(r#"{"id":1}"#).is_ok());
}

#[test]
fn differences_propagate_and_names_avoid_collisions() {
    let result = names(
        &[
            ("Line", None, "struct Line { #[serde(default)] qty: u32 }"),
            ("Order", None, "struct Order { lines: Vec<Line> }"),
            ("Wrapper", None, "enum Wrapper { One(Order), Two }"),
            ("Plain", None, "struct Plain { x: u8 }"),
            (
                "UserDto",
                Some("User"),
                "struct User { #[serde(default)] x: u8 }",
            ),
        ],
        &["LineInput", "LineInput2"],
    );
    assert_eq!(
        result,
        [
            ("Line".into(), "LineInput3".into()),
            ("Order".into(), "OrderInput".into()),
            ("User".into(), "UserDtoInput".into()),
            ("UserDto".into(), "UserDtoInput".into()),
            ("Wrapper".into(), "WrapperInput".into()),
        ]
    );
}

#[test]
fn ident_alias_never_shadows_a_real_component() {
    // `User` is a real component; the renamed `UserDto` (ident `User`)
    // must not claim the `User` key.
    let result = names(
        &[
            ("User", None, "struct User { x: u8 }"),
            (
                "UserDto",
                Some("User"),
                "struct User { #[serde(default)] x: u8 }",
            ),
        ],
        &[],
    );
    assert_eq!(result, [("UserDto".into(), "UserDtoInput".into())]);
}

/// The input of `PetB` is `PetB`'s, even though the Rust-ident alias `Pet`
/// (`PetB` is `#[schema(name)]`d from `struct Pet`) sorts before it and names
/// the same input: an input resolves to its component, never to an alias.
#[test]
fn input_resolves_to_its_component_not_a_sorted_alias() {
    let item: syn::Item = syn::parse_str("struct Pet { #[serde(default)] x: u8 }").unwrap();
    let views = [ViewSource {
        name: "PetB",
        rust_ident: Some("Pet"),
        scoped_keys: Vec::new(),
        item: &item,
    }];
    let names = compute_input_names(&views, &BTreeSet::new());
    assert_eq!(names.get("Pet").map(String::as_str), Some("PetBInput"));
    install(names);
    assert_eq!(component_of_input("PetBInput").as_deref(), Some("PetB"));
    install(Arc::default());
}

/// Two renames share the ident `Foo`; the bare `Foo` aliases `A`. A
/// module-qualified field propagates the input view of the type its
/// module declares, in both directions.
#[rstest]
#[case::qualified_differs(
    "struct Foo { #[serde(skip_deserializing)] b: u8 }",
    "struct Foo { a: u8 }",
    "b::Foo",
    true
)]
#[case::bare_alias_differs(
    "struct Foo { b: u8 }",
    "struct Foo { #[serde(skip_deserializing)] a: u8 }",
    "b::Foo",
    false
)]
#[case::unregistered_module(
    "struct Foo { b: u8 }",
    "struct Foo { #[serde(skip_deserializing)] a: u8 }",
    "c::Foo",
    true
)]
fn qualified_references_resolve_their_module(
    #[case] b_src: &str,
    #[case] a_src: &str,
    #[case] field_ty: &str,
    #[case] outer_differs: bool,
) {
    let outer = format!("struct Outer {{ f: {field_ty} }}");
    let result = scoped_names(
        &[
            ("A", Some("Foo"), Some("a::Foo"), a_src),
            ("B", Some("Foo"), Some("b::Foo"), b_src),
            ("Outer", None, None, &outer),
        ],
        &[],
    );
    assert_eq!(
        result.iter().any(|(component, _)| component == "Outer"),
        outer_differs,
        "{result:?}"
    );
    if outer_differs && field_ty == "b::Foo" {
        assert!(
            result.contains(&("b::Foo".into(), "BInput".into())),
            "{result:?}"
        );
        install(Arc::new(
            result
                .into_iter()
                .collect::<BTreeMap<String, String>>()
                .into(),
        ));
        let types: [syn::Type; 1] = [syn::parse_quote!(Vec<b::Foo>)];
        assert!(mentions_input(&types));
        assert_eq!(component_of_input("BInput").as_deref(), Some("B"));
        install(Arc::default());
    }
}

#[test]
fn view_mode_and_installed_names() {
    install(Arc::new(
        BTreeMap::from([("A".to_string(), "AInput".to_string())]).into(),
    ));
    assert!(!in_request_view());
    assert_eq!(input_component("A"), None);
    assert!(has_input("A"));
    assert_eq!(component_of_input("AInput").as_deref(), Some("A"));
    assert_eq!(component_of_input("A"), None);
    let inner = with_request_view(|| {
        assert!(in_request_view());
        (input_component("A"), input_component("B"))
    });
    assert_eq!(inner, (Some("AInput".to_string()), None));
    assert!(!in_request_view());
    assert_eq!(snapshot().len(), 1);
    let types: [syn::Type; 2] = [syn::parse_quote!(Vec<A>), syn::parse_quote!(u8)];
    assert!(mentions_input(&types));
    assert!(!mentions_input(&types[1..]));
    install(Arc::default());
    assert!(!has_input("A"));
}

/// A panic inside the request-view build must not leave the mode on: the
/// guard restores it while unwinding.
#[test]
fn panic_inside_request_view_restores_mode() {
    let panicked = std::panic::catch_unwind(|| with_request_view::<()>(|| panic!("boom")));
    assert!(panicked.is_err());
    assert!(!in_request_view());
}

#[rstest]
#[case::field_value_type(
        "struct A { #[schema(value_type = Vec<W>)] x: u8 }",
        &["Vec", "W", "u8"]
    )]
#[case::struct_conversions(
        r#"#[serde(into = "Out", try_from = "In")] struct A { x: u8 }"#,
        &["In", "Out", "u8"]
    )]
#[case::enum_conversion(
        r#"#[serde(from = "Raw")] enum E { V(Payload) }"#,
        &["Payload", "Raw"]
    )]
fn referenced_idents_cover_overrides(#[case] src: &str, #[case] expected: &[&str]) {
    let item: syn::Item = syn::parse_str(src).unwrap();
    let mut expected: Vec<&str> = expected.to_vec();
    expected.sort_unstable();
    let found = referenced_idents(&item, &BTreeSet::new());
    assert_eq!(
        found.iter().map(String::as_str).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn container_conversion_propagates_input_views() {
    // `Order` deserializes from `RawOrder`, whose request view differs;
    // `Order` itself only names `u8` fields.
    let result = names(
        &[
            (
                "RawOrder",
                None,
                "struct RawOrder { #[serde(default)] qty: u32 }",
            ),
            (
                "Order",
                None,
                r"#[schema(value_type = RawOrder)] struct Order { qty: u8 }",
            ),
        ],
        &[],
    );
    assert_eq!(
        result,
        [
            ("Order".into(), "OrderInput".into()),
            ("RawOrder".into(), "RawOrderInput".into()),
        ]
    );
}

#[test]
fn current_side_follows_the_view() {
    assert_eq!(current_side(), SerdeSide::Serialize);
    assert_eq!(with_request_view(current_side), SerdeSide::Deserialize);
}

/// Two documented types share the Rust ident `Foo` (both renamed, so both are
/// documented) and classify differently. The fixpoint must terminate, each
/// module-qualified reference reads its own `Foo`, and the bare ident (claimed
/// twice) names neither.
#[test]
fn same_ident_types_keep_their_own_kinds() {
    let a: syn::Item =
        syn::parse_str("struct Foo { #[serde(flatten)] page: Page, id: u8 }").unwrap();
    let b: syn::Item = syn::parse_str(r#"#[serde(tag = "kind")] enum Foo { X, Y }"#).unwrap();
    let sources = [
        ViewSource {
            name: "A",
            rust_ident: Some("Foo"),
            scoped_keys: vec!["a::Foo", "crate::a::Foo"],
            item: &a,
        },
        ViewSource {
            name: "B",
            rust_ident: Some("Foo"),
            scoped_keys: vec!["b::Foo", "crate::b::Foo"],
            item: &b,
        },
    ];
    let flat = FlatKinds::of(&sources);
    assert_eq!(
        flat.kinds,
        vec![
            Some(FlatKind::Leaves { known_keys: true }),
            Some(FlatKind::Leaves { known_keys: false }),
        ]
    );
    let kind = |ty: &str| flat.type_kind(&syn::parse_str(ty).unwrap(), &syn::Generics::default());
    assert_eq!(kind("a::Foo"), Some(FlatKind::Leaves { known_keys: true }));
    assert_eq!(
        kind("crate::b::Foo"),
        Some(FlatKind::Leaves { known_keys: false })
    );
    assert_eq!(kind("Foo"), None);
}

/// A module-qualified flattened type resolves through its scoped key, so a
/// same-named type in another module (here one flattening a map) does not
/// lend its kind to it.
#[test]
fn qualified_flattened_type_reads_its_own_module() {
    let a: syn::Item =
        syn::parse_str("struct Meta { #[serde(flatten)] m: HashMap<String, u8> }").unwrap();
    let b: syn::Item = syn::parse_str("struct Meta { id: u8 }").unwrap();
    let outer: syn::Item = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Outer { #[serde(flatten)] meta: b::Meta, id: u8 }",
    )
    .unwrap();
    let sources = [
        ViewSource {
            name: "A",
            rust_ident: Some("Meta"),
            scoped_keys: vec!["a::Meta", "crate::a::Meta"],
            item: &a,
        },
        ViewSource {
            name: "B",
            rust_ident: Some("Meta"),
            scoped_keys: vec!["b::Meta", "crate::b::Meta"],
            item: &b,
        },
    ];
    let flat = FlatKinds::of(&sources);
    let kind = |ty: &str| flat.type_kind(&syn::parse_str(ty).unwrap(), &syn::Generics::default());
    assert_eq!(kind("a::Meta"), Some(FlatKind::Map));
    assert_eq!(kind("b::Meta"), None);
    assert!(!directly_differs(&outer, &flat));
}

#[test]
fn non_type_items_reference_nothing() {
    let item: syn::Item = syn::parse_str("fn f() {}").unwrap();
    assert!(referenced_idents(&item, &BTreeSet::new()).is_empty());
    let flat = FlatKinds::of(&[]);
    assert!(!directly_differs(&item, &flat));
}

/// M2: serde reads a flattened `Box<Option<T>>` like a flattened `Option<T>`
/// (a failing `T` becomes `None`), so its keys accept any value on input.
#[test]
fn serde_reads_a_flattened_boxed_option_leniently() {
    #[derive(serde::Deserialize)]
    struct Page {
        page: u32,
    }
    #[derive(serde::Deserialize)]
    struct Req {
        id: i32,
        #[serde(flatten)]
        page: Box<Option<Page>>,
    }
    let req: Req = serde_json::from_str(r#"{"id":1,"page":"x"}"#).unwrap();
    assert_eq!(req.id, 1);
    assert!(req.page.is_none());
    let req: Req = serde_json::from_str(r#"{"id":1,"page":2}"#).unwrap();
    assert_eq!(req.page.map(|page| page.page), Some(2));
}

/// The premise of the `flatten_leaving_enum_then_map` classification: serde
/// rejects the body, because the map declared after the internally tagged
/// enum also reads the tag `"t": "A"` (a `u8` value).
#[test]
fn leaving_enum_before_map_is_rejected_by_serde() {
    use std::collections::HashMap;

    // The fields are only ever deserialized into, never read back.
    #[allow(dead_code)]
    #[derive(serde::Deserialize)]
    #[serde(tag = "t")]
    enum Kind {
        A { a: u8 },
    }
    #[allow(dead_code)]
    #[derive(serde::Deserialize)]
    struct Outer {
        #[serde(flatten)]
        kind: Kind,
        #[serde(flatten)]
        extra: HashMap<String, u8>,
    }
    assert!(serde_json::from_str::<Outer>(r#"{"t":"A","a":1}"#).is_err());
}

/// A relation to a type with an input view makes the parent's request view
/// differ too: its request body references that input. A relation to a type
/// without one (or an `Option` entity of one) decides nothing.
#[rstest]
#[case::belongs_to("struct Post { id: u8, author: BelongsTo<user::Entity> }", true)]
#[case::optional_belongs_to("struct Post { author: BelongsTo<Option<user::Entity>> }", true)]
#[case::has_many("struct Post { comments: HasMany<user::Entity> }", true)]
#[case::other_entity("struct Post { id: u8, comments: HasMany<comment::Entity> }", false)]
#[case::not_a_relation("struct Post { user: Wrapper<user::Entity> }", false)]
fn relation_targets_make_the_parent_differ(#[case] post_src: &str, #[case] differs: bool) {
    let result = names(
        &[
            (
                "User",
                None,
                "struct User { #[serde(default)] name: String }",
            ),
            ("Comment", None, "struct Comment { body: String }"),
            ("Post", None, post_src),
        ],
        &[],
    );
    assert_eq!(
        result.iter().any(|(component, _)| component == "Post"),
        differs,
        "{result:?}"
    );
}

/// A relation's `<module>::Entity` documents as its FIRST known candidate
/// (`User` before `UserSchema`, see `entity_target`): a `UserSchema` that is
/// not the target does not make the parent's request view differ, while one
/// that is (no `User` component) does.
#[test]
fn relation_documents_the_first_known_entity_candidate() {
    let post = "struct Post { id: u8, author: BelongsTo<user::Entity> }";
    let user = ("User", None, "struct User { id: i32 }");
    let user_schema = (
        "UserSchema",
        None,
        "struct UserSchema { #[serde(default)] name: String }",
    );
    let shadowed = names(&[user, user_schema, ("Post", None, post)], &[]);
    assert_eq!(shadowed, [("UserSchema".into(), "UserSchemaInput".into())]);
    let target = names(&[user_schema, ("Post", None, post)], &[]);
    assert!(
        target.iter().any(|(component, _)| component == "Post"),
        "{target:?}"
    );
}

/// A documented `Map` claims the name: a flattened `Map` is that type, not a
/// std map (which reads every key, so `deny_unknown_fields` would reject
/// them).
#[test]
fn local_map_type_is_not_a_std_map() {
    let outer =
        "#[serde(deny_unknown_fields)] struct Outer { #[serde(flatten)] inner: Map, id: u8 }";
    let local = names(
        &[
            ("Map", None, "struct Map { x: u8 }"),
            ("Outer", None, outer),
        ],
        &[],
    );
    assert!(
        !local.iter().any(|(component, _)| component == "Outer"),
        "{local:?}"
    );
    let std = names(
        &[(
            "Outer",
            None,
            "#[serde(deny_unknown_fields)] struct Outer { #[serde(flatten)] inner: HashMap<String, u8>, id: u8 }",
        )],
        &[],
    );
    assert!(
        std.iter().any(|(component, _)| component == "Outer"),
        "{std:?}"
    );
}

/// A documented `Decimal` claims the name: a field of that type is the local
/// type, not the std decimal (which is also read from a JSON number).
#[test]
fn local_decimal_type_is_not_the_std_decimal() {
    let local = names(
        &[
            ("Decimal", None, "struct Decimal { v: u8 }"),
            ("Price", None, "struct Price { amount: Decimal }"),
        ],
        &[],
    );
    assert!(local.is_empty(), "{local:?}");
    let std = names(&[("Price", None, "struct Price { amount: Decimal }")], &[]);
    assert_eq!(std, [("Price".into(), "PriceInput".into())]);
}
