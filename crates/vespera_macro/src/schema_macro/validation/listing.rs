//! The "Available fields" listing of `pick` / `omit` refusals.
//!
//! Lists every name a `pick` / `omit` name may select, so a refusal shows the
//! spellings that work. A JSON name that another field's Rust identifier or
//! another field's JSON name makes ambiguous is marked, not listed plainly
//! (R33-SM5-V1, R50-SM5-V1).

use crate::gather::Gather as _;
use std::collections::HashSet;

use crate::schema_macro::field_selection::{SourceField, source_fields};

/// The entries the "Available fields" listing shows: the named fields a
/// statically false `#[cfg]` (or `feature` predicate) removes are left out
/// (R28-SM4-L1), and so are the fields serde does not serialize (`pick` /
/// `omit` refuse them, R32-SM5-L1). A field whose serde JSON name differs from
/// its Rust identifier is listed under both spellings as separate entries
/// (R32-SM5-L2), since `pick` / `omit` accept either one on its own. A JSON
/// name that another serialized field's Rust identifier shadows is not
/// selectable (`field_selection::select` picks that identifier's field), so it
/// is listed marked as shadowed rather than as a plain name that would read as
/// the other field's spelling (R33-SM5-V1). A JSON name that another field
/// with a different Rust identifier shares is refused as ambiguous
/// (`field_selection::resolve_name`), so it is marked as ambiguous too
/// (R50-SM5-V1), unless a serialized field's Rust identifier is that name: it
/// resolves Rust-first to that field, so it is listed plainly (R51-SM5-L1).
/// Only the listing; validation uses [`super::extract_source_field_names`].
pub(super) fn listed_source_field_names(parsed_struct: &syn::ItemStruct) -> HashSet<String> {
    let serialized: Vec<SourceField> = source_fields(parsed_struct)
        .into_iter()
        .filter(|field| field.serialized)
        .into_list();
    serialized
        .iter()
        .flat_map(|field| {
            // A `#[cfg]` twin shares the Rust ident, so its JSON name is no
            // other field's spelling (R34-SM5-1).
            let others: Vec<&SourceField> = serialized
                .iter()
                .filter(|other| other.index != field.index && other.rust != field.rust)
                .collect();
            // `field_selection::select` drops the `r#` of a name before it
            // compares Rust identifiers (R54-SM5-L1), so the same spelling is
            // compared here: a JSON name `r#type` is the identifier `type`.
            let as_rust = field.json.strip_prefix("r#").unwrap_or(&field.json);
            let json = others
                .iter()
                .find(|other| other.rust == as_rust)
                .map(|shadow| {
                    format!(
                        "{} (JSON name of `{}`, shadowed by field `{}`)",
                        field.json, field.rust, shadow.rust
                    )
                })
                .or_else(|| {
                    // A name a serialized field's Rust identifier holds (the
                    // field itself, or another) resolves to that field first.
                    let rust_held = serialized.iter().any(|other| other.rust == as_rust);
                    (!rust_held)
                        .then(|| others.iter().find(|other| other.json == field.json))
                        .flatten()
                        .map(|twin| {
                            format!(
                                "{} (JSON name of `{}`, also of `{}`: ambiguous)",
                                field.json, field.rust, twin.rust
                            )
                        })
                })
                .unwrap_or_else(|| field.json.clone());
            [field.rust.clone(), json]
        })
        .collect()
}
