//! The default value a `#[serde(default)]` field of a type gets without an
//! explicit `default = "fn"` ([`get_type_default`]): the zero of a primitive or
//! ecosystem type, decided by how the type path resolves in its module.

use syn::Type;

use super::{
    first_generic_type_arg, is_prelude_name, is_primitive_or_known_type, last_path_segment,
};

/// Names whose default below is the value of an ecosystem type (SeaORM /
/// chrono / rust_decimal / uuid), which a crate may also define itself.
const ECOSYSTEM_DEFAULT_NAMES: &[&str] = &[
    "Decimal",
    "Uuid",
    "Date",
    "Time",
    "DateTime",
    "DateTimeUtc",
    "DateTimeWithTimeZone",
    "NaiveDate",
    "NaiveTime",
    "NaiveDateTime",
];

/// The path `segments`, written in the module `source_module`, resolves to
/// once crate-internal re-export chains and module-local `type` aliases are
/// followed, with the last segment of the type it names: the written one, or
/// the final alias target's (`pub type Stamp = chrono::DateTime<Utc>;` keeps
/// its zone argument, R64-SM4-1). `None` when the module scope cannot name it
/// (prelude / unknown).
fn resolved_path(
    segments: &[String],
    source_module: &[String],
    written: &syn::PathSegment,
) -> Option<(Vec<String>, syn::PathSegment)> {
    use crate::schema_macro::module_scope::{Resolved, resolve_name};
    let mut path = match resolve_name(segments, source_module) {
        Resolved::Path(path) => path,
        Resolved::Unknown => return None,
    };
    let mut segment = written.clone();
    // A crate-internal re-export (`pub use rust_decimal::Decimal;` in
    // `crate::types`, reached through `use crate::types::Decimal;`) names the
    // external root one module further in, and a module-local `type` alias
    // (`pub type UserId = uuid::Uuid;`) names its target: follow both, one
    // step at a time (R34-SM4-L2, R63-SM4-L2).
    for _ in 0..8 {
        // A local item resolves to itself, so an unchanged re-export step
        // falls through to the alias step. A re-export keeps the segment; an
        // alias step takes the target's.
        let next = reexport_target(&path)
            .filter(|next| *next != path)
            .map(|next| (next, None))
            .or_else(|| alias_target(&path).map(|(next, target)| (next, Some(target))));
        match next {
            Some((next, target)) if next != path => {
                path = next;
                segment = target.unwrap_or(segment);
            }
            _ => break,
        }
    }
    Some((path, segment))
}

/// The path a crate-internal re-export of `path` names, when the module of
/// `path` re-exports it.
fn reexport_target(path: &[String]) -> Option<Vec<String>> {
    use crate::schema_macro::module_scope::{Resolved, resolve_name};
    let (name, module) = path
        .split_last()
        .filter(|(_, module)| module.first().map(String::as_str) == Some("crate"))?;
    match resolve_name(std::slice::from_ref(name), module) {
        Resolved::Path(next) => Some(next),
        Resolved::Unknown => None,
    }
}

/// The path a module-local `type Alias = a::b::Target;` names, the target
/// resolved in the module the alias is written in. A target the module scope
/// cannot name (an external crate's path such as `uuid::Uuid`) is kept as
/// written. The second element is the target's last segment, generic
/// arguments included.
fn alias_target(path: &[String]) -> Option<(Vec<String>, syn::PathSegment)> {
    use crate::schema_macro::module_scope::{Resolved, module_items, resolve_name};
    let (name, module) = path.split_last()?;
    let (target, segment) = module_items(module)?.iter().find_map(|item| match item {
        syn::Item::Type(alias)
            if alias.ident == name.as_str()
                && !crate::schema_macro::cfg_eval::compiled_out(&alias.attrs) =>
        {
            let syn::Type::Path(target) = alias.ty.as_ref() else {
                return None;
            };
            let names = target
                .path
                .segments
                .iter()
                .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
                .collect::<Vec<String>>();
            Some((names, target.path.segments.last()?.clone()))
        }
        _ => None,
    })?;
    match resolve_name(&target, module) {
        Resolved::Path(next) => Some((next, segment)),
        Resolved::Unknown => Some((target, segment)),
    }
}

/// The segments of a resolved `path`, without a leading `::` (`use
/// ::rust_decimal::Decimal;` leaves an empty first segment: only that one is
/// skipped, R45-SM4-L1).
fn path_segments(path: &[String]) -> Vec<&str> {
    let segments: Vec<&str> = path.iter().map(String::as_str).collect();
    match segments.first() {
        Some(&"") => segments[1..].to_vec(),
        _ => segments,
    }
}

/// Whether a resolved `path` is an ecosystem crate's item.
fn is_ecosystem_path(path: &[String]) -> bool {
    // `vespera` re-exports chrono (`vespera::chrono`, R42-SM4-L1); its other
    // items are not ecosystem types.
    matches!(
        path_segments(path).as_slice(),
        ["sea_orm" | "chrono" | "rust_decimal" | "uuid" | "time", ..] | ["vespera", "chrono", ..]
    )
}

