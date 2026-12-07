//! A serde_json `Map` or `Value` imported under another name (`use serde_json::Map as M;`,
//! `use serde_json::{Value as V};`) documents the same schema as the plain spelling: the
//! derive reads the renamed binding as serde_json's item, so no `Schema` assertion is made
//! for it and its schema is the object / value the conversion writes for the plain type.
#![deny(warnings)]

#[allow(dead_code)]
pub mod renamed {
    use vespera::Schema;
    use vespera::serde_json::Map as M;
    use vespera::serde_json::Value as V;

    #[derive(Schema)]
    pub struct Renamed {
        pub map: M<String, u8>,
        pub value: V,
    }
}

#[allow(dead_code)]
pub mod plain {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Plain {
        pub map: vespera::serde_json::Map<String, u8>,
        pub value: vespera::serde_json::Value,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_renamed_serde_json_map_documents_the_plain_map_object() {
    let renamed = property(&vespera::schema!(renamed::Renamed), "map");
    let plain = property(&vespera::schema!(plain::Plain), "map");
    assert_eq!(renamed["type"], "object", "{renamed}");
    assert_eq!(
        renamed["additionalProperties"]["format"], "uint8",
        "{renamed}"
    );
    assert_eq!(renamed, plain);
}

#[test]
fn a_renamed_serde_json_value_documents_the_plain_value_schema() {
    let renamed = property(&vespera::schema!(renamed::Renamed), "value");
    let plain = property(&vespera::schema!(plain::Plain), "value");
    assert_eq!(renamed, plain);
    assert!(renamed.get("$ref").is_none(), "{renamed}");
}
