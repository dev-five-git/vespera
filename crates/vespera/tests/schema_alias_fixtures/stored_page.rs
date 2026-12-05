//! The model file of `schema_alias_stored_text_round100.rs`: `Page.m` is this
//! file's `Map` struct. The test file aliases `Map` to a `BTreeMap` and declares
//! a `Page` of its own, so the call-site aliases must not apply to this text.

use vespera::Schema;

#[allow(dead_code)]
#[derive(Schema)]
pub struct Map {
    pub x: u8,
}

#[allow(dead_code)]
#[derive(Schema)]
pub struct Page {
    pub m: Map,
}
