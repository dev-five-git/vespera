//! `parse_enum_to_schema` converts its payload types under the derived enum's
//! declaring item (R101-SCOPE-4): the call-site file's aliases do not rewrite a
//! payload path the enum's own module wrote, as they do not for a struct.

use std::collections::{HashMap, HashSet};

use super::parse_enum_to_schema;
use crate::schema_assertions::with_test_call_site_aliases;

/// `enum Shape { Grid(Map) }`, where `Map` is a component of the crate, with the
/// call-site file aliasing `Map` to a std map: the payload keeps the `Map` it
/// stores (a component reference), not the alias target. Removing the
/// `with_declaring_item` wrap in `parse_enum_to_schema` makes the alias apply and
/// fails this test.
#[test]
fn an_enum_payload_keeps_its_stored_path_under_the_call_site_aliases() {
    let item: syn::ItemEnum = syn::parse_str("enum Shape { Grid(Map) }").unwrap();
    let known: HashSet<String> = HashSet::from(["Map".to_owned()]);
    let structs: HashMap<String, String> = HashMap::new();
    let schema = with_test_call_site_aliases(
        vec![("Map".to_owned(), "std::collections::BTreeMap".to_owned())],
        || parse_enum_to_schema(&item, &known, &structs),
    );
    let json = serde_json::to_string(&schema).expect("schema serializes");
    assert!(json.contains("#/components/schemas/Map"), "{json}");
}
