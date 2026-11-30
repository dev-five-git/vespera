//! `Self` in a `#[derive(Schema)]` definition, as its component names it.
//!
//! The definition is parsed as its own source item, so a field naming `Self`
//! (`children: Vec<Self>`) would otherwise reach the type conversion as an
//! unknown `Self` and be documented as `{}`. Each `Self` path is replaced by
//! the item's own path (`Tree`, or `Tree<T>` for a generic definition, which
//! refers back to its own instance, see `generic_instances::with_definition`),
//! so it is the same `$ref` the item's other references are. The types the
//! attributes name (`#[schema(value_type = ..)]`, serde `into` / `from` /
//! `try_from`) are rewritten the same way: they are documented from those.

use std::borrow::Cow;

use syn::visit::Visit;
use syn::visit_mut::VisitMut;

use super::type_schema::{attribute_types, rewrite_attribute_types};

/// `item` with every `Self` path in its field types and in the types its
/// attributes name (`value_type`, serde `into` / `from` / `try_from`, on the
/// container or a field), replaced by its own path; borrowed unchanged when none
/// of them names `Self`.
pub(super) fn struct_with_self_named(item: &syn::ItemStruct) -> Cow<'_, syn::ItemStruct> {
    let mut types = attribute_types(&item.attrs);
    for field in &item.fields {
        types.push(field.ty.clone());
        types.extend(attribute_types(&field.attrs));
    }
    if !mentions_self(types.iter()) {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let rewrite = self_namer(&own);
    let mut named = item.clone();
    rewrite_attribute_types(&mut named.attrs, &rewrite);
    for field in &mut named.fields {
        field.ty = rewrite(&field.ty);
        rewrite_attribute_types(&mut field.attrs, &rewrite);
    }
    Cow::Owned(named)
}

/// [`struct_with_self_named`] for an enum: the container's, every variant's and
/// every variant field's types.
pub(super) fn enum_with_self_named(item: &syn::ItemEnum) -> Cow<'_, syn::ItemEnum> {
    let mut types = attribute_types(&item.attrs);
    for variant in &item.variants {
        types.extend(attribute_types(&variant.attrs));
        for field in &variant.fields {
            types.push(field.ty.clone());
            types.extend(attribute_types(&field.attrs));
        }
    }
    if !mentions_self(types.iter()) {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let rewrite = self_namer(&own);
    let mut named = item.clone();
    rewrite_attribute_types(&mut named.attrs, &rewrite);
    for variant in &mut named.variants {
        rewrite_attribute_types(&mut variant.attrs, &rewrite);
        for field in &mut variant.fields {
            field.ty = rewrite(&field.ty);
            rewrite_attribute_types(&mut field.attrs, &rewrite);
        }
    }
    Cow::Owned(named)
}

/// The rewrite that replaces every `Self` path of a type by `own`.
fn self_namer(own: &syn::PathSegment) -> impl Fn(&syn::Type) -> syn::Type + '_ {
    move |ty| {
        let mut ty = ty.clone();
        SelfNamer(own).visit_type_mut(&mut ty);
        ty
    }
}

/// The item's own path segment: `Tree` for a plain item, `Tree<T, N>` for a
/// generic one (the generic parameters spelled as arguments).
fn own_path(ident: &syn::Ident, generics: &syn::Generics) -> syn::PathSegment {
    let (_, ty_generics, _) = generics.split_for_impl();
    syn::parse_quote!(#ident #ty_generics)
}

/// Whether a type path in `types` starts with `Self` (`Self`, `Option<Self>`,
/// `Box<Self>`: every position is visited).
fn mentions_self<'a>(types: impl Iterator<Item = &'a syn::Type>) -> bool {
    let mut finder = SelfFinder(false);
    for ty in types {
        finder.visit_type(ty);
    }
    finder.0
}

/// Records whether any visited type path is a `Self` path.
struct SelfFinder(bool);

impl Visit<'_> for SelfFinder {
    fn visit_type_path(&mut self, ty: &syn::TypePath) {
        self.0 |= is_self_path(ty);
        syn::visit::visit_type_path(self, ty);
    }
}

/// Whether `ty` is a plain `Self` path (no qualified self, no leading `::`).
fn is_self_path(ty: &syn::TypePath) -> bool {
    ty.qself.is_none()
        && ty.path.leading_colon.is_none()
        && ty
            .path
            .segments
            .first()
            .is_some_and(|first| first.ident == "Self")
}

/// Replaces the first segment of every `Self` path with the item's own path.
struct SelfNamer<'a>(&'a syn::PathSegment);

impl VisitMut for SelfNamer<'_> {
    fn visit_type_path_mut(&mut self, ty: &mut syn::TypePath) {
        if is_self_path(ty)
            && let Some(first) = ty.path.segments.first_mut()
        {
            *first = self.0.clone();
        }
        syn::visit_mut::visit_type_path_mut(self, ty);
    }
}
