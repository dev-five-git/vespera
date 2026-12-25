//! Leaf schemas whose serde wire shape depends on how the type is spelled:
//! the `time` crate's date / time values, `rust_decimal::Decimal`, `Duration`
//! and chrono's `Duration` / `TimeDelta`. Sidecar of `conversion`.

use crate::gather::Gather as _;
use crate::parser::schema::ident_text::{ident_is, ident_text};
use vespera_core::schema::{AdditionalProperties, Schema, SchemaRef, SchemaType};

use crate::parser::schema::request_view;

use super::string_with_format;

/// Description of a `time` crate value (see [`time_crate_schema`]).
pub(super) const TIME_CRATE_DESCRIPTION: &str = "Serialized by the `time` crate: a string in \
its own format (not RFC 3339) with its `serde-human-readable` feature, an array of \
numbers otherwise.";

/// Description of a bare `Duration` (see [`duration_schema`]).
const AMBIGUOUS_DURATION_DESCRIPTION: &str = "A `Duration` whose crate is not \
spelled out: `std::time::Duration` is `{\"secs\", \"nanos\"}`, `time::Duration` a \
string or an array. Write the full path or add `#[schema(value_type = T)]`.";

/// A `time` crate date / time value: a plain string (no RFC 3339 `format`).
pub(super) fn time_crate_schema() -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        description: Some(TIME_CRATE_DESCRIPTION.to_string()),
        ..Schema::string()
    }))
}

/// `time::<..>::Ident` — a path rooted at the `time` crate.
pub(super) fn is_time_crate_path(path: &syn::Path) -> bool {
    path.segments.len() > 1 && ident_is(&path.segments[0].ident, "time")
}

/// `rust_decimal::Decimal`: a `decimal` string (rust_decimal's default
/// features; its `serde-float` feature writes a JSON number instead). In the
/// request view also a JSON number (see the `"Decimal"` arm of the primitive match).
pub(super) fn decimal_schema() -> SchemaRef {
    let string = string_with_format("decimal");
    if !request_view::in_request_view() {
        return string;
    }
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![string, SchemaRef::Inline(Box::new(Schema::number()))]),
        ..Schema::default()
    }))
}

/// `std::time::Duration` / `core::time::Duration`.
pub fn is_std_duration_path(path: &syn::Path) -> bool {
    let segments = &path.segments;
    segments.len() == 3
        && matches!(ident_text(&segments[0].ident).as_str(), "std" | "core")
        && ident_is(&segments[1].ident, "time")
        && ident_is(&segments[2].ident, "Duration")
}

/// Schema of a `Duration`, chosen from how its path is spelled.
///
/// - `std::time::Duration` / `core::time::Duration`: serde's std impl writes
///   `{"secs": u64, "nanos": u32}` (nanos < 1e9) and rejects unknown keys;
///   it also READS a `[secs, nanos]` array, and any `nanos` (it normalises
///   them), so the request view is `anyOf: [<object>, <array>]`.
/// - a bare `Duration` may be std's or `time`'s (`use time::Duration`), which
///   serialize differently, so it is any value (`{}`) with a description.
/// - any other qualified `Duration` (`time::Duration`, `…::Duration`, …)
///   has no single wire shape (the `time` crate emits a `"secs.nanos"` string
///   or a `[secs, nanos]` tuple depending on its features), so it is
///   documented as any value (`{}`). Annotate the field with `#[schema(...)]`
///   / a newtype to document the exact shape.
/// - chrono's `Duration` / `TimeDelta` (see [`is_chrono_time_delta_path`]):
///   the tuple of [`chrono_time_delta_schema`].
pub(super) fn duration_schema(path: &syn::Path) -> SchemaRef {
    if path.segments.len() == 1 {
        return SchemaRef::Inline(Box::new(Schema {
            description: Some(AMBIGUOUS_DURATION_DESCRIPTION.to_string()),
            ..Schema::default()
        }));
    }
    if is_chrono_time_delta_path(path) {
        return chrono_time_delta_schema();
    }
    if !is_std_duration_path(path) {
        return SchemaRef::Inline(Box::default());
    }
    let request = request_view::in_request_view();
    let secs = || {
        SchemaRef::Inline(Box::new(Schema {
            format: Some("uint64".to_string()),
            minimum: Some(0.0),
            ..Schema::integer()
        }))
    };
    let nanos = || {
        SchemaRef::Inline(Box::new(Schema {
            format: Some("uint32".to_string()),
            minimum: Some(0.0),
            maximum: Some(if request {
                f64::from(u32::MAX)
            } else {
                999_999_999.0
            }),
            ..Schema::integer()
        }))
    };
    let object = Schema {
        properties: Some(
            [("secs", secs()), ("nanos", nanos())]
                .map(|(name, schema)| (name.to_string(), schema))
                .into_iter()
                .into_map(),
        ),
        required: Some(vec!["secs".to_string(), "nanos".to_string()]),
        additional_properties: Some(AdditionalProperties::Bool(false)),
        ..Schema::object()
    };
    if !request {
        return SchemaRef::Inline(Box::new(object));
    }
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![
            SchemaRef::Inline(Box::new(object)),
            SchemaRef::Inline(Box::new(Schema {
                prefix_items: Some(vec![secs(), nanos()]),
                min_items: Some(2),
                max_items: Some(2),
                ..Schema::new(SchemaType::Array)
            })),
        ]),
        ..Schema::default()
    }))
}

