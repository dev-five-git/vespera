//! Schemas for members whose serde wire shape is NOT their Rust type's.
//!
//! - `#[schema(value_type = T)]` (field or container) documents `T` instead.
//! - Container `#[serde(into = "T")]` serializes as `T` (the response view),
//!   `#[serde(from = "T")]` / `try_from` deserializes from `T` (the request
//!   view, see [`super::request_view`]); an explicit container
//!   `#[schema(value_type = ..)]` wins over both.
//! - A field whose serde `with` / `serialize_with` / `deserialize_with` runs a
//!   custom codec is documented on each side the codec applies to (see
//!   [`codec_wire`]), in this order:
//!   1. a well-known codec module from [`CODEC_TABLE`] (chrono, time,
//!      humantime, serde_with, serde_bytes) documents the shape it writes;
//!   2. a string type (`String`, `&str`, `Cow<str>`, `Box<str>`, `Arc<str>`,
//!      or an `Option` of one) is documented as a string, which assumes the
//!      codec keeps the string a string (trimming, lower-casing, empty as
//!      `None`);
//!   3. anything else is a compile error (see [`unknown_codec_error`]): its
//!      wire shape is unknown, so the field needs `#[schema(value_type = ..)]`.
//!      This holds on the deserialize side too: a `deserialize_with` helper that
//!      is not a string (for example one reading `Option<Option<T>>`, the
//!      "absent vs null" pattern) no longer compiles without `value_type`. This
//!      is intended (a 0.x minor change); the migration is the `value_type`
//!      override.
//!
//! `value_type` always wins and `#[schema(any)]` documents any JSON value.
//! A codec on one side only changes only that side's view.

use crate::gather::Gather as _;
use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet},
    hash::Hash,
};
use syn::ext::IdentExt;

use quote::ToTokens;
use vespera_core::schema::{Schema, SchemaRef};

use super::{
    schema_attrs::{SchemaConstraints, extract_schema_constraints},
    serde_attrs::{
        FieldCodec, SerdeKeys, SerdeSide, extract_codec_module, extract_container_conversion,
        extract_field_codec, extract_serde_skip_flags,
    },
    type_schema::parse_type_to_schema_ref,
};

/// Description of a field whose custom serde function hides its wire shape.
pub const CUSTOM_CODEC_DESCRIPTION: &str = "Converted by a custom serde function \
(`with` / `serialize_with` / `deserialize_with`); its wire shape is not known. \
Add `#[schema(value_type = T)]` to document it.";

/// Well-known codec modules (the path a `with` names, or a `serialize_with` /
/// `deserialize_with` path minus its final fn segment) and the Rust type
/// naming the shape they write / read. Matched on the full path (a `vespera::`
/// re-export prefix aside, see [`table_wire`]).
///
/// Each `_option` variant also accepts `null`. `serde_bytes` writes a byte
/// buffer as an array of integers `0..=255`, which is what `serde_json` emits.
///
/// Known limit: the table cannot see what a name resolves to. A BARE
/// single-segment entry (`serde_bytes`, `humantime_serde`) is trusted as the
/// external crate, so a crate-local module imported under the same bare name
/// (`use codecs::serde_bytes;`) is documented with the table's shape even
/// when the codec is different. Spell a crate-local codec with its path
/// (`crate::codecs::serde_bytes`, which no entry matches) or document it with
/// `#[schema(value_type = ..)]`. The bare names keep the table's shape: no
/// behaviour change.
pub const CODEC_TABLE: &[(&str, &str)] = &[
    ("chrono::serde::ts_seconds", "i64"),
    ("chrono::serde::ts_seconds_option", "Option<i64>"),
    ("chrono::serde::ts_milliseconds", "i64"),
    ("chrono::serde::ts_milliseconds_option", "Option<i64>"),
    ("chrono::serde::ts_microseconds", "i64"),
    ("chrono::serde::ts_microseconds_option", "Option<i64>"),
    ("chrono::serde::ts_nanoseconds", "i64"),
    ("chrono::serde::ts_nanoseconds_option", "Option<i64>"),
    ("time::serde::rfc3339", "chrono::DateTime<chrono::Utc>"),
    (
        "time::serde::rfc3339::option",
        "Option<chrono::DateTime<chrono::Utc>>",
    ),
    // `iso8601` writes a six-digit signed year (`+002024-01-01T00:00:00...`),
    // which is not RFC 3339, so it is a plain string (no `date-time` format).
    ("time::serde::iso8601", "String"),
    ("time::serde::iso8601::option", "Option<String>"),
    ("time::serde::timestamp", "i64"),
    ("time::serde::timestamp::option", "Option<i64>"),
    ("humantime_serde", "String"),
    ("humantime_serde::option", "Option<String>"),
    ("serde_with::rust::display_fromstr", "String"),
    ("serde_bytes", "Vec<u8>"),
];

