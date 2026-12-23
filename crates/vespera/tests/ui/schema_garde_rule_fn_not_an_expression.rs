//! A `#[garde(custom(..))]` rule that is not an expression, on a struct that
//! derives `Schema`. The derive does not parse a two-parameter closure before
//! it writes the hidden function for it (the parse was most of what a rule
//! cost every such struct), so rustc reports the closure's body where it is
//! written and drops the derive's output, beside the error garde's derive
//! has for the rule.
mod models {
    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Src {
        #[garde(custom(|v: &usize, _: &()| let))]
        pub n: usize,
    }
}

fn main() {}
