//! `omit` of a raw field name (`r#type`) that another field's
//! `#[garde(matches(..))]` names: the diagnostic points at the `"r#type"`
//! literal. The peer check looks the name up unraw (`type`), which used to
//! find no span and fell back to the source type (R56-SM-L1).
#![allow(unexpected_cfgs)]
use vespera_macro::schema_type;

// Never compiled (`garde` is no attribute here); read from the file. A custom
// cfg the build never sets keeps the struct out of the compile.
#[cfg(vespera_never_set)]
mod form {
    pub struct Signup {
        pub r#type: String,
        #[garde(matches(r#type))]
        pub confirm: String,
    }
}

schema_type!(SignupDto from form::Signup, omit = ["r#type"], ignore);

fn main() {}
