//! A bare `Map` imported from serde_json in one module does not exempt another
//! module's own `Map` struct from its `Schema` assertion (R99-S-2): each derive
//! reads the imports of its own module only.
#![deny(warnings)]

#[allow(dead_code)]
pub mod json_v1 {
    use vespera::Schema;
    use vespera::serde_json::Map;

    #[derive(Schema)]
    pub struct JsonV1Page {
        pub m: Map<String, u8>,
    }
}

#[allow(dead_code)]
pub mod json_v2 {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }

    #[derive(Schema)]
    pub struct JsonV2Page {
        pub m: Map,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_serde_json_map_import_of_another_module_does_not_exempt_this_map() {
    let m = property(&vespera::schema!(json_v2::JsonV2Page), "m");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}
