//! A module between a derive and the crate root that declares its own `Map` shadows
//! the root's glob-visible `Map` alias for the derive (R101-SCOPE-2): the field is
//! `a::Map`, a valid schema, not an inherited alias to refuse.
#![allow(dead_code)]

extern crate self as vespera;

use vespera_macro::Schema;

pub trait Schema {}
pub trait __Documents {}
pub struct __FieldType<T: Schema>(core::marker::PhantomData<T>);

use std::collections::BTreeMap as Map;

fn root_map(_: &Map<String, u8>) {}

pub mod a {
    use super::*;

    #[derive(Schema)]
    pub struct Map {
        pub x: u8,
    }

    pub mod b {
        use super::*;
        use vespera_macro::Schema;

        #[derive(Schema)]
        pub struct Page {
            pub m: Map,
        }
    }
}

fn main() {}
