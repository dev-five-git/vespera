//! A `cfg`-gated `use serde_json::Map as M;` beside a std alias of the same name (R111-B):
//! the readings disagree between the builds, so the field is refused, not expanded to
//! the std type in every build.
use vespera::Schema;

#[cfg(test)]
use vespera::serde_json::Map as M;
#[cfg(not(test))]
use std::collections::BTreeMap as M;

#[derive(Schema)]
pub struct Page {
    pub m: M<String, u8>,
}

fn main() {}
