mod extractor_validation;
mod extractors;
mod is_keyword_type;
mod operation;
mod parameters;
mod path;
mod request_body;
mod response;
mod result_alias;
pub mod schema;
mod type_groups;
pub use extractor_validation::validate_schema_backed_extractors_with_cache;
pub use extractors::request_extractor;
#[cfg(feature = "validation")]
pub use extractors::validated_payload_type;
pub use operation::{
    OperationRouteConfig, build_operation_from_function, check_declared_success_status,
};
pub use path::{extract_path_parameters, normalize_route_path, openapi_path_template};
#[allow(
    unused_imports,
    reason = "the pre-check of the `#[route]` caller (route_impl)"
)]
pub use result_alias::return_type_may_name_alias;
pub use result_alias::{expand_return_type_alias, needs_alias_expansion, with_parse_memo};
pub use schema::{
    SerdeSide, extract_default, extract_deny_unknown_fields, extract_field_rename_for,
    extract_rename_all, extract_rename_all_for, extract_skip, parse_enum_to_schema,
    parse_struct_to_schema, rename_field, strip_raw_prefix_owned, validate_enum_for_schema,
};

/// The text of `ident` without its `r#` prefix, read with ONE `to_string`:
/// under a real compiler every `Ident == "X"` comparison and every `unraw()`
/// crosses the proc-macro bridge and allocates, so `ident.unraw() == "X"` costs
/// two round trips.
pub fn ident_text(ident: &proc_macro2::Ident) -> String {
    let mut text = ident.to_string();
    if text.starts_with("r#") {
        text.drain(..2);
    }
    text
}

/// Whether `ident`, without its `r#` prefix, is `name` (`ident.unraw() ==
/// name` with one `to_string`, see [`ident_text`]).
pub fn ident_is(ident: &proc_macro2::Ident, name: &str) -> bool {
    let text = ident.to_string();
    text.strip_prefix("r#").unwrap_or(&text) == name
}

#[cfg(test)]
mod tests_raw_sweep;
