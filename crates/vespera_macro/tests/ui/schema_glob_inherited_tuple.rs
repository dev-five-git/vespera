//! A tuple struct's field that roots a name its module inherits through a glob is
//! refused like a named field's (R101-SCOPE-1): the stored text would otherwise
//! document the glob's item as the wrong type.
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod a {
    use std::collections::BTreeMap as Map;

    pub mod b {
        use super::*;
        use vespera_macro::Schema;

        #[derive(Schema)]
        pub struct Wrap(pub Map<String, u8>);
    }
}

fn main() {}
