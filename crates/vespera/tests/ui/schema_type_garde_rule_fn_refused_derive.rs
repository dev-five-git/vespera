//! A `#[derive(Schema)]` that is refused still writes the hidden functions
//! of the struct's `#[garde(custom(..))]` rules: a `schema_type!` of the
//! struct reads it from its file and names them, and would otherwise add
//! "no associated function `__vespera_garde_..`" (E0599) per rule and per
//! DTO to the one error the derive reports.
mod models {
    fn short(value: &str, _: &()) -> garde::Result {
        if value.len() < 5 { Ok(()) } else { Err(garde::Error::new("long")) }
    }

    #[derive(serde::Deserialize, vespera::Schema, garde::Validate)]
    pub struct Src {
        #[schema(min_length = "three")]
        #[garde(custom(short))]
        pub name: String,
    }
}

mod routes {
    vespera::schema_type!(First from crate::models::Src, ignore);
    vespera::schema_type!(Second from crate::models::Src, partial, ignore);
}

fn main() {}
