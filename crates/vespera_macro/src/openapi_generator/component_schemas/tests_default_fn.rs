//! Which struct definitions may name a `#[serde(default = "fn")]` function: the
//! only default that reads the file AST (`may_name_default_fn`). Every other one
//! builds on a worker without it.
//!
//! The classifier reads the stored definition text (`quote!(#item).to_string()`:
//! tokens re-printed, comments and layout gone, doc comments as `#[doc = ..]`).
//! Priority 2 parses that same text back and reads the field attributes with
//! `extract_default`, so the tests normalise each source the way the derive
//! does before asking either question.

use std::collections::{BTreeMap, HashMap, HashSet};

use quote::ToTokens;
use rstest::rstest;

use super::{FileLookup, may_name_default_fn, struct_default_file};
use crate::metadata::StructMetadata;
use crate::openapi_generator::defaults::process_default_functions_for;
use crate::parser::{extract_default, parse_struct_to_schema, schema::SerdeSide};
use vespera_core::schema::{Schema, SchemaRef};

/// The stored definition of `source` (as the derive writes it) and the struct
/// that definition parses back to.
fn stored(source: &str) -> (String, syn::ItemStruct) {
    let item: syn::ItemStruct = syn::parse_str(source).expect("test source parses");
    (item.to_token_stream().to_string(), item)
}

/// Whether Priority 2 reads a `default = "fn"` off any field of `item`.
fn reads_default_fn(item: &syn::ItemStruct) -> bool {
    item.fields
        .iter()
        .any(|field| matches!(extract_default(&field.attrs), Some(Some(_))))
}

/// The schema of `item` with the file AST `file` (or none) for Priority 2.
fn schema_with(item: &syn::ItemStruct, file: Option<&syn::File>) -> Schema {
    let known: HashSet<&str> = HashSet::new();
    let definitions: HashMap<&str, &str> = HashMap::new();
    let mut schema = parse_struct_to_schema(item, &known, &definitions);
    process_default_functions_for(
        item,
        file,
        &mut schema,
        &BTreeMap::new(),
        SerdeSide::Serialize,
        &[],
    );
    schema
}

/// The `default` of property `field` of `schema`, if it has one.
fn default_of(schema: &Schema, field: &str) -> Option<serde_json::Value> {
    match schema.properties.as_ref()?.get(field)? {
        SchemaRef::Inline(property) => property.default.clone(),
        SchemaRef::Ref(_) => None,
    }
}

/// A file whose only function is the one the spellings name.
fn file_with_make() -> syn::File {
    syn::parse_str("fn make() -> u8 { 3 }").expect("test file parses")
}

/// `(classifier, Priority 2 reads a function)` for each spelling. The classifier
/// may say `true` where the AST is not read (conservative); it must never be
/// `false` where it is.
#[rstest]
#[case::spaced("struct S { #[serde(default = \"make\")] x: u8 }", true, true)]
#[case::unspaced("struct S { #[serde(default=\"make\")] x: u8 }", true, true)]
#[case::newline_around_eq("struct S { #[serde(default\n= \"make\")] x: u8 }", true, true)]
#[case::comment_around_eq("struct S { #[serde(default /* c */ = \"make\")] x: u8 }", true, true)]
#[case::raw_string("struct S { #[serde(default = r#\"make\"#)] x: u8 }", true, true)]
#[case::raw_identifier("struct S { #[serde(r#default = \"make\")] x: u8 }", true, true)]
#[case::separate_serde_attrs(
    "struct S { #[serde(rename = \"a\")] #[serde(default = \"make\")] x: u8 }",
    true,
    true
)]
#[case::one_list_many_keys(
    "struct S { #[serde(rename = \"a\", default = \"make\", skip_serializing_if = \"f\")] x: u8 }",
    true,
    true
)]
#[case::cfg_attr_serde(
    "struct S { #[cfg_attr(feature = \"x\", serde(default = \"make\"))] x: u8 }",
    true,
    false
)]
#[case::container_level("#[serde(default = \"make\")] struct S { x: u8 }", true, false)]
#[case::schema_default("struct S { #[schema(default = \"1\")] x: u8 }", true, false)]
#[case::bare_serde_default("struct S { #[serde(default)] x: u8 }", false, false)]
#[case::bare_with_other_keys("struct S { #[serde(default, rename = \"a\")] x: u8 }", false, false)]
#[case::doc_word_only("/// uses the default value\nstruct S { x: u8 }", false, false)]
#[case::field_named_default("struct S { default: u8 }", false, false)]
#[case::field_default_prefix("struct S { default_value: u8 }", false, false)]
#[case::type_named_default("struct Default { x: u8 }", false, false)]
#[case::default_in_type("struct S { x: DefaultThing }", false, false)]
#[case::no_default("struct S { x: u8 }", false, false)]
fn classifier_is_never_false_where_priority_two_reads_a_function(
    #[case] source: &str,
    #[case] classified: bool,
    #[case] reads_fn: bool,
) {
    let (definition, item) = stored(source);
    assert_eq!(
        reads_default_fn(&item),
        reads_fn,
        "Priority 2 reads: {source}"
    );
    assert_eq!(
        may_name_default_fn(&definition),
        classified,
        "classifier: {definition}"
    );
    assert!(
        !reads_fn || may_name_default_fn(&definition),
        "a function default the classifier misses: {definition}"
    );
}

