//! A bare name imported from `std` under an alias (`use std::collections::HashMap
//! as Map;`, `use std::time::Duration as D;`) names the std item: it compiles
//! (no `Schema` assertion on the alias itself) and documents the item's schema
//! (R94-MR4-M1).
#![deny(warnings)]

use std::collections::HashMap as Map;
use std::time::Duration as D;

use vespera::Schema;
use vespera::serde_json::to_value;

#[derive(Schema)]
pub struct Limits {
    pub counts: Map<String, u8>,
    pub timeout: D,
    pub plain_counts: std::collections::HashMap<String, u8>,
    pub plain_timeout: std::time::Duration,
}

#[test]
fn std_item_aliases_document_the_std_item() {
    let schema = vespera::schema!(Limits);
    let properties = schema.properties.as_ref().expect("properties");
    let property = |name: &str| to_value(&properties[name]).expect("schema serializes");
    assert_eq!(property("counts"), property("plain_counts"));
    assert_eq!(property("timeout"), property("plain_timeout"));
    assert_eq!(
        property("counts")["type"],
        "object",
        "{}",
        property("counts")
    );
}
