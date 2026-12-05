//! Two modules of this file each derive a page with a `Map` leaf, and each derive
//! reads the crate aliases of its own module only (R99-S-1): the `BTreeMap as Map`
//! alias of `alias_v1` does not rewrite the user `Map` struct of `alias_v2`.
#![deny(warnings)]

#[allow(dead_code)]
pub mod alias_v1 {
    use std::collections::BTreeMap as Map;
    use vespera::Schema;

    #[derive(Schema)]
    pub struct AliasV1Page {
        pub a: Map<u8, u8>,
    }
}

#[allow(dead_code)]
pub mod alias_v2 {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }

    #[derive(Schema)]
    pub struct AliasV2Page {
        pub m: Map,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_map_alias_of_another_module_does_not_rewrite_this_map() {
    let m = property(&vespera::schema!(alias_v2::AliasV2Page), "m");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}

#[test]
fn the_alias_still_applies_in_its_own_module() {
    let a = property(&vespera::schema!(alias_v1::AliasV1Page), "a");
    assert_eq!(a["type"], "object", "{a}");
}