/// The table entry for a codec module path. The whole path must name the
/// entry, except for the `vespera::` prefix: `vespera` re-exports `chrono`, so
/// `vespera::chrono::serde::ts_seconds` is `chrono::serde::ts_seconds`. The
/// prefix is stripped for every entry, but only `chrono` (among the table's
/// crates) is re-exported: a `vespera::time::...` or `vespera::serde_bytes`
/// spelling does not compile in user code, so its output is never seen. A
/// longer path that only ends in an entry (a crate-local
/// `crate::hex::serde_bytes`) is a different module and stays unknown.
fn table_wire(module: &[String]) -> Option<&'static str> {
    let path = match module {
        [first, rest @ ..] if first == "vespera" => rest.join("::"),
        _ => module.join("::"),
    };
    CODEC_TABLE
        .iter()
        .find(|(entry, _)| *entry == path)
        .map(|(_, wire)| *wire)
}

/// What a field's custom serde codec on one side documents.
pub enum CodecWire {
    /// No codec on this side: the field's Rust type is documented.
    RustType,
    /// The shape a well-known codec or a string type writes / reads.
    Documented(Box<syn::Type>),
    /// A codec whose wire shape is unknown and not overridden.
    Unknown,
}

/// Schema of `field` on `side`, honouring `#[schema(any)]`,
/// `#[schema(value_type = T)]` and the serde `with` family (see [`codec_wire`]).
pub fn field_schema_ref(
    field: &syn::Field,
    constraints: &SchemaConstraints,
    side: SerdeSide,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> SchemaRef {
    // Read only when neither override decides.
    let codec = if constraints.value_type.is_some() || constraints.is_any() {
        FieldCodec::default()
    } else {
        extract_field_codec(&field.attrs)
    };
    codec_field_schema_ref(
        field,
        codec,
        constraints,
        side,
        known_schemas,
        struct_definitions,
    )
}

/// [`field_schema_ref`] of a field whose `codec` the caller has read.
pub(super) fn codec_field_schema_ref(
    field: &syn::Field,
    codec: FieldCodec,
    constraints: &SchemaConstraints,
    side: SerdeSide,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> SchemaRef {
    // `value_type` always wins; then `#[schema(any)]` is the "any JSON value"
    // (`{}`) escape hatch.
    if let Some(value_type) = &constraints.value_type {
        return parse_type_to_schema_ref(&value_type.0, known_schemas, struct_definitions);
    }
    if constraints.is_any() {
        return SchemaRef::Inline(Box::default());
    }
    match codec_wire(field, codec, side) {
        CodecWire::RustType => {
            parse_type_to_schema_ref(&field.ty, known_schemas, struct_definitions)
        }
        CodecWire::Documented(ty) => {
            parse_type_to_schema_ref(&ty, known_schemas, struct_definitions)
        }
        // Only reachable when `#[derive(Schema)]` did not reject the field
        // (see `unknown_codec_error`): documented as any value.
        CodecWire::Unknown => SchemaRef::Inline(Box::new(Schema {
            description: Some(CUSTOM_CODEC_DESCRIPTION.to_string()),
            ..Schema::default()
        })),
    }
}

/// The Rust type [`field_schema_ref`] builds the schema of `field` on `side`
/// from (`value_type`, else the field's own type or a documented codec's wire
/// type). `None` when the field documents no type (`#[schema(any)]`, a codec of
/// unknown shape).
pub fn field_documented_type(
    field: &syn::Field,
    constraints: &SchemaConstraints,
    side: SerdeSide,
) -> Option<syn::Type> {
    if let Some(value_type) = &constraints.value_type {
        return Some(value_type.0.clone());
    }
    if constraints.is_any() {
        return None;
    }
    match codec_wire(field, extract_field_codec(&field.attrs), side) {
        CodecWire::RustType => Some(field.ty.clone()),
        CodecWire::Documented(ty) => Some(*ty),
        CodecWire::Unknown => None,
    }
}

/// What the custom serde `codec` of `field` documents on `side`.
pub fn codec_wire(field: &syn::Field, codec: FieldCodec, side: SerdeSide) -> CodecWire {
    if !codec.custom_for(side) {
        return CodecWire::RustType;
    }
    if let Some(wire) = table_wire(&extract_codec_module(&field.attrs, side)) {
        return CodecWire::Documented(Box::new(parse_wire_type(wire)));
    }
    if is_string_type(&field.ty) {
        let wire = if optional_string(&field.ty) {
            "Option<String>"
        } else {
            "String"
        };
        return CodecWire::Documented(Box::new(parse_wire_type(wire)));
    }
    CodecWire::Unknown
}

/// The documented type of `field` (with `codec`) on `side` as tokens, `None`
/// when it is [`CodecWire::Unknown`]. Two views whose tokens differ document
/// different schemas for the field.
pub fn documented_tokens(field: &syn::Field, codec: FieldCodec, side: SerdeSide) -> Option<String> {
    match codec_wire(field, codec, side) {
        CodecWire::RustType => Some(field.ty.to_token_stream().to_string()),
        CodecWire::Documented(ty) => Some(ty.to_token_stream().to_string()),
        CodecWire::Unknown => None,
    }
}

/// The compile error for `field` (named `name` in the message) whose `codec` on
/// one of `sides` has an unknown wire shape and no `value_type` / `any`
/// override. Spanned on the `#[serde(..)]` attribute holding the codec.
fn unknown_codec_error(
    field: &syn::Field,
    codec: FieldCodec,
    name: impl Fn() -> String,
    sides: &[SerdeSide],
) -> Option<syn::Error> {
    let side = sides
        .iter()
        .copied()
        .find(|side| matches!(codec_wire(field, codec, *side), CodecWire::Unknown))?;
    let constraints = extract_schema_constraints(&field.attrs);
    if constraints.is_any() || constraints.value_type.is_some() {
        return None;
    }
    field
        .attrs
        .iter()
        .find(|attr| extract_field_codec(std::slice::from_ref(attr)).custom_for(side))
        .map(|attr| {
            let name = name();
            syn::Error::new_spanned(
                attr,
                format!(
                    "`{name}` uses `#[serde(with = \"..\")]` (or deserialize_with/serialize_with), \
so its wire shape is unknown; add `#[schema(value_type = ..)]` (e.g. `value_type = String`, \
or `serde_json::Value` for any JSON)"
                ),
            )
        })
}

/// The first [`unknown_codec_error`] among a derived type's fields: struct
/// fields, and the fields of enum variants (named `Variant::field`). A
/// container `#[schema(value_type = T)]` documents the whole type, so its
/// fields are never documented and never an error.
pub fn derive_codec_error(input: &syn::DeriveInput) -> Option<syn::Error> {
    let first_error = |fields: &syn::Fields, variant: Option<&syn::Variant>| {
        fields.iter().enumerate().find_map(|(index, field)| {
            // Most fields have no codec: one read of their serde attributes is
            // all they cost, and the container is not read for them.
            let codec = extract_field_codec(&field.attrs);
            if codec == FieldCodec::default() {
                return None;
            }
            // A side that skips the variant or the field never runs the codec,
            // so only the sides that do can need a wire shape (none: no error).
            let mut sides = codec_sides(&input.attrs);
            for attrs in variant
                .map(|variant| &variant.attrs)
                .into_iter()
                .chain([&field.attrs])
            {
                let flags = extract_serde_skip_flags(attrs);
                sides.retain(|side| !flags.skipped_on(*side));
            }
            let name = || {
                let name = field
                    .ident
                    .as_ref()
                    .map_or_else(|| index.to_string(), ToString::to_string);
                variant.map_or_else(
                    || name.clone(),
                    |variant| format!("{}::{name}", variant.ident),
                )
            };
            unknown_codec_error(field, codec, name, &sides)
        })
    };
    match &input.data {
        syn::Data::Struct(data) => first_error(&data.fields, None),
        syn::Data::Enum(data) => data
            .variants
            .iter()
            .find_map(|variant| first_error(&variant.fields, Some(variant))),
        syn::Data::Union(_) => None,
    }
}

/// The sides on which serde runs the field codecs of a container with `attrs`:
/// none under `#[schema(value_type = T)]` (it documents the whole type), and not
/// a side `into` / `from` (or `try_from`) replaces.
fn codec_sides(attrs: &[syn::Attribute]) -> Vec<SerdeSide> {
    if extract_schema_constraints(attrs).value_type.is_some() {
        return Vec::new();
    }
    let keys = SerdeKeys::of(attrs);
    [SerdeSide::Serialize, SerdeSide::Deserialize]
        .into_iter()
        .filter(|side| keys.conversion(*side).is_none())
        .into_list()
}

/// The type a container is documented as on `side` instead of its own
/// fields / variants: `#[schema(value_type = T)]`, else serde's `into`
/// (serialize) or `from` / `try_from` (deserialize).
pub fn container_override_type(attrs: &[syn::Attribute], side: SerdeSide) -> Option<syn::Type> {
    extract_schema_constraints(attrs)
        .value_type
        .map(|value_type| value_type.0)
        .or_else(|| extract_container_conversion(attrs, side))
}

/// [`container_override_type`] for the view currently being built, from the
/// container's serde `keys` and its `#[schema(..)]` `constraints`.
pub(super) fn current_container_override<'a>(
    keys: &'a SerdeKeys,
    constraints: &'a SchemaConstraints,
) -> Option<&'a syn::Type> {
    constraints.value_type.as_ref().map_or_else(
        || keys.conversion(super::request_view::current_side()),
        |value_type| Some(&value_type.0),
    )
}

