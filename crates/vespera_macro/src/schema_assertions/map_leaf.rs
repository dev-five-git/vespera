//! `serde_json::Map` leaves of the Schema assertions (sidecar of
//! `schema_assertions`).

use std::cell::LazyCell;
use std::path::Path;

use syn::Type;
use syn::visit::Visit;

use crate::schema_macro::file_cache;

/// Whether the call-site file imports `Map` from serde_json, read on first use
/// (a derive without a bare `Map` leaf reads no file).
pub(super) type BareMapImport = LazyCell<bool, fn() -> bool>;

/// The lazy [`BareMapImport`] of one derive.
pub(super) fn bare_map_import() -> BareMapImport {
    LazyCell::new(call_site_imports_serde_json_map)
}

/// `serde_json::Map` (any path through a `serde_json` segment, `vespera`
/// re-export and the `serde_json::map::Map` module path included): documented
/// as a JSON object by the type-schema conversion, so it is exempt like the
/// `Value` leaf. A bare `Map` is that type only when the call-site file
/// imports it from serde_json (`use serde_json::Map;`, possibly inside a
/// `{..}` group or an inline module): otherwise it is a user type of that name
/// and keeps its `Schema` assertion (a forgotten derive is a build break, not a
/// silent `{"type": "object"}`).
pub(super) fn is_serde_json_map_leaf(ty: &Type, bare_map: &BareMapImport) -> bool {
    let Type::Path(type_path) = ty else {
        return false;
    };
    let segments = &type_path.path.segments;
    if segments.last().is_none_or(|last| last.ident != "Map") {
        return false;
    }
    if segments.len() == 1 {
        **bare_map
    } else {
        segments
            .iter()
            .rev()
            .skip(1)
            .any(|segment| segment.ident == "serde_json")
    }
}

/// Whether the file the derive is expanded in imports `Map` from serde_json.
fn call_site_imports_serde_json_map() -> bool {
    let file = proc_macro2::Span::call_site().local_file();
    imports_serde_json_map_at(file.as_deref())
}

/// [`call_site_imports_serde_json_map`] for the file at `path` (`None`: no
/// file is known, as in a unit test, so nothing is imported).
pub(super) fn imports_serde_json_map_at(path: Option<&Path>) -> bool {
    path.and_then(file_cache::get_parsed_file)
        .is_some_and(|file| file_imports_serde_json_map(&file))
}

/// Whether the file may bind the name `Map` to serde_json's, in any `use` or
/// `extern crate` item at any depth (inline modules, fn and block bodies
/// included).
///
/// A glob (`use x::*;`) counts: a prelude re-exports `Map` through one that
/// the scanner cannot follow, so globs stay lenient. A renamed import
/// (`use serde_json::Map as Json;`) does not count: that spelling is not the
/// bare `Map` leaf. A crate alias (`use serde_json as sj;`, `extern crate
/// serde_json as sj;`) makes a `sj::Map` import a serde_json one.
fn file_imports_serde_json_map(file: &syn::File) -> bool {
    let mut collector = UseCollector::default();
    collector.visit_file(file);
    collector.imports_serde_json_map()
}

/// What one `use` / `extern crate` binding brings into scope.
enum Binding {
    /// `a::b` binds `b`.
    Name(String),
    /// `a::b as c` binds `c`; `name` is the original last segment.
    Rename { name: String, alias: String },
    /// `a::*`.
    Glob,
}

/// Every binding of a file, with the path segments above it.
#[derive(Default)]
struct UseCollector {
    bindings: Vec<(Vec<String>, Binding)>,
}

impl UseCollector {
    fn imports_serde_json_map(&self) -> bool {
        let mut serde_json_names = vec!["serde_json"];
        serde_json_names.extend(
            self.bindings
                .iter()
                .filter_map(|(_, binding)| match binding {
                    Binding::Rename { name, alias } if name == "serde_json" => Some(alias.as_str()),
                    _ => None,
                }),
        );
        self.bindings.iter().any(|(path, binding)| match binding {
            Binding::Glob => true,
            Binding::Name(name) => {
                name == "Map"
                    && path
                        .iter()
                        .any(|segment| serde_json_names.contains(&segment.as_str()))
            }
            Binding::Rename { .. } => false,
        })
    }
}

impl<'ast> Visit<'ast> for UseCollector {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        flatten_use_tree(&item.tree, &mut Vec::new(), &mut self.bindings);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        if let Some((_, alias)) = &item.rename {
            self.bindings.push((
                Vec::new(),
                Binding::Rename {
                    name: item.ident.to_string(),
                    alias: alias.to_string(),
                },
            ));
        }
    }
}

