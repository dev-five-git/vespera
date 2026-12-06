//! A `#[cfg]`-gated `use serde_json::Map` that comes first in a fn body decides the bare
//! `Map` of a derive in that body, although the serde_json glob of the module and a
//! later ungated `use` of the crate's `Map` are the other bindings. A build that drops
//! the gated import reads the crate's `Map`, and vespera does not evaluate the cfg, so the
//! field that names `Map` is refused (R108-SCOPE-2).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod models {
    pub struct Map {
        pub x: u8,
    }
}

pub mod api {
    #[allow(unused_imports)]
    use serde_json::*;

    pub fn build() {
        use crate::models::Map;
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
