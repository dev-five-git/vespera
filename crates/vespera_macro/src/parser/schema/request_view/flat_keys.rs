//! How serde reads a `#[serde(flatten)]`ed type and what a flattened member
//! does with the keys it is handed: the [`FlatRead`] classification
//! ([`flat_read`]), the merged-members check ([`flatten_differs`]) and the
//! generic-parameter helpers. The per-item kinds are in the parent module
//! ([`FlatKinds`](super::FlatKinds)). A sidecar of `request_view`.

use syn::ext::IdentExt;

use super::{FlatKind, FlatKinds};
use crate::parser::schema::{
    schema_attrs::extract_schema_constraints,
    serde_attrs::{
        SerdeEnumRepr, extract_enum_repr, extract_flatten, extract_serde_skip_flags,
        extract_transparent, extract_untagged,
    },
    struct_schema::{flattened_member, peel},
};
use crate::schema_macro::type_utils::option_inner;

/// How serde reads a type `#[serde(flatten)]`ed into another struct, from
/// the outer struct's buffer of the keys it does not know (serde 1.0.229,
/// `FlatMapDeserializer`).
pub(in crate::parser::schema) enum FlatRead<'a> {
    /// It TAKES the keys it reads (`deserialize_struct` → `FlatStructAccess`
    /// for a struct without flatten fields or an adjacently tagged enum,
    /// `deserialize_enum` for an externally tagged one), or reads nothing:
    /// they are gone for the outer `deny_unknown_fields` check and for every
    /// map flattened after it.
    Takes,
    /// It reads through `FlatMapAccess`, which only BORROWS the buffered
    /// entries: a struct with a (deserialized) flatten field of its own
    /// (`deserialize_map`), an internally tagged / untagged enum or one with
    /// an untagged variant (`deserialize_any`). Its keys stay in the buffer,
    /// so the outer `deny_unknown_fields` rejects them and every flattened
    /// map reads them. `known_keys`: a struct (its keys can be listed).
    Leaves { known_keys: bool },
    /// A newtype (`deserialize_newtype_struct` hands it the buffer as is)
    /// or `#[serde(transparent)]` wrapper: read like this type.
    Through(&'a syn::Type),
}

/// What [`FlatKinds::item_kind`] reads off a struct or enum, computed once for
/// the whole fixpoint (the attributes do not change between its rounds).
pub(super) struct ItemFacts<'a> {
    pub(super) generics: &'a syn::Generics,
    /// The types of a named struct's flattened members serde reads on input,
    /// each its `value_type` or declared type, seen as `struct_schema::flatten`
    /// sees it (`flattened_member`).
    pub(super) flattened: Vec<syn::Type>,
    pub(super) read: FlatRead<'a>,
    pub(super) is_enum: bool,
}

/// The [`ItemFacts`] of `item`; `None` for an item that reads no keys.
pub(super) fn item_facts(item: &syn::Item) -> Option<ItemFacts<'_>> {
    let (generics, is_enum) = match item {
        syn::Item::Struct(definition) => (&definition.generics, false),
        syn::Item::Enum(definition) => (&definition.generics, true),
        _ => return None,
    };
    let flattened = match item {
        syn::Item::Struct(syn::ItemStruct {
            fields: syn::Fields::Named(fields),
            ..
        }) => fields
            .named
            .iter()
            .filter(|field| extract_flatten(&field.attrs) && reads_on_input(field))
            .map(|field| {
                let constraints = extract_schema_constraints(&field.attrs);
                flattened_member(field, &constraints).0.clone()
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(ItemFacts {
        generics,
        flattened,
        read: flat_read(item),
        is_enum,
    })
}

/// Whether serde reads `field` on input: a field skipped there (`skip`, or
/// `skip_deserializing`) takes no keys from the buffer, so a flattened one
/// neither makes its struct a map nor leaves keys for a later map.
pub(super) fn reads_on_input(field: &syn::Field) -> bool {
    let skip = extract_serde_skip_flags(&field.attrs);
    !skip.skip && !skip.skip_deserializing
}

/// How serde reads `item` when it is flattened (see [`FlatRead`]).
pub(in crate::parser::schema) fn flat_read(item: &syn::Item) -> FlatRead<'_> {
    let read = |field: &&syn::Field| reads_on_input(field);
    match item {
        syn::Item::Struct(item) => {
            let transparent = extract_transparent(&item.attrs);
            match &item.fields {
                syn::Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                    FlatRead::Through(&fields.unnamed[0].ty)
                }
                fields if transparent => fields
                    .iter()
                    .find(read)
                    .map_or(FlatRead::Takes, |field| FlatRead::Through(&field.ty)),
                syn::Fields::Named(fields)
                    if fields
                        .named
                        .iter()
                        .filter(read)
                        .any(|field| extract_flatten(&field.attrs)) =>
                {
                    FlatRead::Leaves { known_keys: true }
                }
                _ => FlatRead::Takes,
            }
        }
        syn::Item::Enum(item)
            if !matches!(
                extract_enum_repr(&item.attrs),
                SerdeEnumRepr::ExternallyTagged | SerdeEnumRepr::AdjacentlyTagged { .. }
            ) || item
                .variants
                .iter()
                .any(|variant| extract_untagged(&variant.attrs)) =>
        {
            FlatRead::Leaves { known_keys: false }
        }
        _ => FlatRead::Takes,
    }
}

