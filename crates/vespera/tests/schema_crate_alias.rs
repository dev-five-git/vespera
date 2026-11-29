//! A leaf written through a crate alias is documented exactly as the same
//! type written with its crate's own name (R48-MR4-M1). The assertions accept
//! the leaf (E0277 before the fix), and the type-schema conversion reads the
//! aliased root the same way (`use vespera::serde_json as sj;`, `use uuid as u;`).
//! A user type reached through a module alias (`use crate::models as m;`) is
//! documented by its declared component name, like the bare path.
#![deny(warnings)]

use uuid as u;
use vespera::Schema;
use vespera::serde_json as sj;
use vespera::serde_json::to_value;

mod models {
    use vespera::Schema;

    #[derive(Schema)]
    #[schema(name = "ThingDto")]
    pub struct Thing {
        pub n: u8,
    }
}

use crate::models as m;

#[derive(Schema)]
pub struct Aliased {
    pub extra: sj::Map<String, u8>,
    pub bare_map: serde_json::Map<String, u8>,
    pub raw: sj::Value,
    pub bare_value: serde_json::Value,
    pub id: u::Uuid,
    pub bare_id: uuid::Uuid,
    pub thing: m::Thing,
    pub bare_thing: models::Thing,
}

fn documented(name: &str) -> serde_json::Value {
    let schema = vespera::schema!(Aliased);
    let properties = schema.properties.as_ref().expect("properties");
    to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn aliased_serde_json_map_documents_the_bare_object() {
    let extra = documented("extra");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
    assert_eq!(extra, documented("bare_map"));
}

#[test]
fn aliased_serde_json_value_documents_like_the_bare_value() {
    let raw = documented("raw");
    assert_eq!(raw, documented("bare_value"));
    assert_eq!(raw, serde_json::json!({}), "{raw}");
}

#[test]
fn aliased_uuid_documents_like_the_bare_uuid() {
    let id = documented("id");
    assert_eq!(id["format"], "uuid", "{id}");
    assert_eq!(id, documented("bare_id"));
}

#[test]
fn aliased_user_type_documents_the_declared_component() {
    let thing = documented("thing");
    assert_eq!(
        thing,
        serde_json::json!({"$ref": "#/components/schemas/ThingDto"}),
        "{thing}"
    );
    assert_eq!(thing, documented("bare_thing"));
}
