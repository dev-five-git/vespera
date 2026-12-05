//! A serde_json glob does not bind a bare `Map` that the derive's module imports
//! explicitly from elsewhere (R102-SCOPE-2): rustc gives the explicit import
//! precedence, so the field keeps the `Map` component instead of documenting an
//! object.
#![deny(warnings)]

#[allow(dead_code)]
pub mod models {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }
}

#[allow(dead_code)]
pub mod api {
    use vespera::Schema;
    #[allow(unused_imports)]
    use vespera::serde_json::*;

    use crate::models::Map;

    #[derive(Schema)]
    pub struct Page {
        pub m: Map,
    }
}

#[test]
fn an_explicit_import_beats_a_serde_json_glob_for_map() {
    let schema = vespera::schema!(api::Page);
    let properties = schema.properties.as_ref().expect("properties");
    let m = vespera::serde_json::to_value(&properties["m"]).expect("schema serializes");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
    assert_ne!(m["type"], "object", "{m}");
}
