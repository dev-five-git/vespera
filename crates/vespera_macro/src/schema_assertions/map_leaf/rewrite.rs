//! The one walk that rewrites an item's type paths to what its file binds them to
//! (sidecar of `map_leaf`): the crate and `std` aliases, and the bare `Map` / `JsonValue`
//! (R100-SCOPE-1, R101-SCOPE-3) and renamed spellings stored as a full path.

use std::borrow::Cow;

use syn::Type;
use syn::visit_mut::{self, VisitMut};

use super::{is_std_item_path, resolve_root};
use crate::parser::schema::rewrite_attribute_types;

/// Replaces the aliased root of every type path, and every bare name of `targets` (a single
/// segment) by its full path, keeping its generic arguments. The caller leaves out the names
/// a generic parameter of the item shadows (see `site::unshadowed`).
#[derive(Clone, Copy)]
pub(super) struct PathRewriter<'a> {
    /// The aliased roots, `(alias, crate or std item)`.
    pub(super) aliases: &'a [(String, String)],
    /// The bare names, and the full path each becomes.
    pub(super) targets: &'a [(String, String)],
}

impl PathRewriter<'_> {
    /// Rewrites the whole of `input`.
    ///
    /// With no name to rewrite only the attribute lists are visited: the types are what
    /// they are, but a list is stored re-spelled (its tokens one by one, a type string
    /// printed from the parsed type), and the text of an item must not depend on whether
    /// its file has an alias.
    pub(super) fn item(mut self, input: &mut syn::DeriveInput) {
        if !self.aliases.is_empty() || !self.targets.is_empty() {
            return self.visit_derive_input_mut(input);
        }
        for attrs in attribute_lists(input) {
            for attr in attrs {
                self.visit_attribute_mut(attr);
            }
        }
    }

    /// The full path a bare name of `targets` stands for, `None` for any other path.
    fn bare_target(self, type_path: &syn::TypePath) -> Option<syn::Path> {
        let path = &type_path.path;
        if self.targets.is_empty()
            || type_path.qself.is_some()
            || path.leading_colon.is_some()
            || path.segments.len() != 1
        {
            return None;
        }
        let segment = &path.segments[0];
        let name = segment.ident.to_string();
        let (_, target) = self.targets.iter().find(|(bare, _)| *bare == name)?;
        let mut path: syn::Path = syn::parse_str(target).ok()?;
        path.segments.last_mut()?.arguments = segment.arguments.clone();
        Some(path)
    }
}

impl VisitMut for PathRewriter<'_> {
    fn visit_type_path_mut(&mut self, type_path: &mut syn::TypePath) {
        if let Some(resolved) = resolve_root(&type_path.path, self.aliases) {
            // `<T as sj::Tr>::X`: `position` counts the trait path's segments, so
            // a root that grew into more segments moves it along (never shrinks:
            // a target has at least one segment).
            let grown = resolved.segments.len() - type_path.path.segments.len();
            if let Some(qself) = type_path.qself.as_mut() {
                qself.position += grown;
            }
            type_path.path = resolved;
        } else if let Some(target) = self.bare_target(type_path) {
            type_path.path = target;
        }
        visit_mut::visit_type_path_mut(self, type_path);
    }

    /// A trait bound's path (`T: sj::Trait`, `dyn sj::Trait`, `impl sj::Trait`)
    /// is not a `TypePath`, so it is resolved here; its generic arguments are
    /// visited by the default walk, and each type there goes through
    /// `visit_type_path_mut` once.
    fn visit_trait_bound_mut(&mut self, bound: &mut syn::TraitBound) {
        if let Some(resolved) = resolve_root(&bound.path, self.aliases) {
            bound.path = resolved;
        }
        visit_mut::visit_trait_bound_mut(self, bound);
    }

    /// The types a `#[schema(..)]` / `#[serde(..)]` list carries
    /// (`value_type = sj::Value`, `into = "sj::Dto"`) are stored as tokens the
    /// `vespera!` expansion re-parses, so they are rewritten like the type tree.
    fn visit_attribute_mut(&mut self, attr: &mut syn::Attribute) {
        let rewriter = *self;
        rewrite_attribute_types(std::slice::from_mut(attr), &|ty: &Type| {
            let mut ty = ty.clone();
            let mut rewriter = rewriter;
            rewriter.visit_type_mut(&mut ty);
            ty
        });
    }
}

