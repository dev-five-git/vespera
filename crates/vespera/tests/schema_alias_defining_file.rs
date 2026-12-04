//! A crate alias is read in the file that DECLARES a struct, not in the file
//! that runs `schema!` (R82-P4-L1): `page::Page` writes `sj::Map` and
//! `st::Duration` through aliases only its own file imports, so it documents
//! exactly like the same struct written with the crates' own names (R82-P4-L2:
//! `use std::time as st;` names std's Duration).
#![deny(warnings)]

#[path = "schema_alias_fixtures/page.rs"]
mod page;

use vespera::Schema;
use vespera::serde_json::to_value;

#[derive(Schema)]
pub struct Bare {
    pub extra: serde_json::Map<String, u8>,
    pub timeout: std::time::Duration,
}

fn documented(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn alias_of_the_declaring_file_documents_the_map() {
    let paged = vespera::schema!(page::Page);
    let extra = documented(&paged, "extra");
    assert_eq!(extra["type"], "object", "{extra}");
    assert_eq!(extra["additionalProperties"]["format"], "uint8", "{extra}");
    assert_eq!(extra, documented(&vespera::schema!(Bare), "extra"));
}

#[test]
fn alias_of_the_declaring_file_documents_the_duration() {
    let paged = vespera::schema!(page::Page);
    let timeout = documented(&paged, "timeout");
    assert_eq!(timeout, documented(&vespera::schema!(Bare), "timeout"));
    assert_ne!(timeout, serde_json::json!({}), "{timeout}");
}
