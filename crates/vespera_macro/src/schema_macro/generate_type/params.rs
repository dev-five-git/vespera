//! The `schema_type!` parameters checked against the source struct before
//! any field is emitted: every field a parameter names must exist, and a
//! field `omit` / `pick` leaves out cannot be renamed, wrapped or adapted.

use std::collections::HashSet;

use super::super::input::{PartialMode, SchemaTypeInput};
use super::super::validation::{
    SpannedSource, resolve_filter_names, validate_add_field_idents, validate_included,
    validate_partial_fields, validate_relation_adapters, validate_rename_fields,
};

/// Validates the field names of every parameter of `input` against `source`
/// (`source_field_names`: its fields) and returns the `(pick, omit)` sets.
pub(super) fn validate(
    input: &SchemaTypeInput,
    source: &syn::ItemStruct,
    source_field_names: &HashSet<String>,
    source_type_name: &str,
    at: &SpannedSource<'_>,
) -> syn::Result<(HashSet<String>, HashSet<String>)> {
    // `pick` / `omit` names resolve as in `schema!` (Rust identifier first).
    let pick_set = resolve_filter_names("pick", input.pick.as_ref(), source, source_type_name, at)?;
    let omit_set = resolve_filter_names("omit", input.omit.as_ref(), source, source_type_name, at)?;
    validate_rename_fields(
        input.rename.as_ref(),
        source_field_names,
        at,
        source_type_name,
    )?;
    validate_relation_adapters(
        &input.relation_adapters,
        source_field_names,
        at,
        source_type_name,
    )?;
    // `add` field names also become struct identifiers via `syn::Ident::new`
    // downstream, so reject a non-identifier / keyword name here as a spanned
    // error instead of panicking the proc-macro during expansion.
    validate_add_field_idents(input.add.as_ref(), at)?;
    let partial_fields = match &input.partial {
        Some(PartialMode::Fields(fields)) => Some(fields),
        _ => None,
    };
    validate_partial_fields(partial_fields, source_field_names, at, source_type_name)?;

    // A parameter naming a field `omit` / `pick` leaves out is an error.
    validate_included(
        "rename",
        input.rename.iter().flatten().map(|(from, _)| from.as_str()),
        &omit_set,
        &pick_set,
        at,
    )?;
    validate_included(
        "partial",
        partial_fields.into_iter().flatten().map(String::as_str),
        &omit_set,
        &pick_set,
        at,
    )?;
    validate_included(
        "relation_adapters",
        input
            .relation_adapters
            .iter()
            .map(|(field, _)| field.as_str()),
        &omit_set,
        &pick_set,
        at,
    )?;
    Ok((pick_set, omit_set))
}
