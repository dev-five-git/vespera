//! A `#[cfg]`-gated `use serde_json::Map` in a fn body decides the bare `Map` of a derive in
//! that body, and the module's `use crate::models::*;` glob is the other binding: a build that
//! drops the gated import reads the crate's `Map` through the glob, and vespera does not
//! evaluate the cfg, so the field that names `Map` is refused: this pins the decider message
//! (R108-SCOPE-2).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod models {
    pub struct Map {
        pub x: u8,
    }
}

pub mod api {
    use crate::models::*;

    pub fn build() {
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
