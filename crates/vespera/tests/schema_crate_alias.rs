//! A leaf written through a crate alias (`use vespera::serde_json as sj;`) is
//! classified as the crate it names, like the bare imported `Map` of
//! `schema_map_alias_import.rs` (R48-MR4-M1): `sj::Value` and
//! `sj::Map<String, u8>` need no `Schema` impl, so this derive compiles (it
//! was E0277 before). The documented shape of the aliased spelling is not
//! asserted here.
#![deny(warnings)]

use vespera::Schema;
use vespera::serde_json as sj;

#[derive(Schema)]
pub struct Payload {
    pub raw: sj::Value,
    pub extra: sj::Map<String, u8>,
}

#[test]
fn aliased_serde_json_leaves_derive() {
    let schema = vespera::schema!(Payload);
    let properties = schema.properties.as_ref().expect("properties");
    assert!(properties.contains_key("raw"));
    assert!(properties.contains_key("extra"));
}
