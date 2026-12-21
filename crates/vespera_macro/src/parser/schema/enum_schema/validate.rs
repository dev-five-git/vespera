//! `#[derive(Schema)]`-time rejection of enum shapes serde cannot describe
//! (an internally tagged newtype variant over a non-object payload).

use std::collections::HashSet;

use syn::ext::IdentExt;

use super::super::ident_text::ident_text;
use super::super::serde_attrs::{SerdeEnumRepr, SerdeSide, extract_enum_repr, extract_untagged};
use super::{file_shadows, is_skipped_newtype, variant};

/// Reject enum shapes whose serde representation cannot be described.
///
/// An internally tagged (`#[serde(tag = "..")]`) newtype variant must wrap a
/// map-like value (a struct / map) so serde can inject the tag.  Only inner
/// types that are UNAMBIGUOUSLY non-objects from syntax alone are rejected
/// here (see [`is_unambiguous_non_object`]); a path type such as `Uuid`,
/// `Date` or `Duration` may be a user struct (or, like `std::time::Duration`,
/// serialize as a map), so it is accepted. A bare std name the enum's source
/// file rebinds (`use graph::LinkedList;`, see `file_shadows`) is a user type
/// and is accepted the same way. Newtypes over a `$ref` to a known
/// non-object component are caught later, once every component is known.
pub fn validate_enum_for_schema(enum_item: &syn::ItemEnum) -> syn::Result<()> {
    validate_enum_with_file(enum_item, file_shadows::call_site_file_shadows)
}

