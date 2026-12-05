//! The model file of `schema_alias_call_site_round99.rs`: `Holder`'s `Map` is
//! the `Map` struct of this file. The test file imports `BTreeMap as Map`, so a
//! call-site alias applied to this text would document a map instead.

use vespera::Schema;

#[allow(dead_code)]
#[derive(Schema)]
pub struct Map {
    pub x: u8,
}

#[allow(dead_code)]
#[derive(Schema)]
pub struct Holder {
    pub m: Map,
}
