//! `Self` in a `#[derive(Schema)]` definition, as its component names it.
//!
//! The definition is parsed as its own source item, so a field naming `Self`
//! (`children: Vec<Self>`) would otherwise reach the type conversion as an
//! unknown `Self` and be documented as `{}`. Each `Self` path is replaced by
//! the item's own path (`Tree`, or `Tree<T>` for a generic definition, which
//! refers back to its own instance, see `generic_instances::with_definition`),
//! so it is the same `$ref` the item's other references are.

use std::borrow::Cow;

use syn::visit::Visit;
use syn::visit_mut::VisitMut;

/// `item` with every `Self` path in its field types replaced by its own path,
/// borrowed unchanged when no field names `Self`.
pub(super) fn struct_with_self_named(item: &syn::ItemStruct) -> Cow<'_, syn::ItemStruct> {
    if !mentions_self(item.fields.iter().map(|field| &field.ty)) {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let mut named = item.clone();
    for field in &mut named.fields {
        SelfNamer(&own).visit_type_mut(&mut field.ty);
    }
    Cow::Owned(named)
}

/// [`struct_with_self_named`] for an enum: every variant's field types.
pub(super) fn enum_with_self_named(item: &syn::ItemEnum) -> Cow<'_, syn::ItemEnum> {
    let types = item
        .variants
        .iter()
        .flat_map(|variant| variant.fields.iter().map(|field| &field.ty));
    if !mentions_self(types) {
        return Cow::Borrowed(item);
    }
    let own = own_path(&item.ident, &item.generics);
    let mut named = item.clone();
    for variant in &mut named.variants {
        for field in &mut variant.fields {
            SelfNamer(&own).visit_type_mut(&mut field.ty);
        }
    }
    Cow::Owned(named)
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
