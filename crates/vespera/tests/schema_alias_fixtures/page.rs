//! The model file of `schema_alias_defining_file.rs`: its crate aliases are
//! declared here only, so the test file that runs `schema!` has none.

use std::time as st;
use vespera::Schema;
use vespera::serde_json as sj;

#[allow(dead_code)]
#[derive(Schema)]
pub struct Page {
    pub extra: sj::Map<String, u8>,
    pub timeout: st::Duration,
}
