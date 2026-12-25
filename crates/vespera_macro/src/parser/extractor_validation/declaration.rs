//! Per-declaration `Schema` status for the extractor validator.
//!
//! The validator decides whether a route-folder type is documentable from the
//! attributes of its own declaration, not from a crate-wide set of `Schema`
//! names: a `Schema` type of the same name in another module must not hide a
//! non-`Schema` type that a handler actually uses.

use std::collections::{HashMap, HashSet};

use proc_macro2::TokenTree;
use syn::{Meta, Token, ext::IdentExt, punctuated::Punctuated};

/// Whether `attrs` derive `Schema` (`Schema` or `vespera::Schema`), directly or
/// under a `cfg_attr`. A conditional derive counts as `Schema`: a false
/// "not `Schema`" would reject a documentable type, which is the worse error.
pub(super) fn declares_schema(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let Ok(list) = attr.meta.require_list() else {
            return false;
        };
        if list.path.is_ident("derive") {
            derive_names_schema(list)
        } else {
            list.path.is_ident("cfg_attr")
                && list
                    .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                    .is_ok_and(|parts| {
                        parts.iter().any(|part| {
                            part.require_list().is_ok_and(|inner| {
                                inner.path.is_ident("derive") && derive_names_schema(inner)
                            })
                        })
                    })
        }
    })
}

/// Whether the `derive(..)` list names a `Schema` derive: a path of it ends in
/// that name. The list is read off its tokens (every type of a file is asked).
fn derive_names_schema(list: &syn::MetaList) -> bool {
    let mut schema = false;
    for token in list.tokens.clone() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == ',' && schema => return true,
            TokenTree::Ident(ident) => schema = ident.unraw() == "Schema",
            _ => {}
        }
    }
    schema
}

/// The names of the structs and enums `ast` declares that do not derive
/// `Schema`. A name counts only when EVERY same-named top-level declaration
/// lacks `Schema`: without cfg evaluation, a `#[cfg]` twin that derives
/// `Schema` (the other side of `#[cfg(feature)] struct Body` / `#[cfg(not(..))]
/// struct Body`) may be the one the handler uses, so it must not be rejected.
/// A name a `use` item of the same file also binds is undecided too (any cfg):
/// `#[cfg(test)] struct Body` next to `#[cfg(not(test))] pub use ..::Body`
/// makes `Body` a `Schema` type in the build that matters.
pub(super) fn non_schema_type_names(ast: &syn::File) -> HashSet<String> {
    let mut has_schema: HashMap<String, bool> = HashMap::new();
    for item in &ast.items {
        let (ident, attrs) = match item {
            syn::Item::Struct(s) => (&s.ident, &s.attrs),
            syn::Item::Enum(e) => (&e.ident, &e.attrs),
            _ => continue,
        };
        *has_schema.entry(ident.unraw().to_string()).or_insert(false) |= declares_schema(attrs);
    }
    let use_bound = use_bound_names(ast);
    has_schema
        .into_iter()
        .filter_map(|(name, schema)| (!schema && !use_bound.contains(&name)).then_some(name))
        .collect()
}

/// The in-scope names the top-level `use` items of `ast` bind, under any cfg
/// (a leaf's name or its `as` alias; a glob binds no name).
fn use_bound_names(ast: &syn::File) -> HashSet<String> {
    let mut bound = HashSet::new();
    for item in &ast.items {
        if let syn::Item::Use(item_use) = item {
            let mut names = Vec::new();
            use_leaf_names(&item_use.tree, None, &mut names);
            bound.extend(names);
        }
    }
    bound
}

