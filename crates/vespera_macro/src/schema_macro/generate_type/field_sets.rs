//! The per-field name sets `generate_type` derives from the source struct
//! before it emits anything.

use std::collections::HashSet;

use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::cfg_eval::compiled_out;
use crate::schema_macro::transformation::should_wrap_in_option;
use crate::schema_macro::type_utils::{is_option_type, is_seaorm_relation_type};

/// A SeaORM relation the build keeps: a `#[cfg]`-removed one is never read,
/// so it is no relation (no load, no `From` left out, no `partial` wrap).
pub(super) fn is_live_relation(field: &syn::Field) -> bool {
    is_seaorm_relation_type(&field.ty) && !compiled_out(&field.attrs)
}

/// The names more than one source field carries (`#[cfg]` twins): their
/// generated helpers are named by field index, the names would collide
/// otherwise.
pub(super) fn twin_names(fields: &syn::Fields) -> HashSet<String> {
    let mut seen = HashSet::new();
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref())
        .map(|ident| strip_raw_prefix_owned(ident.to_string()))
        .filter(|name| !seen.insert(name.clone()))
        .collect()
}

/// The source fields `partial` wraps in `Option` (a wrapped field's garde
/// `matches(other)` then compares two `Option`s).
pub(super) fn wrapped_fields(
    fields: &syn::Fields,
    partial_all: bool,
    partial_set: &HashSet<String>,
) -> HashSet<String> {
    fields
        .iter()
        .filter_map(|field| field.ident.as_ref().map(|ident| (field, ident)))
        .map(|(field, ident)| (field, strip_raw_prefix_owned(ident.to_string())))
        .filter(|(field, name)| {
            let (option, relation) = (is_option_type(&field.ty), is_live_relation(field));
            should_wrap_in_option(name, partial_all, partial_set, option, relation)
        })
        .map(|(_, name)| name)
        .collect()
}
