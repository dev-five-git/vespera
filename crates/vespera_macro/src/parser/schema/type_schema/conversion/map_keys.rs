//! What the names of a map's object are (`propertyNames`), read off the type of
//! its keys. Sidecar of `conversion`.
//!
//! JSON has string keys alone: serde_json writes an integer or `bool` key as
//! its text, a unit variant as its name and a newtype as what it wraps, and
//! reads a key from exactly that text (`"+1"`, `"01"` and `" 1"` are no `i32`).
//! `crates/vespera/tests/schema_map_keys.rs` holds each form against it, both
//! ways.
//!
//! A key type nothing is known of documents no names, as `String` does: a limit
//! that is too strict hides keys the server takes. The garde rules of a newtype
//! are left out for the same reason: garde validates only the values of a map.

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet},
    hash::Hash,
};

use syn::Type;
use vespera_core::schema::{Schema, SchemaRef};

use super::{
    SchemaDef, documented_path, first_type_arg, one_level_deeper, parse_schema_def,
    parse_type_to_schema_ref, string_with_format,
};
use crate::parser::{
    schema::{
        definition_key,
        enum_schema::map_key_names,
        ident_text::ident_text,
        request_view::current_side,
        schema_attrs::extract_schema_constraints,
        serde_attrs::{SerdeKeys, capitalize_first, extract_schema_ref_override},
        struct_schema::wrapped_field,
        type_schema::generic_instances::identifiers_of,
        wire_override::{current_container_override, field_documented_type},
    },
    type_groups::strip_type_groups,
};
use crate::schema_assertions::{call_site_path, with_declaring_item};

/// The schema every name of a map with `key` keys matches, `None` when any
/// string may be one.
pub(super) fn property_names(
    key: &Type,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<SchemaRef> {
    one_level_deeper(
        || names_of(key, known_schemas, struct_definitions),
        |_| None,
    )
}

/// [`property_names`] inside its level of the recursion: a newtype may wrap
/// itself behind a `Box`.
fn names_of(
    key: &Type,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<SchemaRef> {
    let path = match strip_type_groups(key) {
        Type::Reference(reference) => {
            return property_names(&reference.elem, known_schemas, struct_definitions);
        }
        Type::Path(path) if path.qself.is_none() => call_site_path(&path.path),
        _ => return None,
    };
    if documented_path(&path, known_schemas) {
        return documented_names(key, &path, known_schemas, struct_definitions);
    }
    let segment = path.segments.last()?;
    let argument = match &segment.arguments {
        syn::PathArguments::AngleBracketed(args) => first_type_arg(args),
        _ => None,
    };
    match ident_text(&segment.ident).as_str() {
        // serde writes and reads each as the value inside (`None` is no key).
        "Box" | "Arc" | "Rc" | "Cow" | "Option" => {
            property_names(argument?, known_schemas, struct_definitions)
        }
        "NonZero" => {
            let Type::Path(integer) = strip_type_groups(argument?) else {
                return None;
            };
            let integer = ident_text(&integer.path.segments.last()?.ident);
            integer_names(&format!("NonZero{}", capitalize_first(&integer)))
        }
        "bool" => Some(SchemaRef::Inline(Box::new(Schema {
            r#enum: Some(vec!["true".into(), "false".into()]),
            ..Schema::string()
        }))),
        // Not the number a value of a request may be.
        "Decimal" => Some(string_with_format("decimal")),
        "char"
        | "Uuid"
        | "DateTime"
        | "DateTimeWithTimeZone"
        | "DateTimeUtc"
        | "DateTimeLocal"
        | "NaiveDate"
        | "Date"
        | "Ipv4Addr"
        | "Ipv6Addr"
        | "Url" => {
            let value = parse_type_to_schema_ref(key, known_schemas, struct_definitions);
            // One without a format (a `DateTime` without an offset) is any string.
            matches!(&value, SchemaRef::Inline(schema) if schema.format.is_some()).then_some(value)
        }
        integer => integer_names(integer),
    }
}

/// The text of an integer key of the type `ident`: its digits, after a `-` when
/// it is negative. serde_json reads no `-0` but as an `i128`, which it parses
/// from the text.
fn integer_names(ident: &str) -> Option<SchemaRef> {
    let pattern = match ident {
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => "^(0|[1-9][0-9]*)$",
        "i8" | "i16" | "i32" | "i64" | "isize" => "^(0|-?[1-9][0-9]*)$",
        "i128" => "^-?(0|[1-9][0-9]*)$",
        "NonZeroU8" | "NonZeroU16" | "NonZeroU32" | "NonZeroU64" | "NonZeroU128"
        | "NonZeroUsize" => "^[1-9][0-9]*$",
        "NonZeroI8" | "NonZeroI16" | "NonZeroI32" | "NonZeroI64" | "NonZeroI128"
        | "NonZeroIsize" => "^-?[1-9][0-9]*$",
        _ => return None,
    };
    Some(SchemaRef::Inline(Box::new(Schema {
        pattern: Some(pattern.to_owned()),
        ..Schema::string()
    })))
}

/// The names of a map whose `key` is a type of the document, called `path`: of
/// what a conversion or a newtype is on the wire, of an enum its variants.
fn documented_names(
    key: &Type,
    path: &syn::Path,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<SchemaRef> {
    let definition = definition_key(path, |key| known_schemas.contains(key))?;
    let mut item = parse_schema_def(struct_definitions.get(definition.as_str())?.as_ref())?;
    let attrs = item.attrs();
    if extract_schema_ref_override(attrs).is_some() {
        return None;
    }
    let (keys, constraints) = (SerdeKeys::of(attrs), extract_schema_constraints(attrs));
    let wire = match (current_container_override(&keys, &constraints), &item) {
        (Some(ty), _) => ty.clone(),
        (None, SchemaDef::Struct(item)) => {
            let side = current_side();
            let field = wrapped_field(item, &keys, side)?;
            field_documented_type(field, &extract_schema_constraints(&field.attrs), side)?
        }
        (None, SchemaDef::Enum(item)) => {
            return map_key_names(item, &keys, || {
                parse_type_to_schema_ref(key, known_schemas, struct_definitions)
            });
        }
    };
    // What a parameter stands for is not looked up: a key of one is any string.
    let written = identifiers_of(&wire);
    let mut parameters = item.generics_mut().type_params();
    if parameters.any(|parameter| written.contains(&ident_text(&parameter.ident))) {
        return None;
    }
    with_declaring_item(&definition, || {
        property_names(&wire, known_schemas, struct_definitions)
    })
}
