//! A sibling modules alias is not visible in `models`: a derived struct field named
//! `Map` resolves to `models::Map`, not the std map (R98-P4-L1).
#![deny(warnings)]

/// R98-P4-L1: `sib`'s `Map` alias is not visible in `models`, so `Holder.m`
/// names `models::Map` (a `$ref`), not the std map.
#[allow(dead_code)]
pub mod sib {
    use std::collections::BTreeMap as Map;
    pub fn unused(_: Map<u8, u8>) {}
}

#[allow(dead_code)]
pub mod models {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub id: u8,
    }

    #[derive(Schema)]
    pub struct Holder {
        pub m: Map,
    }
}

#[test]
fn a_sibling_alias_does_not_rewrite_a_derived_field() {
    let schema = vespera::schema!(models::Holder);
    let properties = schema.properties.as_ref().expect("properties");
    let field = vespera::serde_json::to_value(&properties["m"]).expect("schema serializes");
    assert!(
        field["$ref"]
            .as_str()
            .is_some_and(|reference| reference.ends_with("Map")),
        "{field}"
    );
}