/// The merged `#[serde(flatten)]` members read differently than they write
/// (see `struct_schema::flatten`): a flattened `Option` accepts any value for
/// its keys (it becomes `None`), a flattened map (or a struct flattening
/// one) declared before another flattened member also reads that member's
/// keys, a member that leaves its keys in the buffer ([`FlatRead::Leaves`])
/// has them read by a map declared after it too, and under
/// `deny_unknown_fields` a flattened map is written but never read (the
/// request view stays closed) and a member leaving its keys has them
/// rejected. A flattened type parameter may be any of these
/// (`W<Option<Page>>`), so it differs too. Members are seen through
/// `value_type` / `Box` / `Arc` / ... like the schema builder sees them
/// ([`flattened_member`]).
pub(super) fn flatten_differs(
    fields: &syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
    generics: &syn::Generics,
    deny_unknown_fields: bool,
    flat: &FlatKinds,
) -> bool {
    let mut kinds = Vec::new();
    // A member skipped on both sides is not in either view (serde ignores it).
    for field in fields.iter().filter(|field| {
        extract_flatten(&field.attrs) && !extract_serde_skip_flags(&field.attrs).fully_skipped()
    }) {
        let constraints = extract_schema_constraints(&field.attrs);
        let (ty, optional) = flattened_member(field, &constraints);
        if optional || is_type_param(peel(ty), generics) {
            return true;
        }
        kinds.push(flat.field_kind(field, generics));
    }
    let maps = kinds
        .iter()
        .filter(|kind| **kind == Some(FlatKind::Map))
        .count();
    let mut maps_seen = 0;
    kinds.iter().any(|kind| {
        let follows_map = maps_seen > 0;
        if *kind == Some(FlatKind::Map) {
            maps_seen += 1;
        }
        follows_map
            || (kind.is_some() && deny_unknown_fields)
            || (matches!(kind, Some(FlatKind::Leaves { .. })) && maps > maps_seen)
    })
}

/// The position of the type parameter `ty` names (`T` in `<A, T>` is 1, and in
/// `<const N: usize, T>` it is 1 too), if `ty` is one of `generics`' type
/// parameters. Positions count every type and const parameter, as the
/// use-site arguments do (lifetimes are not arguments of the list).
pub(super) fn type_param_index(ty: &syn::Type, generics: &syn::Generics) -> Option<usize> {
    // `Option<T>` reads like `T` (serde reads the flattened value through it).
    let mut ty = peel(ty);
    while let Some(inner) = option_inner(ty) {
        ty = peel(inner);
    }
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let ident = path.path.get_ident()?;
    generics
        .params
        .iter()
        .filter(|param| !matches!(param, syn::GenericParam::Lifetime(_)))
        .position(|param| matches!(param, syn::GenericParam::Type(param) if param.ident.unraw() == ident.unraw()))
}

/// `ty` is one of `generics`' type parameters (`T`).
pub(super) fn is_type_param(ty: &syn::Type, generics: &syn::Generics) -> bool {
    matches!(ty, syn::Type::Path(path) if path.qself.is_none()
    && path.path.get_ident().is_some_and(|ident| {
        generics.type_params().any(|param| param.ident.unraw() == ident.unraw())
    }))
}

/// A map type serde reads through `deserialize_map` (by its last segment).
pub(super) fn is_map_type(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Path(path) if path.path.segments.last().is_some_and(|segment| {
        ["HashMap", "BTreeMap", "IndexMap", "Map"].iter().any(|name| segment.ident.unraw() == name)
    }))
}
