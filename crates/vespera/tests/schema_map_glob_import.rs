//! A bare `Map` in a file that imports `serde_json` through a glob is a JSON
//! object, like the explicit `use serde_json::Map;` spelling: the glob may
//! bring `Map` in through a prelude the scanner cannot follow, so the leaf
//! stays exempt from the `Schema` assertion (R46-MR4-M2). This file has no
//! literal `Map` import, so the exemption rests on the glob alone.
#![deny(warnings)]

use vespera::Schema;
use vespera::serde_json::*;

#[derive(Schema)]
pub struct Settings {
    pub extra: Map<String, u8>,
}

#[test]
fn bare_map_under_a_serde_json_glob_documents_a_json_object() {
    let schema = vespera::schema!(Settings);
    let properties = schema.properties.as_ref().expect("properties");
    let extra = to_value(&properties["extra"]).expect("schema serializes");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
}
