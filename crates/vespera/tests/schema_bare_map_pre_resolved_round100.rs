//! A derive whose module imports serde_json's `Map` documents its `Map` as an
//! object even where another derive of the crate is a user struct named `Map`
//! (R100-SCOPE-1): the stored text names the serde_json map in full. The user
//! `Map` derives in another module and keeps its `$ref`.
#![deny(warnings)]

#[allow(dead_code)]
pub mod json_side {
    use vespera::Schema;
    use vespera::serde_json::Map;

    #[derive(Schema)]
    pub struct Settings {
        pub extra: Map<String, u8>,
    }
}

#[allow(dead_code)]
pub mod user_side {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }

    #[derive(Schema)]
    pub struct Holder {
        pub m: Map,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_serde_json_map_import_documents_an_object_beside_a_user_map() {
    let extra = property(&vespera::schema!(json_side::Settings), "extra");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
}

#[test]
fn the_user_map_keeps_its_reference() {
    let m = property(&vespera::schema!(user_side::Holder), "m");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}
