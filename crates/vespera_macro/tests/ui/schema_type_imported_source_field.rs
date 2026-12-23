//! An error about a field of a source the call site IMPORTS by its bare
//! name: the struct is found through the module tree, whose definitions are
//! kept as text per module (`module_scope::struct_index`). The error is
//! reported at the name the call writes, as for a source named by its path.
#![allow(unexpected_cfgs)]
use vespera_macro::schema_type;

// Never compiled; read from the file (see `schema_type_dropped_field.rs`).
#[cfg(vespera_never_set)]
mod model {
    /// A source with a "quoted" doc, a \ and a {brace}.
    pub struct Seeded {
        pub id: i32,
        pub name: String,
    }
}

#[cfg(vespera_never_set)]
use model::Seeded;

schema_type!(Picked from Seeded, ignore, pick = ["id", "missing"]);

schema_type!(Omitted from Seeded, ignore, omit = ["absent"]);

schema_type!(Named from model::Seeded, ignore, pick = ["missing"]);

fn main() {}
