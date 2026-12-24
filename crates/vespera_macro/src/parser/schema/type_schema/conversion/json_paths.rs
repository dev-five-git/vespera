//! Which type paths name the JSON value types (`serde_json::Value`, SeaORM's
//! `Json` / `JsonValue`, `serde_json::Map`). Sidecar of `conversion`.

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet},
    hash::Hash,
};

use syn::Type;
use vespera_core::schema::AdditionalProperties;

use super::parse_type_to_schema_ref;
use crate::parser::schema::ident_text::{ident_is, ident_text};
use crate::schema_macro::is_crate_local_root;

/// Whether a `krate` segment qualifies `path` (one before its last segment). A
/// `crate` / `self` / `super` root names a module of the call-site crate, so
/// `crate::serde_json::Map` is the user's own type, never serde_json's
/// (R62-MR4-L1; `schema_assertions/map_leaf.rs` classifies it the same way).
/// The same holds for `crate::sea_orm::Json` (R79-P4-L1).
fn through_crate(path: &syn::Path, krate: &str) -> bool {
    let crate_rooted = path
        .segments
        .first()
        .is_some_and(|root| is_crate_local_root(&root.ident.to_string()));
    !crate_rooted
        && path
            .segments
            .iter()
            .rev()
            .skip(1)
            .any(|segment| ident_is(&segment.ident, krate))
}

fn through_serde_json(path: &syn::Path) -> bool {
    through_crate(path, "serde_json")
}

fn through_sea_orm(path: &syn::Path) -> bool {
    through_crate(path, "sea_orm")
}

/// `Map` through a `serde_json` segment anywhere before it (`serde_json::Map`,
/// `vespera::serde_json::Map`, `::serde_json::Map`, and the `serde_json::map::Map`
/// module path; a `crate` / `self` / `super` root does not count): the object
/// type, whose members are the value type `V` of `Map<String, V>`. A bare `Map`
/// (the `use serde_json::Map;` spelling) is the same object type unless it names
/// a known component schema, as the bare `Value` of [`is_json_value_path`]
/// does. Here a bare `Map` is not checked for its import: the derive's `Schema`
/// assertion rejects an unimported `Map` before the conversion sees it
/// (`schema_assertions/map_leaf.rs`).
///
/// The bare `Map` that reaches here is decided by the crate-wide component set:
/// a derive whose own module binds serde_json's `Map` (an explicit import, or a
/// serde_json glob that no item or explicit import of the module shadows, which
/// rustc gives precedence over the glob) already stored that field as
/// `vespera::serde_json::Map` (`map_leaf::resolve_file_aliases`), and `schema!`
/// reads that stored text. This rule serves only text that carries no such
/// pre-resolution: a `schema_type!` path, or a bare `Map` the derive's module
/// does not import from serde_json.
pub(super) fn is_serde_json_map_path(
    path: &syn::Path,
    last_ident: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
) -> bool {
    if last_ident != "Map" {
        return false;
    }
    if path.segments.len() == 1 {
        return !known_schemas.contains("Map");
    }
    through_serde_json(path)
}

/// `serde_json::Value` under any of its names:
///
/// - `Value` through a `serde_json` segment (`serde_json::Value`,
///   `vespera::serde_json::Value`; not `crate::serde_json::Value`);
/// - SeaORM's aliases `Json` (`sea_orm::prelude::Json`) and `JsonValue`
///   (`sea_orm::JsonValue`), qualified or not — but only WITHOUT generic
///   arguments: `Json<T>` is axum's body wrapper, not a JSON value;
/// - a `Value` / `Json` / `JsonValue` that is not a known component schema
///   (a user `#[derive(Schema)] struct Json` keeps its `$ref`, also as
///   `crate::models::Json`) unless the path names `serde_json` / `sea_orm`.
pub(super) fn is_json_value_path(
    path: &syn::Path,
    last: &syn::PathSegment,
    last_ident: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
) -> bool {
    let alias = last_ident == "Json" || last_ident == "JsonValue";
    if !(alias || last_ident == "Value") || !last.arguments.is_none() {
        return false;
    }
    let qualified = through_serde_json(path) || (alias && through_sea_orm(path));
    qualified
        || ((alias || path.segments.len() == 1)
            && !super::documented_ident(path, known_schemas.contains(last_ident), known_schemas))
}

/// Whether `path` names `serde_json::Value` (or SeaORM's `Json` / `JsonValue`)
/// through an external crate: `serde_json::Value`, `vespera::serde_json::Value`,
/// `sea_orm::prelude::Json`. A bare `Value` or `Json` (`crate::models::Json`
/// included) is a local item unless proven otherwise, so it is not. serde reads
/// the value through `deserialize_any`, which borrows every buffered key: a
/// flattened `Value` leaves its keys for the outer `deny_unknown_fields`.
pub(in crate::parser::schema) fn is_external_json_value(path: &syn::Path) -> bool {
    path.segments.last().is_some_and(|last| {
        let ident = ident_text(&last.ident);
        let alias = ident == "Json" || ident == "JsonValue";
        (alias || ident == "Value")
            && last.arguments.is_none()
            && (through_serde_json(path) || (alias && through_sea_orm(path)))
    })
}

/// The `additionalProperties` of a `serde_json::Map<String, V>`: `V`'s schema,
/// or `true` (any member) when `V` is `serde_json::Value` or no value type is
/// written.
pub(super) fn serde_json_map_members(
    arguments: &syn::PathArguments,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> AdditionalProperties {
    let syn::PathArguments::AngleBracketed(args) = arguments else {
        return AdditionalProperties::Bool(true);
    };
    let value = args
        .args
        .iter()
        .filter_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .nth(1);
    match value {
        Some(ty) if !is_json_value_type(ty, known_schemas) => AdditionalProperties::Schema(
            parse_type_to_schema_ref(ty, known_schemas, struct_definitions),
        ),
        _ => AdditionalProperties::Bool(true),
    }
}

/// Whether `ty` (written through any groups) names `serde_json::Value`.
fn is_json_value_type(ty: &Type, known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>) -> bool {
    match crate::parser::type_groups::strip_type_groups(ty) {
        Type::Path(type_path) => type_path.path.segments.last().is_some_and(|last| {
            is_json_value_path(
                &type_path.path,
                last,
                &ident_text(&last.ident),
                known_schemas,
            )
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::is_external_json_value;

    /// R79-P4-L1: a `crate` / `self` / `super` root names the call-site crate,
    /// so `crate::sea_orm::Json` is the user's own type, not SeaORM's.
    #[rstest]
    #[case::sea_orm_prelude_json("sea_orm::prelude::Json", true)]
    #[case::sea_orm_json_value("sea_orm::JsonValue", true)]
    #[case::crate_rooted_sea_orm_json("crate::sea_orm::Json", false)]
    #[case::self_rooted_sea_orm_json_value("self::sea_orm::JsonValue", false)]
    #[case::serde_json_value("serde_json::Value", true)]
    #[case::crate_rooted_serde_json_value("crate::serde_json::Value", false)]
    fn external_json_value_paths(#[case] path: &str, #[case] expected: bool) {
        let path: syn::Path = syn::parse_str(path).unwrap();
        assert_eq!(is_external_json_value(&path), expected);
    }
}
