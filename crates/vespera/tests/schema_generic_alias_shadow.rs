//! A generic parameter named like a `std` alias of the file shadows that alias
//! (`use std::ffi::OsString as Text;` next to `struct Holder<Text> { t: Text }`):
//! the derive must not assert `std::ffi::OsString: Schema` for the field, and
//! the schema documents the type argument (R96-M4-L1).
#![deny(warnings)]

use std::ffi::OsString as Text;

use vespera::serde_json::to_value;
use vespera::{Schema, schema};

#[derive(Schema)]
pub struct Holder<Text> {
    pub t: Text,
}

/// Keeps the file's `Text` import in use: the derive's parameter shadows it.
pub fn keep(value: Text) -> Text {
    value
}

#[test]
fn a_generic_parameter_shadows_the_std_alias_in_the_derive() {
    let schema = schema!(Holder<u8>);
    let properties = schema.properties.as_ref().expect("properties");
    let field = to_value(&properties["t"]).expect("schema serializes");
    assert_eq!(field["type"], "integer", "{field}");
}
