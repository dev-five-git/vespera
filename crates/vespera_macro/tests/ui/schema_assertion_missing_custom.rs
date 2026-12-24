#![allow(dead_code)]

extern crate self as vespera;

use vespera_macro::Schema;

pub trait Schema {}
pub trait __Documents {}
pub struct __FieldType<T: Schema>(core::marker::PhantomData<T>);

struct MissingSchema;

#[derive(Schema)]
struct Request {
    custom: MissingSchema,
}

fn main() {}
