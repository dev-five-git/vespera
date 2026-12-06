//! A bare `Map` that a glob of a module this file cannot read (`std::iter::*`) may bind
//! is not exempt as serde_json's `Map` (R111-A): the field is asserted, and the error
//! points at writing `serde_json::Map` by its full path.
use std::iter::*;

use vespera::Schema;

#[derive(Schema)]
pub struct Page {
    pub m: Map<String, u8>,
}

fn main() {}
