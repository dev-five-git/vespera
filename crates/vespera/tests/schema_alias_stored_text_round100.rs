//! A derive in another file keeps the text it stored: this file aliases `Map` to
//! a `BTreeMap` and declares a `Page` of its own, and the call-site aliases must
//! not be lent to `stored_page::Page`'s `Map` by the name of that `Page`
//! (R100-SCOPE-3).
#![deny(warnings)]

use std::collections::BTreeMap as Map;

#[path = "schema_alias_fixtures/stored_page.rs"]
#[allow(dead_code)]
mod stored_page;

#[allow(dead_code)]
pub struct Page;

#[allow(dead_code)]
fn takes_a_map(_: &Map<String, u8>) {}

#[test]
fn a_same_named_item_of_this_file_does_not_lend_its_alias() {
    let page = vespera::schema!(stored_page::Page);
    let properties = page.properties.as_ref().expect("properties");
    let m = vespera::serde_json::to_value(&properties["m"]).expect("schema serializes");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}