/// A type text from [`CODEC_TABLE`] or a constant string type.
fn parse_wire_type(text: &str) -> syn::Type {
    syn::parse_str(text).expect("codec wire types are valid Rust types")
}

/// A string type: `String`, `str` (behind `&`), or `Cow` / `Box` / `Arc` /
/// `Option` of one (any path ending in those idents).
fn is_string_type(ty: &syn::Type) -> bool {
    match crate::parser::type_groups::strip_type_groups(ty) {
        syn::Type::Reference(reference) => is_string_type(&reference.elem),
        syn::Type::Path(path) => path.path.segments.last().is_some_and(string_segment),
        _ => false,
    }
}

/// Whether an `Option` sits anywhere along the string walk of [`is_string_type`]
/// (`Option<String>`, `Box<Option<String>>`, `&Option<str>`): the codec may then
/// write `null`, so the documented string is nullable.
fn optional_string(ty: &syn::Type) -> bool {
    match crate::parser::type_groups::strip_type_groups(ty) {
        syn::Type::Reference(reference) => optional_string(&reference.elem),
        syn::Type::Path(path) => path.path.segments.last().is_some_and(|segment| {
            match segment.ident.unraw().to_string().as_str() {
                "Option" => true,
                "Cow" | "Box" | "Arc" => {
                    last_type_argument(&segment.arguments).is_some_and(optional_string)
                }
                _ => false,
            }
        }),
        _ => false,
    }
}

