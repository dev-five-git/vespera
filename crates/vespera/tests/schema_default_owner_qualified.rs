//! A `#[serde(default = "crate::Page::limit")]` whose `impl` block spells the struct's
//! own type with a qualified path (`impl crate::Page` at the crate root,
//! `impl crate::m::Query` / `impl super::m::Query` / `impl self::Query` inside
//! `m`) compiles: the derive resolves the OpenAPI default through that
//! qualifier (R98-SM0-1). Before the fix, only `impl Page` / `impl self::Page`
//! were accepted and the derive refused the field with "cannot statically
//! determine the OpenAPI default".

use serde::Deserialize;
use vespera::Schema;

#[derive(Deserialize, Schema, Debug)]
pub struct Page {
    #[serde(default = "crate::Page::limit")]
    pub n: u32,
}

impl crate::Page {
    pub fn limit() -> u32 {
        6
    }
}

pub mod m {
    use serde::Deserialize;
    use vespera::Schema;

    #[derive(Deserialize, Schema, Debug)]
    pub struct Query {
        #[serde(default = "crate::m::Query::by_crate")]
        pub a: u32,
        #[serde(default = "crate::m::Query::by_super")]
        pub b: u32,
        #[serde(default = "crate::m::Query::by_self")]
        pub c: u32,
    }

    impl crate::m::Query {
        pub fn by_crate() -> u32 {
            11
        }
    }

    impl super::m::Query {
        pub fn by_super() -> u32 {
            12
        }
    }

    impl self::Query {
        pub fn by_self() -> u32 {
            13
        }
    }
}

#[test]
fn qualified_owner_at_the_crate_root_supplies_the_default() {
    let page: Page = serde_json::from_str("{}").expect("default applies");
    assert_eq!(page.n, 6);
}

#[test]
fn qualified_owner_inside_its_own_module_supplies_the_defaults() {
    let query: m::Query = serde_json::from_str("{}").expect("defaults apply");
    assert_eq!((query.a, query.b, query.c), (11, 12, 13));
}
