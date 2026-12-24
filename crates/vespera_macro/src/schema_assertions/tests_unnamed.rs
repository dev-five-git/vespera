//! The inherited-name refusal of the fields `emit_field_assertions` does not walk
//! as named struct fields: tuple-struct fields and enum variant payloads
//! (R101-SCOPE-1). A unit test's call site declares no file, so the inherited
//! names are given (`inherited_names_of`) rather than read.

use super::map_leaf::inherited_names_of;
use super::tests::site_with;
use super::*;
use crate::schema_assertions::with_test_call_site_aliases;

/// The number of refusals of the fields of `src` that name the inherited `Map`.
fn refusals(src: &str) -> usize {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let mut facts = ScopeFacts::default();
    facts.inherited = inherited_names_of(&[("Map", "std::collections::BTreeMap")]);
    let checked = Checked::read(&input).unwrap();
    let emitted = emit_field_assertions(&input, &checked, &site_with(facts)).to_string();
    // Its one item is the refusal: no leaf of these fields is asserted.
    assert!(!emitted.contains("__vespera_assert_schema"), "{emitted}");
    emitted.matches("compile_error").count()
}

#[rstest::rstest]
#[case::tuple_struct_field("struct Wrap(pub Map<String, u8>);", 1)]
#[case::variant_tuple_payload("enum E { V(Map<String, u8>) }", 1)]
#[case::variant_named_field("enum E { V { m: Map<String, u8> } }", 1)]
#[case::serde_skipped_field("struct Wrap(#[serde(skip)] Map<String, u8>);", 0)]
#[case::serde_skipped_variant("enum E { #[serde(skip)] V(Map<String, u8>) }", 0)]
#[case::schema_any_field("struct Wrap(#[schema(any)] Map<String, u8>);", 0)]
#[case::value_type_replaces_the_type("struct Wrap(#[schema(value_type = u8)] Map<String, u8>);", 0)]
#[case::serde_with_pair(
    r#"enum E { V(#[serde(serialize_with = "f", deserialize_with = "g")] Map<String, u8>) }"#,
    0
)]
#[case::a_user_type_of_another_name("struct Wrap(pub Other<String, u8>);", 0)]
#[case::a_named_field_is_refused_once("struct Named { m: Map<String, u8> }", 1)]
fn an_inherited_alias_of_an_unnamed_or_variant_field_is_refused(
    #[case] src: &str,
    #[case] expected: usize,
) {
    assert_eq!(refusals(src), expected, "{src}");
}

/// Without injected aliases a unit test's call site declares no file, so
/// `call_site_path` reads no alias and borrows the path unchanged.
#[test]
fn call_site_path_without_injected_aliases_borrows_the_path() {
    let path: syn::Path = syn::parse_quote!(Map);
    assert!(matches!(
        crate::schema_assertions::call_site_path(&path),
        std::borrow::Cow::Borrowed(_)
    ));
}

/// Outside a stored item `call_site_path` reads the injected call-site aliases
/// and rewrites the root (`sj::Map` becomes the crate's `Map`).
#[test]
fn call_site_path_reads_the_injected_aliases_outside_a_stored_item() {
    let path: syn::Path = syn::parse_quote!(sj::Map);
    let resolved = with_test_call_site_aliases(
        vec![("sj".to_owned(), "vespera::serde_json".to_owned())],
        || crate::schema_assertions::call_site_path(&path).into_owned(),
    );
    let segments: Vec<String> = resolved
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    assert_eq!(segments, ["vespera", "serde_json", "Map"]);
}