/// A classifier `false` must give the same schema with or without the AST: the
/// spellings that keep the worker path are checked against the pre-change build
/// (which read the AST for every definition containing `default`).
#[rstest]
#[case::bare_serde_default("struct S { #[serde(default)] x: u8 }")]
#[case::bare_with_other_keys("struct S { #[serde(default, rename = \"a\")] x: u8 }")]
#[case::doc_word_only("/// uses the default value\nstruct S { x: u8 }")]
#[case::field_named_default("struct S { default: u8 }")]
#[case::field_default_prefix("struct S { default_value: u8 }")]
#[case::type_named_default("struct Default { x: u8 }")]
#[case::default_in_type("struct S { x: DefaultThing }")]
#[case::no_default("struct S { x: u8 }")]
fn worker_spellings_give_the_same_schema_without_the_ast(#[case] source: &str) {
    let (definition, item) = stored(source);
    assert!(!may_name_default_fn(&definition), "{definition}");
    let file = file_with_make();
    let with_ast = serde_json::to_string(&schema_with(&item, Some(&file))).unwrap();
    let without = serde_json::to_string(&schema_with(&item, None)).unwrap();
    assert_eq!(with_ast, without);
}

/// A classifier `true` spelling of a Priority 2 function needs the AST: with it
/// the function's value is the default, without it there is none. So the AST
/// path is the one that must be taken for these definitions.
#[rstest]
#[case::spaced("struct S { #[serde(default = \"make\")] x: u8 }")]
#[case::unspaced("struct S { #[serde(default=\"make\")] x: u8 }")]
#[case::newline_around_eq("struct S { #[serde(default\n= \"make\")] x: u8 }")]
#[case::comment_around_eq("struct S { #[serde(default /* c */ = \"make\")] x: u8 }")]
#[case::raw_string("struct S { #[serde(default = r#\"make\"#)] x: u8 }")]
#[case::separate_serde_attrs(
    "struct S { #[serde(alias = \"y\")] #[serde(default = \"make\")] x: u8 }"
)]
fn function_defaults_need_the_ast_and_resolve_through_it(#[case] source: &str) {
    let (definition, item) = stored(source);
    assert!(may_name_default_fn(&definition), "{definition}");
    let file = file_with_make();
    assert_eq!(
        default_of(&schema_with(&item, Some(&file)), "x"),
        Some(serde_json::json!(3))
    );
    assert_eq!(default_of(&schema_with(&item, None), "x"), None);
}

/// A struct with no source identity finds its file by its Rust ident when its
/// schema name is not indexed (the fallback a definition-level default reaches).
#[test]
fn a_struct_without_an_identity_finds_its_file_by_its_ident() {
    let mut meta = StructMetadata::new(
        "Renamed".to_string(),
        "struct Ident { #[serde(default = \"make\")] x: u8 }".to_string(),
    );
    meta.rust_ident = Some("Ident".to_string());
    let cache = HashMap::from([("routes/a.rs".to_string(), file_with_make())]);
    let index = HashMap::from([("Ident".to_string(), "routes/a.rs")]);
    let lookup = FileLookup::new(&cache);
    assert!(struct_default_file(&meta, &lookup, &index).is_some());
    meta.rust_ident = None;
    assert!(struct_default_file(&meta, &lookup, &index).is_none());
}
