//! An error inside a `#[garde(custom(..))]` rule of a source that derives
//! `Schema` is reported where the rule is written, once for each derive that
//! reads it, however many DTOs the source has: `schema_type!` names the hidden
//! function `Schema` wrote for the rule instead of copying its expression, so no
//! DTO holds the rule's tokens (`schema_type_garde_rule_error.rs`: the same rule on a
//! source without the derive is reported at every `schema_type!`).
mod models {
    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Src {
        #[garde(custom(|v: &usize, _: &()| if *v < LIMIT { Ok(()) } else { Err(garde::Error::new("over")) }))]
        pub n: usize,
    }
}

mod routes {
    vespera::schema_type!(First from crate::models::Src, ignore);
    vespera::schema_type!(Second from crate::models::Src, ignore);
}

fn main() {}
