//! A `use std::collections::HashMap as Map;` binds `Map` in its own module only:
//! a `struct Map` that a different module of the same file declares does not
//! drop the alias, so `Map<String, u8>` in `db` still names the std map
//! (R96-M4-L2, round-95 regression of R95-MR4-L1).
#![deny(warnings)]

#[allow(dead_code)]
mod db {
    use std::collections::HashMap as Map;

    use vespera::Schema;

    #[derive(Schema)]
    pub struct Stats {
        pub counts: Map<String, u8>,
    }
}

#[allow(dead_code)]
pub mod models {
    pub struct Map;
}

#[test]
fn an_alias_is_not_dropped_by_another_modules_declaration() {
    let schema = vespera::schema!(db::Stats);
    let properties = schema.properties.as_ref().expect("properties");
    let counts = vespera::serde_json::to_value(&properties["counts"]).expect("schema serializes");
    assert_eq!(counts["type"], "object", "{counts}");
    assert_eq!(
        counts["additionalProperties"]["format"], "uint8",
        "{counts}"
    );
}

/// R97-MR4-M1: the `Map` alias of `db` binds in `db` only. The sibling module's
/// `Map` is its own struct, so `Page`'s field is that user type: the derive's
/// `Schema` assertion holds, and the file-wide std alias would have made it a
/// bare `std::collections::HashMap` (missing its generics, a compile error).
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
fn a_sibling_modules_user_map_is_its_own_type() {
    let schema = vespera::schema!(shelves::Map);
    let properties = schema.properties.as_ref().expect("properties");
    let width = vespera::serde_json::to_value(&properties["width"]).expect("schema serializes");
    assert_eq!(width["format"], "uint8", "{width}");
}
