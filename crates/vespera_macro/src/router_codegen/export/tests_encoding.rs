//! `MediaType.encoding` is a name map (keyed by property name), so a property
//! named like a data keyword (`default`, `example`) under it is still walked
//! and its header schema `$ref` renamed (R56-MR4-L1).

use super::*;

#[test]
fn rewrite_renames_encoding_headers_under_data_named_properties() {
    let mut value = serde_json::json!({
        "paths": { "/x": { "post": { "requestBody": { "content": {
            "multipart/form-data": { "encoding": {
                "default": { "headers": { "X-Rate": {
                    "schema": { "$ref": "#/components/schemas/Item" }
                } } },
                "example": { "headers": { "X-Rate": {
                    "schema": { "$ref": "#/components/schemas/Item" }
                } } }
            } }
        } } } } }
    });
    let renames = BTreeMap::from([("Item".to_string(), "MediaItem".to_string())]);

    rewrite_schema_refs(&mut value, &renames);

    let media = &value["paths"]["/x"]["post"]["requestBody"]["content"]["multipart/form-data"];
    for property in ["default", "example"] {
        assert_eq!(
            media["encoding"][property]["headers"]["X-Rate"]["schema"]["$ref"],
            "#/components/schemas/MediaItem",
            "{property}"
        );
    }
}