/// `chrono::Duration` / `chrono::TimeDelta` spelled through the `chrono`
/// crate (`chrono::TimeDelta`, `chrono::time_delta::TimeDelta`), or through
/// vespera's re-export of it (`vespera::chrono::TimeDelta`, R84-MR4-M1). A
/// bare `TimeDelta` may be any type of that name, so it is not one, and
/// `vespera_like::chrono::TimeDelta` names a foreign module, not chrono.
pub fn is_chrono_time_delta_path(path: &syn::Path) -> bool {
    let names: Vec<String> = path
        .segments
        .iter()
        .map(|segment| ident_text(&segment.ident))
        .into_list();
    let rooted = match names.as_slice() {
        [vespera, rest @ ..] if vespera == "vespera" => rest,
        all => all,
    };
    matches!(rooted, [chrono, .., last]
        if chrono == "chrono" && (last == "Duration" || last == "TimeDelta"))
}

/// chrono 0.4's `TimeDelta` serde impl writes the tuple `(secs, nanos)` with
/// `secs: i64` and `0 <= nanos < 1e9` (`nanos: i32`), and reads the same tuple
/// back, in both views.
pub(super) fn chrono_time_delta_schema() -> SchemaRef {
    let secs = Schema {
        format: Some("int64".to_string()),
        ..Schema::integer()
    };
    let nanos = Schema {
        format: Some("int32".to_string()),
        minimum: Some(0.0),
        maximum: Some(999_999_999.0),
        ..Schema::integer()
    };
    SchemaRef::Inline(Box::new(Schema {
        prefix_items: Some(vec![
            SchemaRef::Inline(Box::new(secs)),
            SchemaRef::Inline(Box::new(nanos)),
        ]),
        min_items: Some(2),
        max_items: Some(2),
        ..Schema::new(SchemaType::Array)
    }))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn path(src: &str) -> syn::Path {
        syn::parse_str(src).expect("valid path")
    }

    #[rstest]
    #[case::chrono_duration("chrono::Duration", true)]
    #[case::chrono_time_delta("chrono::TimeDelta", true)]
    #[case::chrono_nested("chrono::time_delta::TimeDelta", true)]
    #[case::leading_colon_chrono("::chrono::TimeDelta", true)]
    #[case::vespera_chrono("vespera::chrono::TimeDelta", true)]
    #[case::vespera_chrono_duration("vespera::chrono::Duration", true)]
    #[case::vespera_chrono_nested("vespera::chrono::time_delta::TimeDelta", true)]
    #[case::leading_colon_vespera_chrono("::vespera::chrono::TimeDelta", true)]
    #[case::raw_vespera_chrono("r#vespera::r#chrono::TimeDelta", true)]
    #[case::vespera_root_only("vespera::TimeDelta", false)]
    #[case::vespera_chrono_module_alone("vespera::chrono", false)]
    #[case::foreign_chrono_root("vespera_like::chrono::TimeDelta", false)]
    #[case::api_chrono_root("api::chrono::TimeDelta", false)]
    #[case::bare_time_delta("TimeDelta", false)]
    #[case::user_time_delta("crate::TimeDelta", false)]
    #[case::time_crate_duration("time::Duration", false)]
    #[case::std_duration("std::time::Duration", false)]
    fn only_chrono_spellings_are_chrono_time_deltas(#[case] src: &str, #[case] chrono: bool) {
        assert_eq!(is_chrono_time_delta_path(&path(src)), chrono, "{src}");
    }

    #[test]
    fn chrono_duration_is_the_secs_nanos_tuple() {
        let schema = serde_json::to_value(duration_schema(&path("chrono::Duration"))).unwrap();
        assert_eq!(schema["type"], "array", "{schema}");
        assert_eq!(schema["prefixItems"][0]["format"], "int64", "{schema}");
        assert_eq!(schema["prefixItems"][1]["format"], "int32", "{schema}");
        assert_eq!(schema["prefixItems"][1]["maximum"], 999_999_999, "{schema}");
        assert_eq!(schema["minItems"], 2, "{schema}");
        assert_eq!(schema["maxItems"], 2, "{schema}");
    }

    #[test]
    fn time_crate_duration_stays_any_value() {
        let schema = serde_json::to_value(duration_schema(&path("time::Duration"))).unwrap();
        assert_eq!(schema, serde_json::json!({}), "{schema}");
    }
}
