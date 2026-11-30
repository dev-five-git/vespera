//! Per-declaration `Schema` status for the extractor validator.
//!
//! The validator decides whether a route-folder type is documentable from the
//! attributes of its own declaration, not from a crate-wide set of `Schema`
//! names: a `Schema` type of the same name in another module must not hide a
//! non-`Schema` type that a handler actually uses.

use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use syn::{Meta, Token, punctuated::Punctuated};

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
        } else if list.path.is_ident("cfg_attr") {
            list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|parts| {
                    parts.iter().any(|part| {
                        part.require_list().is_ok_and(|inner| {
                            inner.path.is_ident("derive") && derive_names_schema(inner)
                        })
                    })
                })
        } else {
            false
        }
    })
}

/// Whether the `derive(..)` list names a `Schema` derive.
fn derive_names_schema(list: &syn::MetaList) -> bool {
    list.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
        .is_ok_and(|paths| {
            paths.iter().any(|path| {
                path.segments
                    .last()
                    .is_some_and(|segment| segment.ident.unraw() == "Schema")
            })
        })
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
    fn collect(tree: &syn::UseTree, out: &mut HashSet<String>) {
        match tree {
            syn::UseTree::Path(path) => collect(&path.tree, out),
            syn::UseTree::Name(name) => {
                out.insert(name.ident.unraw().to_string());
            }
            syn::UseTree::Rename(rename) => {
                out.insert(rename.rename.unraw().to_string());
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    collect(item, out);
                }
            }
            syn::UseTree::Glob(_) => {}
        }
    }
    let mut bound = HashSet::new();
    for item in &ast.items {
        if let syn::Item::Use(item_use) = item {
            collect(&item_use.tree, &mut bound);
        }
    }
    bound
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
}