/// Push the in-scope names a use-tree binds: a leaf's name, its `as` alias, or
/// for a `self` leaf (`use a::b::{self}`) the name of the module it sits under
/// (`parent`). A glob binds no name.
pub(super) fn use_leaf_names(
    tree: &syn::UseTree,
    parent: Option<&syn::Ident>,
    out: &mut Vec<String>,
) {
    match tree {
        syn::UseTree::Path(path) => use_leaf_names(&path.tree, Some(&path.ident), out),
        syn::UseTree::Name(name) => {
            let bound = if name.ident == "self" {
                parent
            } else {
                Some(&name.ident)
            };
            out.extend(bound.map(|ident| ident.unraw().to_string()));
        }
        syn::UseTree::Rename(rename) => out.push(rename.rename.unraw().to_string()),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                use_leaf_names(item, parent, out);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

/// Whether `attrs` carry a `cfg` (or a `cfg_attr`, which may add one).
fn cfg_gated(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr| attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr"))
}

/// The names whose import from `ast` is undecided: a name a cfg-gated top-level
/// `use` binds (the build that matters may take another side of it), or a name
/// bound more than once across the top-level `use` leaves and the struct, enum
/// and type declarations of the file. Such a name cannot be pinned to one
/// declaration without cfg evaluation, so the import checks leave it alone.
pub(super) fn undecided_import_names(ast: &syn::File) -> HashSet<String> {
    let mut undecided = HashSet::new();
    let mut bindings: HashMap<String, usize> = HashMap::new();
    for item in &ast.items {
        let (names, gated) = match item {
            syn::Item::Use(item_use) => {
                let mut names = Vec::new();
                use_leaf_names(&item_use.tree, None, &mut names);
                (names, cfg_gated(&item_use.attrs))
            }
            syn::Item::Struct(s) => (vec![s.ident.unraw().to_string()], false),
            syn::Item::Enum(e) => (vec![e.ident.unraw().to_string()], false),
            syn::Item::Type(t) => (vec![t.ident.unraw().to_string()], false),
            _ => continue,
        };
        for name in names {
            if gated {
                undecided.insert(name.clone());
            }
            *bindings.entry(name).or_insert(0) += 1;
        }
    }
    undecided.extend(
        bindings
            .into_iter()
            .filter_map(|(name, count)| (count > 1).then_some(name)),
    );
    undecided
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::derive_schema("#[derive(Debug, Schema)] struct S;", true)]
    #[case::derive_qualified_schema("#[derive(vespera::Schema)] struct S;", true)]
    #[case::derive_without_schema("#[derive(Debug)] struct S;", false)]
    #[case::cfg_attr_derive_schema("#[cfg_attr(test, derive(Schema))] struct S;", true)]
    #[case::cfg_attr_without_derive("#[cfg_attr(test, allow(dead_code))] struct S;", false)]
    #[case::plain_list_attr("#[allow(dead_code)] struct S;", false)]
    #[case::name_value_attr("#[doc = \"x\"] struct S;", false)]
    #[case::path_attr("#[inline] struct S;", false)]
    fn schema_derive_is_read_from_the_declaration(#[case] src: &str, #[case] schema: bool) {
        let item: syn::ItemStruct = syn::parse_str(src).expect("struct parses");
        assert_eq!(declares_schema(&item.attrs), schema, "{src}");
    }

    #[test]
    fn non_schema_name_needs_every_same_named_declaration_to_lack_schema() {
        let ast: syn::File = syn::parse_quote! {
            #[cfg(feature = "v2")] #[derive(Schema)] pub struct Body { pub a: i32 }
            #[cfg(not(feature = "v2"))] #[derive(Deserialize)] pub struct Body { pub a: i32 }
            #[derive(Deserialize)] pub struct Plain { pub a: i32 }
            #[derive(Deserialize)] pub struct Twin { pub a: i32 }
            #[derive(Schema)] pub struct Twin2 { pub a: i32 }
            #[derive(Deserialize)] pub enum Twin { A }
        };
        assert_eq!(
            non_schema_type_names(&ast),
            HashSet::from(["Plain".to_string(), "Twin".to_string()])
        );
    }

    #[test]
    fn non_schema_names_cover_structs_and_enums_only() {
        let ast: syn::File = syn::parse_quote! {
            #[derive(Schema)] pub struct Documented { pub a: i32 }
            pub struct Plain { pub a: i32 }
            #[derive(Debug)] pub enum Kind { A }
            pub fn helper() {}
        };
        assert_eq!(
            non_schema_type_names(&ast),
            HashSet::from(["Plain".to_string(), "Kind".to_string()])
        );
    }

    #[test]
    fn a_name_the_file_imports_is_undecided_under_any_cfg() {
        // `Body` is a non-`Schema` struct only in the `cfg(test)` build; the
        // `not(test)` build imports the `Schema` one, so it is not rejected.
        // `Alias` is bound by a rename and `*` binds no name.
        let ast: syn::File = syn::parse_quote! {
            #[cfg(test)] pub struct Body { pub a: i32 }
            #[cfg(not(test))] pub use crate::routes::other::Body;
            pub use crate::models::{Renamed as Alias, *};
            pub struct Alias { pub a: i32 }
            pub struct Plain { pub a: i32 }
            pub struct Untouched { pub a: i32 }
        };
        assert_eq!(
            non_schema_type_names(&ast),
            HashSet::from(["Plain".to_string(), "Untouched".to_string()])
        );
    }

    #[test]
    fn undecided_imports_are_cfg_gated_or_bound_more_than_once() {
        // `Item` is bound by two cfg-gated uses, `Twice` by a use and a struct,
        // `Kind` by a use and a type alias, `Mode` by a use and an enum, and
        // `Renamed` by a gated rename. `Plain` and `Grouped` are bound once,
        // ungated, `v5` by a `self` leaf, and `helper` is no import at all.
        let ast: syn::File = syn::parse_quote! {
            #[cfg(feature = "v1")] use super::v1::Item;
            #[cfg(not(feature = "v1"))] use super::v2::Item;
            use super::v3::Twice;
            pub struct Twice { pub a: i32 }
            use super::v7::Kind;
            pub type Kind = u8;
            use super::v8::Mode;
            pub enum Mode { A }
            pub fn helper() {}
            use super::v4::Plain;
            use super::v5::{self, Grouped};
            #[cfg(test)] use super::v6::Gated as Renamed;
        };
        assert_eq!(
            undecided_import_names(&ast),
            HashSet::from([
                "Item".to_string(),
                "Twice".to_string(),
                "Kind".to_string(),
                "Mode".to_string(),
                "Renamed".to_string(),
            ])
        );
    }

    #[test]
    fn cfg_gated_self_leaf_binds_its_module_name() {
        let ast: syn::File = syn::parse_quote! {
            #[cfg(test)] use crate::routes::other::{self};
            use crate::routes::plain::{self};
        };
        assert_eq!(
            undecided_import_names(&ast),
            HashSet::from(["other".to_string()])
        );
    }
}
