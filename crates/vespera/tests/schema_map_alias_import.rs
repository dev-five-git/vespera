//! A bare `Map` imported through a renamed `serde_json` crate alias
//! (`use vespera::serde_json as sj; use sj::Map;`) is serde_json's `Map`, a
//! JSON object, so its `Schema` assertion is exempt (R46-MR4-M2).
#![deny(warnings)]

use sj::Map;
use vespera::Schema;
use vespera::serde_json as sj;
use vespera::serde_json::to_value;

#[derive(Schema)]
pub struct Settings {
    pub extra: Map<String, u8>,
}

#[test]
fn bare_map_through_a_crate_alias_documents_a_json_object() {
    let schema = vespera::schema!(Settings);
    let properties = schema.properties.as_ref().expect("properties");
    let extra = to_value(&properties["extra"]).expect("schema serializes");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
}
