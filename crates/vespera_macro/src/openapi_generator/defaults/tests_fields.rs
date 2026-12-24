//! Which fields the default pass looks at, and what it looks up for them.

use std::{cell::Cell, collections::BTreeMap};

use rstest::rstest;
use serde_json::json;
use vespera_core::schema::Schema;

use super::*;

/// Every attribute one of the readers takes a default from is looked at; the
/// other way round the walk may only be spared.
#[rstest]
#[case::bare(syn::parse_quote!(#[serde(default)]), true)]
#[case::function(syn::parse_quote!(#[serde(rename = "a", default = "f")]), true)]
#[case::literal(syn::parse_quote!(#[schema(minimum = 1, default = "1")]), true)]
#[case::raw(syn::parse_quote!(#[serde(r#default)]), true)]
#[case::unreadable_list(syn::parse_quote!(#[serde(rename = , default)]), true)]
#[case::unreadable_group(syn::parse_quote!(#[serde(x = (a, default = "f"))]), true)]
#[case::rename(syn::parse_quote!(#[serde(rename = "default")]), false)]
#[case::longer_name(syn::parse_quote!(#[schema(default_response)]), false)]
#[case::no_list(syn::parse_quote!(#[schema = "default"]), false)]
#[case::other_attribute(syn::parse_quote!(#[garde(default)]), false)]
fn an_attribute_that_may_name_a_default(#[case] attribute: syn::Attribute, #[case] looked: bool) {
    assert_eq!(may_name_default(&attribute), looked);
    let attributes = [attribute];
    let read = extract_default(&attributes).is_some()
        || extract_schema_default_attr(&attributes).is_some();
    assert!(looked || !read);
}

/// The module of a struct is found through its source files: only a field that
/// takes its type's default asks for it.
#[rstest]
#[case::types_default("struct S { #[serde(default)] a: u8, #[serde(default)] b: u8 }", 2)]
#[case::absent_key("struct S { #[serde(default)] a: Option<Option<u8>> }", 0)]
#[case::read_by_nobody("struct S { #[schema(other(default))] a: u8 }", 0)]
#[case::other(
    "struct S { #[serde(default = \"f\")] a: u8, #[schema(default = \"1\")] b: u8, c: u8 }",
    0
)]
fn the_source_module_is_looked_up_on_demand(#[case] src: &str, #[case] lookups: usize) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let mut schema = Schema::object();
    let asked = Cell::new(0);
    let module = || {
        asked.set(asked.get() + 1);
        &[][..]
    };
    let stored = BTreeMap::from([("c".to_string(), json!(1))]);
    process_default_functions_in(
        &item,
        None,
        &mut schema,
        &stored,
        SerdeSide::Serialize,
        &module,
        &|_| false,
    );
    assert_eq!(asked.get(), lookups);
}
