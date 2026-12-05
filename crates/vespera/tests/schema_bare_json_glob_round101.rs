//! A derive whose module binds serde_json's `Map` through a glob, and one whose
//! module renames serde_json's `Value` to `JsonValue`, document those spellings
//! beside a user item of the same name (R101-SCOPE-3): the stored text names the
//! serde_json item in full, so the crate-wide `Map` / `JsonValue` components do
//! not decide it.
#![deny(warnings)]

#[allow(dead_code)]
pub mod glob_side {
    use vespera::Schema;
    use vespera::serde_json::*;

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
    pub struct JsonValue {
        pub y: u8,
    }
}

#[allow(dead_code)]
pub mod value_side {
    use vespera::Schema;
    use vespera::serde_json::Value as JsonValue;

    #[derive(Schema)]
    pub struct Payload {
        pub body: JsonValue,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_serde_json_map_glob_documents_an_object() {
    let extra = property(&vespera::schema!(glob_side::Settings), "extra");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
}

#[test]
fn a_renamed_serde_json_value_is_not_the_user_json_value() {
    let body = property(&vespera::schema!(value_side::Payload), "body");
    assert!(
        !body.to_string().contains("#/components/schemas/JsonValue"),
        "{body}"
    );
}