fn string_segment(segment: &syn::PathSegment) -> bool {
    match segment.ident.unraw().to_string().as_str() {
        "String" | "str" => true,
        "Option" | "Cow" | "Box" | "Arc" => {
            last_type_argument(&segment.arguments).is_some_and(is_string_type)
        }
        _ => false,
    }
}

/// The last type argument of `<..>` (skipping lifetimes).
fn last_type_argument(arguments: &syn::PathArguments) -> Option<&syn::Type> {
    let syn::PathArguments::AngleBracketed(args) = arguments else {
        return None;
    };
    args.args.iter().rev().find_map(|arg| match arg {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use quote::ToTokens;
    use rstest::rstest;

    use super::*;

    fn field(src: &str) -> syn::Field {
        let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {src} }}")).unwrap();
        item.fields.into_iter().next().unwrap()
    }

    /// Round 30: `value_type` wins over `#[schema(any)]` on the same field
    /// (the module doc): the field documents the value type, not `{}`.
    #[test]
    fn value_type_wins_over_any() {
        let field = field("#[schema(any, value_type = String)] x: Vec<u8>");
        let constraints = extract_schema_constraints(&field.attrs);
        let schema = field_schema_ref(
            &field,
            &constraints,
            SerdeSide::Serialize,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        );
        let SchemaRef::Inline(schema) = schema else {
            panic!("expected an inline schema");
        };
        assert_eq!(
            schema.schema_type,
            Some(vespera_core::schema::SchemaType::String)
        );
    }

    #[rstest]
    #[case::plain("plain", "x: DateTime<Utc>", SerdeSide::Serialize)]
    #[case::any(
        "any",
        "#[schema(any)] #[serde(with = \"m\")] x: u8",
        SerdeSide::Serialize
    )]
    #[case::value_type(
        "value_type",
        "#[schema(value_type = i64)] #[serde(with = \"ts_seconds\")] x: DateTime<Utc>",
        SerdeSide::Serialize
    )]
    #[case::value_type_option(
        "value_type_option",
        "#[schema(value_type = Option<i64>)] #[serde(with = \"ts\")] x: Option<DateTime<Utc>>",
        SerdeSide::Deserialize
    )]
    #[case::with_unknown(
        "with_unknown",
        "#[serde(with = \"m\")] x: DateTime<Utc>",
        SerdeSide::Serialize
    )]
    #[case::serialize_with_on_deserialize(
        "serialize_with_on_deserialize",
        "#[serde(serialize_with = \"f\")] x: u8",
        SerdeSide::Deserialize
    )]
    #[case::deserialize_with_on_deserialize(
        "deserialize_with_on_deserialize",
        "#[serde(deserialize_with = \"f\")] x: u8",
        SerdeSide::Deserialize
    )]
    fn field_schemas(#[case] name: &str, #[case] src: &str, #[case] side: SerdeSide) {
        let field = field(src);
        let constraints = extract_schema_constraints(&field.attrs);
        let schema = field_schema_ref(
            &field,
            &constraints,
            side,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        );
        insta::assert_snapshot!(
            format!("wire_override_field_{name}"),
            format!(
                "{src} ({side:?}) => {}",
                serde_json::to_string(&schema).unwrap()
            )
        );
    }

    #[rstest]
    #[case::none("#[serde(rename_all = \"camelCase\")]", None, None)]
    #[case::into("#[serde(into = \"String\")]", Some("String"), None)]
    #[case::from("#[serde(from = \"Raw\")]", None, Some("Raw"))]
    #[case::try_from_and_into(
        "#[serde(into = \"Out\", try_from = \"In\")]",
        Some("Out"),
        Some("In")
    )]
    #[case::value_type_wins(
        "#[schema(value_type = Wire)] #[serde(into = \"Out\", from = \"In\")]",
        Some("Wire"),
        Some("Wire")
    )]
    fn container_overrides(
        #[case] src: &str,
        #[case] serialize: Option<&str>,
        #[case] deserialize: Option<&str>,
    ) {
        let attrs = syn::parse_str::<syn::ItemStruct>(&format!("{src} struct S;"))
            .unwrap()
            .attrs;
        let render =
            |side| container_override_type(&attrs, side).map(|ty| ty.to_token_stream().to_string());
        assert_eq!(render(SerdeSide::Serialize).as_deref(), serialize);
        assert_eq!(render(SerdeSide::Deserialize).as_deref(), deserialize);
        let (keys, constraints) = (SerdeKeys::of(&attrs), extract_schema_constraints(&attrs));
        let current = || {
            current_container_override(&keys, &constraints)
                .map(|ty| ty.to_token_stream().to_string())
        };
        assert_eq!(current().as_deref(), serialize);
        let in_request = super::super::request_view::with_request_view(current);
        assert_eq!(in_request.as_deref(), deserialize);
    }

    #[rstest]
    #[case::struct_field(
        "struct S { ok: u8, #[serde(with = \"hex\")] checksum: Vec<u8> }",
        Some("`checksum` uses")
    )]
    #[case::tuple_field("struct S(#[serde(with = \"hex\")] Vec<u8>);", Some("`0` uses"))]
    #[case::enum_variant_field(
        "enum E { Ok(u8), Pair(String, #[serde(deserialize_with = \"f\")] u8) }",
        Some("`Pair::1` uses")
    )]
    #[case::enum_clean("enum E { A { x: u8 }, B(String) }", None)]
    // Round 24: a field serde skips on both sides has no wire shape to need.
    #[case::fully_skipped_field(
        "struct S { id: u8, #[serde(skip, with = \"hex\")] key: Vec<u8> }",
        None
    )]
    #[case::skip_serializing_only_still_errors(
        "struct S { #[serde(skip_serializing, with = \"hex\")] key: Vec<u8> }",
        Some("`key` uses")
    )]
    // A codec on the side the field is skipped on is never run there: only
    // the other side's codec decides.
    #[case::skipped_serialize_with_is_not_run(
        "struct S { id: u8, #[serde(skip_serializing, serialize_with = \"hex\")] key: Vec<u8> }",
        None
    )]
    #[case::skipped_deserialize_with_is_not_run(
        "struct S { #[serde(skip_deserializing, deserialize_with = \"hex\")] key: Vec<u8> }",
        None
    )]
    #[case::skip_deserializing_with_still_errors(
        "struct S { #[serde(skip_deserializing, with = \"hex\")] key: Vec<u8> }",
        Some("`key` uses")
    )]
    // The same holds for a variant: skipped on both sides, its fields need no
    // wire shape; skipped on one side, the other side's codec still counts.
    #[case::variant_skipped_both_ways_is_not_run(
        "enum E { A, #[serde(skip_serializing, skip_deserializing)] B(#[serde(with = \"hex\")] Vec<u8>) }",
        None
    )]
    #[case::variant_skipped_one_side_still_errors(
        "enum E { #[serde(skip_serializing)] B(#[serde(with = \"hex\")] Vec<u8>) }",
        Some("`B::0` uses")
    )]
    // A container `into` replaces the Serialize side only: the Deserialize
    // side still reads the field, so the codec still needs a wire shape.
    #[case::container_into_only(
        "#[serde(into = \"UserDto\")] struct S { #[serde(with = \"hex\")] key: Vec<u8> }",
        Some("`key` uses")
    )]
    #[case::container_from_only(
        "#[serde(from = \"UserDto\")] struct S { #[serde(with = \"hex\")] key: Vec<u8> }",
        Some("`key` uses")
    )]
    // Both sides replaced: serde never runs the field codec on either side.
    #[case::container_into_and_from(
        "#[serde(into = \"UserDto\", from = \"UserDto\")] struct S { #[serde(with = \"hex\")] key: Vec<u8> }",
        None
    )]
    #[case::union_ignored("union U { a: u8 }", None)]
    #[case::container_value_type(
        "#[schema(value_type = i64)] struct S(#[serde(with = \"hex\")] Vec<u8>);",
        None
    )]
    fn derive_codec_errors(#[case] src: &str, #[case] message: Option<&str>) {
        let input: syn::DeriveInput = syn::parse_str(src).unwrap();
        let error = derive_codec_error(&input);
        assert_eq!(error.is_some(), message.is_some(), "{src}");
        if let (Some(error), Some(message)) = (error, message) {
            assert!(error.to_string().starts_with(message), "{error}");
        }
    }

    fn wire_tokens(src: &str, side: SerdeSide) -> Option<String> {
        let field = field(src);
        documented_tokens(&field, extract_field_codec(&field.attrs), side)
    }

    #[rstest]
    #[case::ts_seconds("chrono::serde::ts_seconds", "i64")]
    #[case::ts_seconds_option("chrono::serde::ts_seconds_option", "Option < i64 >")]
    #[case::ts_milliseconds("chrono::serde::ts_milliseconds", "i64")]
    #[case::ts_milliseconds_option("chrono::serde::ts_milliseconds_option", "Option < i64 >")]
    #[case::ts_microseconds("chrono::serde::ts_microseconds", "i64")]
    #[case::ts_microseconds_option("chrono::serde::ts_microseconds_option", "Option < i64 >")]
    #[case::ts_nanoseconds("chrono::serde::ts_nanoseconds", "i64")]
    #[case::ts_nanoseconds_option("chrono::serde::ts_nanoseconds_option", "Option < i64 >")]
    #[case::rfc3339("time::serde::rfc3339", "chrono :: DateTime < chrono :: Utc >")]
    #[case::rfc3339_option(
        "time::serde::rfc3339::option",
        "Option < chrono :: DateTime < chrono :: Utc > >"
    )]
    #[case::iso8601("time::serde::iso8601", "String")]
    #[case::iso8601_option("time::serde::iso8601::option", "Option < String >")]
    #[case::timestamp("time::serde::timestamp", "i64")]
    #[case::timestamp_option("time::serde::timestamp::option", "Option < i64 >")]
    #[case::humantime("humantime_serde", "String")]
    #[case::humantime_option("humantime_serde::option", "Option < String >")]
    #[case::display_fromstr("serde_with::rust::display_fromstr", "String")]
    #[case::serde_bytes("serde_bytes", "Vec < u8 >")]
    #[case::leading_colons("::chrono::serde::ts_seconds", "i64")]
    fn codec_table_entries(#[case] module: &str, #[case] expected: &str) {
        let src = format!("#[serde(with = \"{module}\")] x: u8");
        assert_eq!(
            wire_tokens(&src, SerdeSide::Serialize).as_deref(),
            Some(expected)
        );
        assert_eq!(
            wire_tokens(&src, SerdeSide::Deserialize).as_deref(),
            Some(expected)
        );
    }

    #[rstest]
    #[case::re_export_chrono("vespera::chrono::serde::ts_seconds", "i64")]
    #[case::re_export_chrono_option(
        "::vespera::chrono::serde::ts_seconds_option",
        "Option < i64 >"
    )]
    fn re_exported_codec_modules_match_the_table(#[case] module: &str, #[case] expected: &str) {
        let src = format!("#[serde(with = \"{module}\")] x: u8");
        assert_eq!(
            wire_tokens(&src, SerdeSide::Serialize).as_deref(),
            Some(expected)
        );
    }

    #[rstest]
    #[case::unknown_under_re_export("vespera::chrono::serde::nope")]
    #[case::wrong_suffix("vespera::chrono::serde::ts_seconds::extra")]
    fn re_exported_unknown_modules_stay_unknown(#[case] module: &str) {
        let src = format!("#[serde(with = \"{module}\")] x: Vec<u8>");
        assert_eq!(wire_tokens(&src, SerdeSide::Serialize), None);
    }

    /// A module of this crate (or of another crate) that only ends like a
    /// table entry is not the well-known codec: its wire shape is unknown, so
    /// its `Vec<u8>` / `u8` field is not documented as the table's shape.
    #[rstest]
    #[case::crate_local_serde_bytes("crate::hex::serde_bytes")]
    #[case::own_serde_bytes_module("hex::serde_bytes")]
    #[case::other_crate_humantime("x::humantime_serde::option")]
    #[case::other_crate_time("app::time::serde::rfc3339")]
    fn modules_ending_like_a_table_entry_stay_unknown(#[case] module: &str) {
        let src = format!("#[serde(with = \"{module}\")] x: Vec<u8>");
        assert_eq!(wire_tokens(&src, SerdeSide::Serialize), None);
        assert_eq!(wire_tokens(&src, SerdeSide::Deserialize), None);
    }

    #[rstest]
    #[case::serialize_with_module_fn(
        "#[serde(serialize_with = \"chrono::serde::ts_seconds::serialize\")] x: DateTime<Utc>",
        SerdeSide::Serialize,
        Some("i64")
    )]
    #[case::serialize_with_side_only(
        "#[serde(serialize_with = \"chrono::serde::ts_seconds::serialize\")] x: DateTime<Utc>",
        SerdeSide::Deserialize,
        Some("DateTime < Utc >")
    )]
    #[case::deserialize_with_module_fn(
        "#[serde(deserialize_with = \"time::serde::rfc3339::deserialize\")] x: u8",
        SerdeSide::Deserialize,
        Some("chrono :: DateTime < chrono :: Utc >")
    )]
    #[case::no_codec("x: DateTime<Utc>", SerdeSide::Serialize, Some("DateTime < Utc >"))]
    fn codec_sides(#[case] src: &str, #[case] side: SerdeSide, #[case] expected: Option<&str>) {
        assert_eq!(wire_tokens(src, side).as_deref(), expected);
    }

    #[rstest]
    #[case::string("String", "String")]
    #[case::str_ref("&str", "String")]
    #[case::cow("Cow<str>", "String")]
    #[case::cow_lifetime("Cow<'a, str>", "String")]
    #[case::box_str("Box<str>", "String")]
    #[case::arc_str("Arc<str>", "String")]
    #[case::path_string("std::string::String", "String")]
    #[case::option_string("Option<String>", "Option < String >")]
    #[case::option_cow("Option<Cow<str>>", "Option < String >")]
    // An `Option` anywhere along the string walk makes the codec's `null` valid.
    #[case::boxed_option("Box<Option<String>>", "Option < String >")]
    #[case::arc_option("Arc<Option<str>>", "Option < String >")]
    #[case::reference_option("&Option<String>", "Option < String >")]
    fn string_types_document_a_string(#[case] ty: &str, #[case] expected: &str) {
        let src = format!("#[serde(with = \"hex_bytes\")] x: {ty}");
        assert_eq!(
            wire_tokens(&src, SerdeSide::Serialize).as_deref(),
            Some(expected)
        );
    }

    #[rstest]
    #[case::option_path("Option<String>", true)]
    #[case::boxed_option("Box<Option<String>>", true)]
    #[case::reference_option("&Option<String>", true)]
    #[case::plain_string("String", false)]
    #[case::boxed_string("Box<String>", false)]
    #[case::argument_less_wrapper("Box", false)]
    #[case::tuple_is_not_a_path("(Option<u8>, u8)", false)]
    #[case::paren_option("(Option<String>)", true)]
    fn optional_string_follows_the_string_walk(#[case] ty: &str, #[case] expected: bool) {
        let ty: syn::Type = syn::parse_str(ty).unwrap();
        assert_eq!(optional_string(&ty), expected);
    }

    /// A `macro_rules!` `$t:ty` fragment arrives as an invisible `Type::Group`
    /// and documents exactly like the bare type (`$t` = `String`, `Option<String>`).
    #[rstest]
    #[case::group_string("String", "String")]
    #[case::group_option("Option<String>", "Option < String >")]
    #[case::group_reference("&(Option<str>)", "Option < String >")]
    fn grouped_string_types_document_a_string(#[case] ty: &str, #[case] expected: &str) {
        let mut grouped = field("#[serde(with = \"hex_bytes\")] x: u8");
        let inner: syn::Type = syn::parse_str(ty).unwrap();
        grouped.ty = syn::Type::Group(syn::TypeGroup {
            attrs: Vec::new(),
            group_token: syn::token::Group::default(),
            elem: Box::new(inner),
        });
        let codec = extract_field_codec(&grouped.attrs);
        assert_eq!(
            documented_tokens(&grouped, codec, SerdeSide::Serialize).as_deref(),
            Some(expected)
        );
    }

    #[rstest]
    #[case::unknown_module("#[serde(with = \"hex_bytes\")] x: Vec<u8>")]
    #[case::bare_fn("#[serde(serialize_with = \"f\")] x: Vec<u8>")]
    #[case::unimported_table_name("#[serde(with = \"ts_seconds\")] x: DateTime<Utc>")]
    #[case::non_string_option("#[serde(with = \"m\")] x: Option<Vec<u8>>")]
    #[case::box_vec("#[serde(with = \"m\")] x: Box<Vec<u8>>")]
    #[case::bare_cow("#[serde(with = \"m\")] x: Cow")]
    #[case::bare_option("#[serde(with = \"m\")] x: Option")]
    #[case::lifetime_only_cow("#[serde(with = \"m\")] x: Cow<'a>")]
    #[case::reference_vec("#[serde(with = \"m\")] x: &Vec<u8>")]
    #[case::tuple("#[serde(with = \"m\")] x: (u8, u8)")]
    fn unknown_shapes(#[case] src: &str) {
        let field = field(src);
        assert!(matches!(
            codec_wire(
                &field,
                extract_field_codec(&field.attrs),
                SerdeSide::Serialize
            ),
            CodecWire::Unknown
        ));
        assert_eq!(wire_tokens(src, SerdeSide::Serialize), None);
    }

    #[rstest]
    #[case::unknown("#[serde(with = \"hex_bytes\")] checksum: Vec<u8>", true)]
    #[case::deserialize_side("#[serde(deserialize_with = \"f\")] checksum: Vec<u8>", true)]
    #[case::serialize_side("#[serde(serialize_with = \"f\")] checksum: u8", true)]
    #[case::string_ok("#[serde(with = \"m\")] checksum: String", false)]
    #[case::table_ok("#[serde(with = \"serde_bytes\")] checksum: Vec<u8>", false)]
    #[case::value_type(
        "#[schema(value_type = String)] #[serde(with = \"hex_bytes\")] checksum: Vec<u8>",
        false
    )]
    #[case::any(
        "#[schema(any)] #[serde(with = \"hex_bytes\")] checksum: Vec<u8>",
        false
    )]
    #[case::no_codec("checksum: Vec<u8>", false)]
    fn unknown_codec_errors(#[case] src: &str, #[case] expected: bool) {
        let sides = [SerdeSide::Serialize, SerdeSide::Deserialize];
        let field = field(src);
        let codec = extract_field_codec(&field.attrs);
        let error = unknown_codec_error(&field, codec, || "checksum".to_string(), &sides);
        assert_eq!(error.is_some(), expected, "{src}");
        if let Some(error) = error {
            assert!(
                error
                    .to_string()
                    .starts_with("`checksum` uses `#[serde(with = \"..\")]`"),
                "{error}"
            );
        }
    }

    /// A user `DateTime` component does not shadow the codec's wire type: the
    /// `time::serde::rfc3339` field documents a date-time string, not `$ref`.
    #[test]
    fn user_datetime_type_does_not_shadow_the_codec_wire_type() {
        let field = field("#[serde(with = \"time::serde::rfc3339\")] at: time::OffsetDateTime");
        let known = HashSet::from(["DateTime".to_string()]);
        let definitions = HashMap::from([(
            "DateTime".to_string(),
            "pub struct DateTime { pub a: u8 }".to_string(),
        )]);
        let constraints = extract_schema_constraints(&field.attrs);
        let schema = field_schema_ref(
            &field,
            &constraints,
            SerdeSide::Serialize,
            &known,
            &definitions,
        );
        let json = serde_json::to_value(&schema).unwrap();
        assert_eq!(json["type"], "string", "{json}");
        assert_eq!(json["format"], "date-time", "{json}");
    }

    #[test]
    fn codec_applies_per_side() {
        let f = field("#[serde(serialize_with = \"f\")] x: u8");
        let codec = extract_field_codec(&f.attrs);
        assert!(codec.custom_for(SerdeSide::Serialize));
        assert!(!codec.custom_for(SerdeSide::Deserialize));
    }

    #[rstest]
    #[case::table(
        "#[serde(with = \"chrono::serde::ts_seconds\")] x: DateTime<Utc>",
        "wire_override_field_codec_table"
    )]
    #[case::string(
        "#[serde(with = \"m\")] x: Option<String>",
        "wire_override_field_codec_string"
    )]
    fn documented_field_schemas(#[case] src: &str, #[case] name: &str) {
        let field = field(src);
        let constraints = extract_schema_constraints(&field.attrs);
        let schema = field_schema_ref(
            &field,
            &constraints,
            SerdeSide::Serialize,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        );
        insta::assert_snapshot!(
            name.to_string(),
            format!("{src} => {}", serde_json::to_string(&schema).unwrap())
        );
    }

    /// R89-P0-L1: the type a field documents, as `field_schema_ref` reads it.
    #[rstest]
    #[case::value_type("#[schema(value_type = String)] x: Vec<u8>", Some("String"))]
    #[case::any("#[schema(any)] x: u8", None)]
    #[case::own_type("x: u8", Some("u8"))]
    #[case::documented_codec(
        "#[serde(with = \"chrono::serde::ts_seconds\")] x: DateTime<Utc>",
        Some("i64")
    )]
    #[case::unknown_codec("#[serde(deserialize_with = \"f\")] x: u8", None)]
    fn documented_type_of_a_field(#[case] src: &str, #[case] expected: Option<&str>) {
        let field = field(src);
        let constraints = extract_schema_constraints(&field.attrs);
        let ty = field_documented_type(&field, &constraints, SerdeSide::Deserialize);
        assert_eq!(
            ty.map(|ty| ty.to_token_stream().to_string()).as_deref(),
            expected
        );
    }
}
