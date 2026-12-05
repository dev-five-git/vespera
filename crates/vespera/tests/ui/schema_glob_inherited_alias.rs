//! A derive's module inherits `Map` through `use super::*;`. vespera does not
//! follow an alias through a glob import, so the field is a compile error that
//! names the import, not a schema that silently differs (R100 strict alias rule).

pub mod a {
    use std::collections::BTreeMap as Map;

    pub mod b {
        use super::*;
        use vespera::Schema;

        #[derive(Schema)]
        pub struct Page {
            pub m: Map<String, u8>,
        }
    }
}

fn main() {}
