//! An enum variant's payload, tuple or named, that roots a name its module inherits
//! through a glob is refused like a named struct field's (R101-SCOPE-1).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod a {
    use std::collections::BTreeMap as Map;

    pub mod b {
        use super::*;
        use vespera_macro::Schema;

        #[derive(Schema)]
        pub enum Shape {
            Grid(Map<String, u8>),
            Cells { cells: Map<String, u8> },
        }
    }
}

fn main() {}
