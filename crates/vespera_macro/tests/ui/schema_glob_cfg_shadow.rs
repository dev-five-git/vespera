//! A `#[cfg]`-gated import of `Map` beside a serde_json glob may shadow the glob in
//! one build and not in another, and vespera does not evaluate the cfg, so a field
//! that names `Map` is refused and the import written as the full path (R103-SCOPE-2).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod models {
    pub struct Map {
        pub x: u8,
    }
}

pub mod api {
    use serde_json::*;
    #[cfg(test)]
    use crate::models::Map;
    use vespera_macro::Schema;

    #[derive(Schema)]
    pub struct Page {
        pub m: Map<String, u8>,
    }
}

fn main() {}
