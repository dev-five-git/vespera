//! A `#[cfg]`-gated `use serde_json::*;` beside the module's `use crate::models::*;` glob
//! decides the bare `Map` of the derive: a build that drops the gated glob reads the crate's
//! `Map` through the other glob, and vespera does not evaluate the cfg, so the field that
//! names `Map` is refused rather than read as a JSON object (R110-MLF-4).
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
    #[cfg(test)]
    use serde_json::*;
    use vespera_macro::Schema;

    #[derive(Schema)]
    pub struct Page {
        pub m: Map,
    }
}

fn main() {}
