//! A `type` alias of another crate cannot be read (issue #993): the compiler names the
//! type behind it, which has no `Schema` impl to assert, and the note says to write that
//! type in the field. An alias of the crate itself is documented as what it stands for.
use vespera::Schema;

pub type Count = i32;

#[derive(Schema)]
pub struct Counted {
    pub own: Count,
    pub other: std::ffi::c_int,
}

fn main() {}
