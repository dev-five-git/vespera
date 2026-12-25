//! A type that only a field of a derived type names is used by the derive, whether anything uses
//! the derived type or not. rustc reports no unused type whose name starts with an underscore, nor
//! a `schema_type!` DTO: `Row` would be the one type it names.
#![deny(dead_code)]

extern crate self as vespera;

use vespera_macro::Schema;

pub trait Schema {}
pub struct __FieldType<T: Schema>(core::marker::PhantomData<T>);

#[derive(Schema)]
struct Row;

#[derive(Schema)]
struct _Page {
    rows: Vec<Row>,
}

fn main() {}
