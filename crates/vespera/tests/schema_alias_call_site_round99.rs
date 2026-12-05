//! A derive in another file documents its own `Map`, though the file that runs
//! `schema!` imports `BTreeMap as Map` (R99-S-4): the call-site aliases apply
//! only to the items that file declares.
#![deny(warnings)]

use std::collections::BTreeMap as Map;

#[path = "schema_alias_fixtures/holder_map.rs"]
#[allow(dead_code)]
mod holder_map;

#[allow(dead_code)]
fn takes_a_map(_: &Map<String, u8>) {}

#[test]
fn a_derive_in_another_file_keeps_its_own_map() {
    let holder = vespera::schema!(holder_map::Holder);
    let properties = holder.properties.as_ref().expect("properties");
    let m = vespera::serde_json::to_value(&properties["m"]).expect("schema serializes");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}
