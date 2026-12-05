//! A `#[cfg]` twin pair of `Map` (serde_json's and a crate's) in one module decides
//! the bare name differently per build, and vespera does not evaluate the cfg, so a
//! field that names `Map` is refused in either source order (R106-MLF-1).
#![allow(dead_code)]

extern crate self as vespera;

pub trait Schema {}

pub mod models {
    pub struct Map {
        pub x: u8,
    }
}

pub mod serde_first {
    #[cfg(test)]
    use serde_json::Map;
    #[cfg(not(test))]
    use crate::models::Map;
    use vespera_macro::Schema;

    #[derive(Schema)]
    pub struct Page {
        pub m: Map,
    }
}

pub mod crate_first {
    #[cfg(not(test))]
    use crate::models::Map;
    #[cfg(test)]
    use serde_json::Map;
    use vespera_macro::Schema;

    #[derive(Schema)]
    pub struct CratePage {
        pub m: Map,
    }
}

fn main() {}
