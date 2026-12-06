//! A `#[cfg]`-gated `use serde_json::Map` in a nested module decides the bare `Map` of
//! the module's field, where the ancestor's own `use` gives the crate's `Map`. A build
//! that drops the gated import reads the crate's `Map`, and vespera does not evaluate
//! the cfg, so the field that names `Map` is refused (R108-SCOPE-1).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod models {
    pub struct Map {
        pub x: u8,
    }
}

pub mod api {
    use crate::models::Map;

    pub mod page {
        use super::*;
        #[cfg(test)]
        use serde_json::Map;
        use vespera_macro::Schema;

        #[derive(Schema)]
        pub struct Page {
            pub m: Map,
        }
    }
}

fn main() {}
