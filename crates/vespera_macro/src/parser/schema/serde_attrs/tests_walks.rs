//! How often a step of the conversion parses a type's `#[serde(..)]` lists:
//! once per list, however many of its keys the step reads. (A parse builds a
//! token buffer, parses every key's path and value again and, inside the
//! compiler, asks it for each of their tokens.) A sidecar of `serde_attrs`.

use std::collections::{BTreeSet, HashMap, HashSet};

use rstest::rstest;

use super::LIST_WALKS;
use crate::parser::schema::{
    parse_enum_to_schema, parse_struct_to_schema,
    request_view::{ViewSource, compute_input_names, with_request_view},
    wire_override::derive_codec_error,
};

/// Four lists: the container's and one on three of the four fields.
const ORDER: &str = r#"
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Order {
        #[serde(alias = "ref")]
        reference: String,
        #[serde(rename = "qty", skip_serializing_if = "Vec::is_empty")]
        quantities: Vec<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        id: u8,
    }
"#;

/// Five lists: the container's, one per variant and one on a field.
const EVENT: &str = r#"
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Event {
        #[serde(rename = "made", alias = "created")]
        Created {
            #[serde(default)]
            id: u32,
            name: String,
        },
        #[serde(rename_all = "camelCase")]
        Moved { from_place: String },
        #[serde(other)]
        Unknown,
    }
"#;

fn walks(step: impl FnOnce()) -> usize {
    let before = LIST_WALKS.get();
    step();
    LIST_WALKS.get() - before
}

/// Both views of a type, each parsing every list once.
#[rstest]
#[case::structure(ORDER, 4)]
#[case::enumeration(EVENT, 5)]
fn a_conversion_parses_each_list_once(#[case] src: &str, #[case] lists: usize) {
    let (known, definitions) = (HashSet::<String>::new(), HashMap::<String, String>::new());
    let item: syn::Item = syn::parse_str(src).unwrap();
    let convert = || match &item {
        syn::Item::Enum(item) => drop(parse_enum_to_schema(item, &known, &definitions)),
        syn::Item::Struct(item) => drop(parse_struct_to_schema(item, &known, &definitions)),
        _ => unreachable!("a type"),
    };
    assert_eq!(walks(convert), lists, "response view");
    assert_eq!(walks(|| with_request_view(convert)), lists, "request view");
}

/// The request-view checks of a whole document.
#[test]
fn the_request_view_checks_parse_each_list_once() {
    let items: Vec<syn::Item> = [ORDER, EVENT]
        .iter()
        .map(|src| syn::parse_str(src).unwrap())
        .collect();
    let sources: Vec<ViewSource<'_>> = ["Order", "Event"]
        .into_iter()
        .zip(&items)
        .map(|(name, item)| ViewSource {
            name,
            rust_ident: None,
            scoped_keys: Vec::new(),
            item,
        })
        .collect();
    let taken = BTreeSet::new();
    let step = || assert_eq!(compute_input_names(&sources, &taken).len(), 2);
    assert_eq!(walks(step), 9);
}

/// `#[derive(Schema)]`'s codec check reads each field's list once, and the
/// container's only for a field with a codec.
#[rstest]
#[case::no_codec(ORDER, 3)]
#[case::codec(
    r#"#[serde(into = "Wire", from = "Wire")] struct A { #[serde(with = "codec")] at: u8, id: u8 }"#,
    3
)]
fn the_derive_check_parses_each_field_list_once(#[case] src: &str, #[case] expected: usize) {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let step = || assert!(derive_codec_error(&input).is_none());
    assert_eq!(walks(step), expected);
}