/// Whether a resolved `path` is a std / core / alloc item, or a primitive or
/// prelude name the scope reached with no module (`pub type Count = u32;`,
/// R65-SM4-B4-1). The ecosystem names of [`ECOSYSTEM_DEFAULT_NAMES`] are not
/// taken as std when they come bare: an unresolved `Date` is still unknown.
fn is_std_path(path: &[String]) -> bool {
    match path_segments(path).as_slice() {
        ["std" | "core" | "alloc", ..] => true,
        [only] => {
            !ECOSYSTEM_DEFAULT_NAMES.contains(only)
                && (is_prelude_name(only) || is_primitive_or_known_type(only))
        }
        _ => false,
    }
}

/// Get type-specific default value for simple #[serde(default)].
///
/// `source_module` is the absolute module (`crate::..`) the field's type is
/// written in; it resolves an ecosystem-looking name (`Decimal`, `Date`) and an
/// alias of one (`use uuid::Uuid as Id;`). Empty when unknown.
pub fn get_type_default(ty: &Type, source_module: &[String]) -> Option<serde_json::Value> {
    match ty {
        Type::Path(type_path) => type_path.path.segments.last().and_then(|segment| {
            let written = segment.ident.to_string();
            // Unraw, as the scope lookup keys are (`r#type::Decimal`).
            let segments: Vec<String> = type_path
                .path
                .segments
                .iter()
                .map(|segment| crate::parser::strip_raw_prefix_owned(segment.ident.to_string()))
                .collect();
            // The name is the one the path resolves to, not the written one: an
            // ecosystem type under an alias is that type (`use chrono::NaiveDate
            // as Time;` is `NaiveDate`). A crate-local type of an ecosystem name
            // (`struct Decimal(i64)`) has no ecosystem default; an unresolved
            // name is taken as written, as before (R63-SM4-L1).
            // The segment is the resolved type's, so its generic arguments (the
            // zone of `DateTime`) are the followed alias target's.
            let (name, resolved) = match resolved_path(&segments, source_module, segment) {
                // A crate-rooted path names the crate's own type, whatever its
                // name: `use crate::types::Vec;` is not std's `Vec` (R79-SM4-L1).
                Some((path, _)) if path.first().is_some_and(|root| root == "crate") => return None,
                // A one-segment path is an alias target no scope names (an external
                // glob's `Uuid`): that target is the type, not the written alias
                // (R66-SM4-L1).
                Some((path, resolved))
                    if is_ecosystem_path(&path) || is_std_path(&path) || path.len() == 1 =>
                {
                    (path.last().cloned().unwrap_or(written), resolved)
                }
                Some(_) if ECOSYSTEM_DEFAULT_NAMES.contains(&written.as_str()) => return None,
                _ => (written, segment.clone()),
            };
            match name.as_str() {
                "String" => Some(serde_json::Value::String(String::new())),
                "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
                | "u128" | "usize" => Some(serde_json::Value::Number(serde_json::Number::from(0))),
                "Vec" | "VecDeque" | "HashSet" | "BTreeSet" => {
                    Some(serde_json::Value::Array(Vec::new()))
                }
                "HashMap" | "BTreeMap" => Some(serde_json::Value::Object(serde_json::Map::new())),
                // `rust_decimal` serializes as a string.
                "Decimal" => Some(serde_json::Value::String("0".to_string())),
                "f32" | "f64" => Some(serde_json::Value::Number(
                    serde_json::Number::from_f64(0.0)
                        .unwrap_or_else(|| serde_json::Number::from(0)),
                )),
                "bool" => Some(serde_json::Value::Bool(false)),
                "Option" => Some(serde_json::Value::Null),
                "Uuid" => Some(serde_json::Value::String(
                    "00000000-0000-0000-0000-000000000000".to_string(),
                )),
                // chrono's epoch as each zone serializes it (`Local` depends
                // on the machine: no documented value).
                "DateTimeUtc" => Some(serde_json::Value::String(
                    "1970-01-01T00:00:00Z".to_string(),
                )),
                "DateTimeWithTimeZone" => Some(serde_json::Value::String(
                    "1970-01-01T00:00:00+00:00".to_string(),
                )),
                "DateTime" => match first_generic_type_arg(&resolved)
                    .and_then(last_path_segment)
                    .map(|zone| zone.ident.to_string())
                    .as_deref()
                {
                    Some("Utc") => Some(serde_json::Value::String(
                        "1970-01-01T00:00:00Z".to_string(),
                    )),
                    Some("FixedOffset") => Some(serde_json::Value::String(
                        "1970-01-01T00:00:00+00:00".to_string(),
                    )),
                    // The bare name is SeaORM's `NaiveDateTime` alias.
                    None if resolved.arguments.is_none() => {
                        Some(serde_json::Value::String("1970-01-01T00:00:00".to_string()))
                    }
                    _ => None,
                },
                "NaiveDateTime" => {
                    Some(serde_json::Value::String("1970-01-01T00:00:00".to_string()))
                }
                // `Date` is SeaORM's `NaiveDate` alias.
                "NaiveDate" | "Date" => Some(serde_json::Value::String("1970-01-01".to_string())),
                "NaiveTime" | "Time" => Some(serde_json::Value::String("00:00:00".to_string())),
                _ => None,
            }
        }),
        _ => None,
    }
}