/// The aliases of `aliases` that name a `std` / `core` item (`use
/// std::collections::HashMap as Map;`), not a crate.
pub(in crate::schema_assertions) fn std_aliases(
    aliases: &[(String, String)],
) -> Vec<(String, String)> {
    aliases
        .iter()
        .filter(|(_, target)| is_std_item_path(target))
        .cloned()
        .collect()
}

/// `ty` as the derive classifies its leaves: every root that aliases a `std` / `core` item
/// (one of `std_items`, see [`std_aliases`]) is that item's path, so the leaf walker and the
/// builtin / phantom checks read the std type (`Map<String, u8>` with `use
/// std::collections::HashMap as Map;` is walked as `HashMap<String, u8>`), and every bare
/// name of `targets` is its full path, as the stored text has it
/// (`ItemSite::name_the_files_items`). Crate aliases stay as written.
pub(in crate::schema_assertions) fn named_by_the_file<'t>(
    ty: &'t Type,
    std_items: &[(String, String)],
    targets: &[(String, String)],
) -> Cow<'t, Type> {
    if std_items.is_empty() && targets.is_empty() {
        return Cow::Borrowed(ty);
    }
    let mut named = ty.clone();
    PathRewriter {
        aliases: std_items,
        targets,
    }
    .visit_type_mut(&mut named);
    Cow::Owned(named)
}

/// The attributes of `input`, of its generic parameters, and of its variants and fields:
/// every place a derive input can carry a `#[serde(..)]` / `#[schema(..)]` list.
fn attribute_lists(input: &mut syn::DeriveInput) -> Vec<&mut Vec<syn::Attribute>> {
    let mut lists = vec![&mut input.attrs];
    lists.extend(input.generics.params.iter_mut().map(|param| match param {
        syn::GenericParam::Lifetime(param) => &mut param.attrs,
        syn::GenericParam::Type(param) => &mut param.attrs,
        syn::GenericParam::Const(param) => &mut param.attrs,
    }));
    match &mut input.data {
        syn::Data::Struct(data) => {
            lists.extend(data.fields.iter_mut().map(|field| &mut field.attrs));
        }
        syn::Data::Enum(data) => {
            for variant in &mut data.variants {
                lists.push(&mut variant.attrs);
                lists.extend(variant.fields.iter_mut().map(|field| &mut field.attrs));
            }
        }
        syn::Data::Union(data) => {
            lists.extend(data.fields.named.iter_mut().map(|field| &mut field.attrs));
        }
    }
    lists
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Without a name to rewrite, [`PathRewriter::item`] leaves an item as the full walk
    /// does: its lists are re-spelled in every place one can stand, the rest is untouched.
    #[rstest]
    #[case::structure(
        "#[schema(value_type=sj::Dto<T>)] #[serde(into=\"Dto<T>\")] #[doc=\"x\"] pub struct S<#[serde(from=\"A<u8>\")] 'a, #[schema(value_type=B<u8>)] T: Clone, #[serde(from=\"C<u8>\")] const N: usize> where T: sj::Tr { #[serde(try_from=\"D<u8>\",default)] a: Map<T>, #[schema(min_length=3)] pub b: &'a [u8; N] }"
    )]
    #[case::tuple("struct S(#[serde(from=\"A<u8>\")] u8, #[garde(from=\"B<u8>\")] u8);")]
    #[case::unit("#[serde(from=\"A<u8>\")] struct S;")]
    #[case::enumeration(
        "#[serde(tag=\"t\")] enum E { #[serde(from=\"A<u8>\")] A, B(#[schema(value_type=B<u8>)] u8), C { #[serde(from=\"C<u8>\")] c: u8 } }"
    )]
    #[case::union_type("#[serde(from=\"A<u8>\")] union U { #[serde(from=\"C<u8>\")] c: u8 }")]
    fn an_item_without_a_name_to_rewrite_is_what_the_full_walk_leaves(#[case] src: &str) {
        let written: syn::DeriveInput = syn::parse_str(src).unwrap();
        let none = PathRewriter {
            aliases: &[],
            targets: &[],
        };
        let mut shortcut = written.clone();
        none.item(&mut shortcut);
        let mut walked = written.clone();
        let mut walk = none;
        walk.visit_derive_input_mut(&mut walked);
        let print = |item: &syn::DeriveInput| quote::quote!(#item).to_string();
        assert_eq!(print(&shortcut), print(&walked));
        assert_ne!(print(&shortcut), print(&written));
    }
}