/// Appends every binding of `tree` to `out`, each with the segments above it
/// (`prefix` is the segments above `tree` and is restored on return).
fn flatten_use_tree(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, Binding)>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            flatten_use_tree(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            out.push((prefix.clone(), Binding::Name(name.ident.to_string())));
        }
        syn::UseTree::Rename(rename) => out.push((
            prefix.clone(),
            Binding::Rename {
                // `a::{self as b}` renames the module `a` itself.
                name: if rename.ident == "self" {
                    prefix.last().cloned().unwrap_or_else(|| "self".to_string())
                } else {
                    rename.ident.to_string()
                },
                alias: rename.rename.to_string(),
            },
        )),
        syn::UseTree::Glob(_) => out.push((prefix.clone(), Binding::Glob)),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                flatten_use_tree(tree, prefix, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn parse_ty(src: &str) -> Type {
        syn::parse_str::<Type>(src).expect("valid type")
    }

    /// A lazy import that must never be read: qualified spellings decide alone.
    fn unread() -> BareMapImport {
        LazyCell::new(|| panic!("a qualified path does not read the file"))
    }

    fn imported() -> BareMapImport {
        LazyCell::new(|| true)
    }

    fn not_imported() -> BareMapImport {
        LazyCell::new(|| false)
    }

    #[test]
    fn serde_json_map_is_exempt_through_any_serde_json_path() {
        let unread = unread();
        assert!(is_serde_json_map_leaf(
            &parse_ty("serde_json::Map<String, u8>"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("vespera::serde_json::Map<String, serde_json::Value>"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("::serde_json::Map"),
            &unread
        ));
        assert!(is_serde_json_map_leaf(
            &parse_ty("serde_json::map::Map<String, u8>"),
            &unread
        ));
        assert!(!is_serde_json_map_leaf(&parse_ty("foo::Map"), &unread));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("&serde_json::Map"),
            &unread
        ));
    }

    #[test]
    fn bare_map_is_exempt_only_when_the_file_imports_it() {
        assert!(is_serde_json_map_leaf(
            &parse_ty("Map<String, u8>"),
            &imported()
        ));
        assert!(!is_serde_json_map_leaf(
            &parse_ty("Map<String, u8>"),
            &not_imported()
        ));
    }

    #[test]
    fn bare_map_import_reads_no_file_without_a_call_site() {
        // Unit tests have no call-site file, so no import is found.
        assert!(!*bare_map_import());
    }

    #[rstest]
    #[case::plain("use serde_json::Map;", true)]
    #[case::group("use serde_json::{Map, Value};", true)]
    #[case::re_export("use vespera::serde_json::Map;", true)]
    #[case::leading_colons("use ::serde_json::Map;", true)]
    #[case::inline_module("mod models { use serde_json::Map; }", true)]
    #[case::user_map("use crate::game::Map;", false)]
    #[case::other_name_from_serde_json("use serde_json::Value;", false)]
    #[case::renamed("use serde_json::Map as Json;", false)]
    #[case::renamed_value_as_map("use serde_json::Value as Map;", false)]
    #[case::glob("use serde_json::*;", true)]
    #[case::glob_of_user_prelude("use crate::prelude::*;", true)]
    #[case::prelude_re_export("mod prelude { pub use serde_json::Map; }", true)]
    #[case::crate_alias("use serde_json as sj; use sj::Map;", true)]
    #[case::self_alias_in_group("use serde_json::{self as sj}; use sj::Map;", true)]
    #[case::self_alias_of_re_export("use vespera::serde_json::{self as sj}; use sj::Map;", true)]
    #[case::re_exported_crate_alias("use vespera::serde_json as sj; use sj::Map;", true)]
    #[case::extern_crate_alias("extern crate serde_json as sj; use sj::Map;", true)]
    #[case::crate_alias_of_other_name("use serde_json as sj; use sj::Value;", false)]
    #[case::unknown_alias("use sj::Map;", false)]
    #[case::extern_crate_without_alias("extern crate serde_json;", false)]
    #[case::fn_body("fn build() { use serde_json::Map; }", true)]
    #[case::block_body("fn build() { { use serde_json::Map; } }", true)]
    #[case::declared_out_of_line("mod models;", false)]
    #[case::not_a_use("struct Map;", false)]
    fn import_of_map_from_serde_json(#[case] src: &str, #[case] imports: bool) {
        let file: syn::File = syn::parse_str(src).expect("valid file");
        assert_eq!(file_imports_serde_json_map(&file), imports, "{src}");
    }

    #[test]
    fn call_site_file_is_read_for_its_import() {
        let dir = std::env::temp_dir();
        let serde_file = dir.join(format!("vespera-map-leaf-{}-serde.rs", std::process::id()));
        let user_file = dir.join(format!("vespera-map-leaf-{}-user.rs", std::process::id()));
        std::fs::write(&serde_file, "use serde_json::Map;\n").unwrap();
        std::fs::write(&user_file, "use crate::game::Map;\n").unwrap();
        assert!(imports_serde_json_map_at(Some(&serde_file)));
        assert!(!imports_serde_json_map_at(Some(&user_file)));
        assert!(!imports_serde_json_map_at(Some(&dir.join("missing.rs"))));
        assert!(!imports_serde_json_map_at(None));
        std::fs::remove_file(&serde_file).unwrap();
        std::fs::remove_file(&user_file).unwrap();
    }
}