/// [`validate_enum_for_schema`] with the bare names `file_shadows` returns
/// for the enum's source file (read only for an internally tagged enum).
pub(super) fn validate_enum_with_file(
    enum_item: &syn::ItemEnum,
    file_shadows: impl FnOnce() -> HashSet<String>,
) -> syn::Result<()> {
    let SerdeEnumRepr::InternallyTagged { tag } = extract_enum_repr(&enum_item.attrs) else {
        return Ok(());
    };
    // A container documented as another type on BOTH sides (`value_type`, or
    // serde `into` + `from` / `try_from`) never uses the tagged layout.
    let overridden =
        |side| super::super::wire_override::container_override_type(&enum_item.attrs, side);
    if overridden(SerdeSide::Serialize).is_some() && overridden(SerdeSide::Deserialize).is_some() {
        return Ok(());
    }
    // Read only when a bare std name has to be told from a user type.
    let shadowed = std::cell::LazyCell::new(file_shadows);
    let shadowed = |name: &str| shadowed.contains(name);
    for variant in &enum_item.variants {
        // An untagged variant carries no tag, so any payload is fine. A
        // variant only one direction skips still reaches the other view (and
        // serde would fail on it there), so only a variant left out of both
        // is exempt.
        // A variant skipped on both sides has no payload to tag, and so does a
        // newtype whose field is skipped on both sides (serde writes it as a unit).
        if variant::is_variant_omitted_both_ways(variant)
            || extract_untagged(&variant.attrs)
            || (is_skipped_newtype(variant, SerdeSide::Serialize)
                && is_skipped_newtype(variant, SerdeSide::Deserialize))
        {
            continue;
        }
        let syn::Fields::Unnamed(fields) = &variant.fields else {
            continue;
        };
        if fields.unnamed.len() != 1 {
            continue;
        }
        let field = &fields.unnamed[0];
        // A custom codec writes / reads a wire shape the type cannot tell.
        let codec = |attrs| {
            let codec = super::super::serde_attrs::extract_field_codec(attrs);
            codec.serialize || codec.deserialize
        };
        if codec(&variant.attrs) || codec(&field.attrs) {
            continue;
        }
        // `#[schema(value_type = T)]` documents the payload as `T`.
        let value_type =
            super::super::schema_attrs::extract_schema_constraints(&field.attrs).value_type;
        let inner = value_type
            .as_ref()
            .map_or(&field.ty, |value_type| &value_type.0);
        if is_unambiguous_non_object(inner, &shadowed) {
            return Err(syn::Error::new_spanned(
                inner,
                internally_tagged_non_object_message(
                    &tag,
                    &variant.ident.unraw().to_string(),
                    &quote::quote!(#inner).to_string(),
                ),
            ));
        }
    }
    Ok(())
}

/// Diagnostic for an internally tagged newtype variant whose payload
/// serializes as a non-object value (serde cannot add the tag field to it).
pub fn internally_tagged_non_object_message(tag: &str, variant: &str, inner: &str) -> String {
    format!(
        "internally tagged enum (`#[serde(tag = \"{tag}\")]`): newtype variant `{variant}` \
         must wrap a struct or map so serde can add the `{tag}` field; \
         `{inner}` serializes as a non-object value. Use a struct variant \
         (`{variant} {{ value: ... }}`) or an adjacently tagged enum \
         (`#[serde(tag = \"{tag}\", content = \"...\")]`)"
    )
}

/// `true` only when `ty` serializes as a non-object value no matter what any
/// user type is called: Rust primitives / `str` / `String`, arrays, slices,
/// non-empty tuples, std sequences and sets, and `Option`, `Box`, `Rc`, `Arc`
/// or `Cow` of such a type (`Option<Vec<i32>>` included: a `None` payload is
/// rejected like the bare type), and those behind `&`. A bare name
/// `shadowed` reports (the file's `use` bindings and local items, see
/// `file_shadows`) is a user type, not the std one.
pub(super) fn is_unambiguous_non_object(ty: &syn::Type, shadowed: &dyn Fn(&str) -> bool) -> bool {
    match ty {
        syn::Type::Array(_) | syn::Type::Slice(_) => true,
        syn::Type::Tuple(tuple) => !tuple.elems.is_empty(),
        syn::Type::Reference(reference) => is_unambiguous_non_object(&reference.elem, shadowed),
        syn::Type::Paren(paren) => is_unambiguous_non_object(&paren.elem, shadowed),
        syn::Type::Group(group) => is_unambiguous_non_object(&group.elem, shadowed),
        syn::Type::Path(type_path) if type_path.qself.is_none() => {
            let Some((ident, arg)) = std_path_ident(&type_path.path, shadowed) else {
                return false;
            };
            match ident.as_str() {
                name if STD_SEQUENCES.contains(&name) => true,
                name if STD_WRAPPERS.contains(&name) => {
                    arg.is_some_and(|arg| is_unambiguous_non_object(arg, shadowed))
                }
                _ => is_primitive_ident(&ident),
            }
        }
        _ => false,
    }
}

/// std sequences and sets (always arrays) and the wrappers serde sees through.
const STD_SEQUENCES: &[&str] = &[
    "Vec",
    "VecDeque",
    "LinkedList",
    "BinaryHeap",
    "HashSet",
    "BTreeSet",
];
const STD_WRAPPERS: &[&str] = &["Option", "Box", "Rc", "Arc", "Cow"];

/// Whether `is_unambiguous_non_object` can call the bare name `ident` a
/// non-object at all: any other name is `false` whether shadowed or not.
fn is_classified_ident(ident: &str) -> bool {
    STD_SEQUENCES.contains(&ident) || STD_WRAPPERS.contains(&ident) || is_primitive_ident(ident)
}

/// Scalar idents that serialize as a JSON primitive (never an object).
const PRIMITIVE_IDENTS: &[&str] = &[
    "bool", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
    "f32", "f64", "char", "str", "String",
];

fn is_primitive_ident(ident: &str) -> bool {
    PRIMITIVE_IDENTS.contains(&ident)
}

/// Last segment ident + its first generic type argument, but only for a bare
/// single-segment path (`Vec<T>`) or one rooted in `std` / `core` / `alloc`
/// (`std::collections::HashSet<T>`) — `my::Vec` is a user type. A bare name
/// `shadowed` by the file (`use graph::LinkedList;`) is a user type too.
fn std_path_ident<'a>(
    path: &'a syn::Path,
    shadowed: &dyn Fn(&str) -> bool,
) -> Option<(String, Option<&'a syn::Type>)> {
    let rooted_in_std = path.segments.len() == 1
        || path.segments.first().is_some_and(|first| {
            matches!(ident_text(&first.ident).as_str(), "std" | "core" | "alloc")
        });
    if !rooted_in_std {
        return None;
    }
    let last = path.segments.last()?;
    let ident = ident_text(&last.ident);
    // A name the caller cannot classify is never asked about (the file is
    // read only for the names that matter).
    if path.segments.len() == 1 && is_classified_ident(&ident) && shadowed(&ident) {
        return None;
    }
    let arg = match &last.arguments {
        syn::PathArguments::AngleBracketed(args) => args.args.iter().find_map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        }),
        _ => None,
    };
    Some((ident, arg))
}
