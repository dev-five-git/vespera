//! A `#[garde(custom(..))]` rule that is not an expression, on a struct that
//! derives `Schema`. The derive does not parse a two-parameter closure before
//! it writes the hidden function for it (the parse was most of what a rule
//! cost every such struct), so rustc reports the closure's body where it is
//! written, beside the error garde's derive has for the rule. The function
//! is pasted through a `macro_rules!` macro, so that is all: the derive's
//! output parses whatever the rule holds, and the struct keeps its `Schema`
//! impl (cycle 2 round 9 lost it: "proc-macro derive produced unparsable
//! tokens").
mod models {
    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Src {
        #[garde(custom(|v: &usize, _: &()| let))]
        pub n: usize,
    }
}

fn main() {}
