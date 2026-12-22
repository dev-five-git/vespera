//! An error inside a `#[garde(..)]` rule `schema_type!` copies is reported at
//! the `schema_type!` that emitted the rule, alike for the first DTO of a
//! source (the rule list is walked) and for the next one (the walk is reused):
//! both read the rule back from its text. `LIMIT` is an item a macro
//! generates, which the walk cannot see and leaves as written.
macro_rules! limit {
    () => {
        pub const LIMIT: usize = 5;
    };
}

mod models {
    limit!();

    #[derive(serde::Deserialize, garde::Validate)]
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
