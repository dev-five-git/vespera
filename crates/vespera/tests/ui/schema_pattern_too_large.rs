//! A `#[schema(pattern = "...")]` regex that is valid but too large for the
//! validator to compile (a Unicode class repeated two thousand times) is a
//! compile error naming the field, not a panic on the first request that
//! validates it.

use serde::Deserialize;
use vespera::Schema;

#[derive(Deserialize, Schema)]
pub struct Signup {
    #[schema(pattern = r"^\w{1,2000}$")]
    pub slug: String,
}

fn main() {}
