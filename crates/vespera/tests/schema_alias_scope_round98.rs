//! A `use` binding is private to its module, so an alias a parent module
//! declares is not inherited by a child (R98-M4-M1), and a same-named struct
//! without the derive in a sibling module does not hide the derive module's own
//! alias (R98-M4-H1). A child that glob-imports the parent does not get the
//! parent's alias either (R100 strict rule): that is a compile error, see
//! `tests/ui/schema_glob_inherited_alias.rs`.
#![deny(warnings)]

use std::collections::BTreeMap as Map;

use vespera::Schema;

/// The top-level `Map` alias does not reach `shelves`, whose own `Map` struct
/// is the type `Page.map` names: a `$ref`, not the std map.
#[allow(dead_code)]
pub mod shelves {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub width: u8,
    }

    #[derive(Schema)]
    pub struct Page {
        pub map: Map,
    }
}

#[test]
fn a_child_modules_own_map_is_referenced_not_the_parent_alias() {
    let schema = vespera::schema!(shelves::Page);
    let properties = schema.properties.as_ref().expect("properties");
    let map = vespera::serde_json::to_value(&properties["map"]).expect("schema serializes");
    assert!(
        map["$ref"]
            .as_str()
            .is_some_and(|reference| reference.ends_with("Map")),
        "{map}"
    );
}

/// The top-level alias is the alias of this module too, so the derive sees it.
#[allow(dead_code)]
#[derive(Schema)]
pub struct Counts {
    pub by_name: Map<String, u8>,
}

#[test]
fn a_parent_alias_applies_in_the_module_that_declares_the_derive() {
    let schema = vespera::schema!(Counts);
    let properties = schema.properties.as_ref().expect("properties");
    let by_name = vespera::serde_json::to_value(&properties["by_name"]).expect("schema serializes");
    assert_eq!(by_name["type"], "object", "{by_name}");
    assert_eq!(
        by_name["additionalProperties"]["format"], "uint8",
        "{by_name}"
    );
}
