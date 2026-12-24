//! Two modules of this file each derive a page with a `Map` leaf, and each derive
//! reads the crate aliases of its own module only (R99-S-1): the `BTreeMap as Map`
//! alias of `alias_v1` does not rewrite the user `Map` struct of `alias_v2`.
//! The same-named pair (`Page` in both modules) is covered by the unit test
//! `a_derive_at_its_own_position_sees_its_own_module`: `schema!` cannot address
//! two same-named schemas of one crate, so the v2 page is named apart here.
//!
//! Two modules may have one type under one name, whatever the spaces in its attribute
//! lists are: the text a derive stores holds none of the file's (another definition of
//! a name is a compile error).
#![deny(warnings)]

#[allow(dead_code)]
pub mod alias_v1 {
    use std::collections::BTreeMap as Map;
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Page {
        pub a: Map<u8, u8>,
    }
}

#[allow(dead_code)]
pub mod alias_v2 {
    use vespera::Schema;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }

    #[derive(Schema)]
    pub struct AliasV2Page {
        pub m: Map,
    }
}

#[allow(dead_code)]
pub mod formatted {
    use vespera::Schema;

    #[derive(Schema)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub struct Spelled {
        #[serde(rename(serialize = "one", deserialize = "one"), alias = "first")]
        #[schema(minimum = -1, maximum = 2.5)]
        pub number: f64,
        #[serde(alias = "second")]
        #[schema(min_length = 1, pattern = r"^\d+$")]
        pub some_text: String,
        #[schema(value_type = Vec<String>)]
        pub list: Vec<u8>,
    }
}

/// [`formatted`] as no formatter leaves it.
#[allow(dead_code)]
#[rustfmt::skip]
pub mod squeezed {
    use vespera::Schema;

    #[derive(Schema)]
    #[serde(rename_all="camelCase",deny_unknown_fields)]
    pub struct Spelled {
        #[serde(rename (serialize="one",deserialize="one"),alias="first")]
        #[schema(minimum= -1,maximum=2.5)]
        pub number: f64,
        #[serde( alias = "second" )]
        #[schema(min_length=1,pattern=r"^\d+$")]
        pub some_text: String,
        #[schema(value_type=Vec< String >)]
        pub list: Vec<u8>,
    }
}

fn property(schema: &vespera::schema::Schema, name: &str) -> serde_json::Value {
    let properties = schema.properties.as_ref().expect("properties");
    vespera::serde_json::to_value(&properties[name]).expect("schema serializes")
}

#[test]
fn a_map_alias_of_another_module_does_not_rewrite_this_map() {
    let m = property(&vespera::schema!(alias_v2::AliasV2Page), "m");
    assert_eq!(m["$ref"], "#/components/schemas/Map", "{m}");
}

#[test]
fn the_alias_still_applies_in_its_own_module() {
    let a = property(&vespera::schema!(alias_v1::Page), "a");
    assert_eq!(a["type"], "object", "{a}");
}

/// That the two compile is what is tested.
#[test]
fn a_type_in_two_spellings_is_one_definition() {
    let number = property(&vespera::schema!(formatted::Spelled), "one");
    assert_eq!(number["minimum"].as_f64(), Some(-1.0), "{number}");
}
