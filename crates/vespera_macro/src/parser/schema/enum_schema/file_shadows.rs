//! Bare type names the enum's source file rebinds to something other than
//! the std type of that name.
//!
//! `is_unambiguous_non_object` (in the parent module) classifies a bare
//! `LinkedList<T>` or `Vec<T>` as the std type by its name alone. A `use
//! graph::LinkedList;` (or a local `struct LinkedList`) makes the same name a
//! user type that serde may serialize as an object, so the derive-time check
//! must leave it alone. Only `use` bindings and declared items are considered:
//! a glob import cannot be resolved from syntax, so it does not shadow anything
//! here (the component pass still checks the schema that is actually
//! documented).

use std::collections::HashSet;

use crate::collector::test_scope::attrs_test_only;
use syn::ext::IdentExt;

/// The names `items` bind (a `use` leaf or a rename) or declare (a struct,
/// enum, union or type alias), searched through inline modules, to something
/// other than a `std` / `core` / `alloc` item of the same name.
pub(super) fn shadowed_names(items: &[syn::Item]) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_items(items, &mut names);
    names
}

/// The shadowed names of the file the derive is expanded in (empty when the
/// call site has no file, as in unit tests).
pub(super) fn call_site_file_shadows() -> HashSet<String> {
    file_shadows_at(crate::schema_macro::crate_layout::call_site_file().as_deref())
}

/// [`call_site_file_shadows`] for the file at `path` (empty when it is absent
/// or unreadable).
///
/// The names are plain data derived from the file's content, so they are kept
/// while the content is unchanged (`file_cache::derived`): every internally
/// tagged enum of a file asked for them, and each ask re-parsed the whole file.
fn file_shadows_at(path: Option<&std::path::Path>) -> HashSet<String> {
    struct FileShadows(HashSet<String>);
    path.and_then(|path| {
        crate::schema_macro::file_cache::derived(path, |content| {
            FileShadows(
                crate::schema_macro::file_cache::parse_content_shallow(content)
                    .map_or_else(HashSet::new, |file| shadowed_names(&file.items)),
            )
        })
    })
    .map_or_else(HashSet::new, |names| names.0.clone())
}

/// Items only a `cfg(test)` build has are skipped (with their inline modules):
/// the build that documents the route does not have their bindings, and
/// `result_alias` reads the file the same way.
fn collect_items(items: &[syn::Item], names: &mut HashSet<String>) {
    for item in items {
        match item {
            syn::Item::Use(item_use) if !attrs_test_only(&item_use.attrs) => {
                bindings(&item_use.tree, &mut Vec::new(), names);
            }
            syn::Item::Struct(item) if !attrs_test_only(&item.attrs) => {
                names.insert(item.ident.unraw().to_string());
            }
            syn::Item::Enum(item) if !attrs_test_only(&item.attrs) => {
                names.insert(item.ident.unraw().to_string());
            }
            syn::Item::Union(item) if !attrs_test_only(&item.attrs) => {
                names.insert(item.ident.unraw().to_string());
            }
            syn::Item::Type(item) if !attrs_test_only(&item.attrs) => {
                names.insert(item.ident.unraw().to_string());
            }
            syn::Item::Mod(item) if !attrs_test_only(&item.attrs) => {
                if let Some((_, inner)) = &item.content {
                    collect_items(inner, names);
                }
            }
            _ => {}
        }
    }
}

/// The names one `use` tree binds, `prefix` being the path segments above it.
/// A leaf bound to its std item under its own name (`use std::collections::
/// LinkedList;`) shadows nothing.
fn bindings(tree: &syn::UseTree, prefix: &mut Vec<String>, names: &mut HashSet<String>) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.unraw().to_string());
            bindings(&path.tree, prefix, names);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            if !is_std_path(prefix) {
                names.insert(name.ident.unraw().to_string());
            }
        }
        syn::UseTree::Rename(rename) => {
            let same_std_item =
                is_std_path(prefix) && rename.rename.unraw() == rename.ident.unraw();
            if !same_std_item {
                names.insert(rename.rename.unraw().to_string());
            }
        }
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                bindings(tree, prefix, names);
            }
        }
    }
}

fn is_std_path(prefix: &[String]) -> bool {
    prefix
        .first()
        .is_some_and(|root| matches!(root.as_str(), "std" | "core" | "alloc"))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn shadows(src: &str) -> Vec<String> {
        let file: syn::File = syn::parse_str(src).unwrap();
        let mut names: Vec<String> = shadowed_names(&file.items).into_iter().collect();
        names.sort();
        names
    }

    #[rstest]
    #[case::user_use("use graph::LinkedList;", &["LinkedList"])]
    #[case::std_use("use std::collections::LinkedList;", &[])]
    #[case::core_use("use core::option::Option;", &[])]
    #[case::std_rename_to_other_name("use std::vec::Vec as Items;", &["Items"])]
    #[case::std_rename_to_std_name("use std::collections::HashMap as HashSet;", &["HashSet"])]
    #[case::same_name_rename("use std::vec::Vec as Vec;", &[])]
    #[case::group("use {graph::Vec, std::boxed::Box};", &["Vec"])]
    #[case::std_group("use std::{collections::{BTreeSet, HashSet}, rc::Rc};", &[])]
    #[case::glob_is_not_resolved("use graph::*;", &[])]
    #[case::local_struct("struct VecDeque;", &["VecDeque"])]
    #[case::local_alias("type Cow = u8;", &["Cow"])]
    #[case::inline_module("mod a { use other::Box; }", &["Box"])]
    #[case::module_without_body("mod a;", &[])]
    #[case::local_enum("enum Cow { A }", &["Cow"])]
    #[case::local_union("union Slot { a: u8 }", &["Slot"])]
    // A raw declaration or binding (`r#Vec`) is the name `Vec` (R59-P5-L5).
    #[case::raw_local_struct("struct r#Vec { pub len: u32 }", &["Vec"])]
    #[case::raw_user_use("use graph::r#LinkedList;", &["LinkedList"])]
    #[case::raw_std_path_is_still_std("use r#std::collections::LinkedList;", &[])]
    #[case::other_items_declare_nothing("fn helper() {}", &[])]
    #[case::cfg_test_use("#[cfg(test)] use graph::Vec;", &[])]
    #[case::cfg_test_struct("#[cfg(test)] struct VecDeque;", &[])]
    #[case::cfg_test_module("#[cfg(test)] mod tests { use graph::Box; }", &[])]
    #[case::cfg_not_test_use("#[cfg(not(test))] use graph::Vec;", &["Vec"])]
    fn bound_or_declared_names(#[case] src: &str, #[case] expected: &[&str]) {
        assert_eq!(shadows(src), expected);
    }

    /// The derive's source file is read (shallowly) for its `use` bindings;
    /// no file, or one that cannot be read, shadows nothing.
    #[test]
    fn source_file_shadows_come_from_the_file_on_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "use graph::LinkedList;\nstruct Vec;\n").unwrap();
        let mut names: Vec<String> = file_shadows_at(Some(&path)).into_iter().collect();
        names.sort();
        assert_eq!(names, ["LinkedList", "Vec"]);
        assert!(file_shadows_at(None).is_empty());
        assert!(file_shadows_at(Some(&dir.path().join("missing.rs"))).is_empty());
        // A file that does not parse shadows nothing.
        let broken = dir.path().join("broken.rs");
        std::fs::write(&broken, "struct {").unwrap();
        assert!(file_shadows_at(Some(&broken)).is_empty());
    }

    /// The names are derived once per content version: asking again for an
    /// unchanged file parses nothing.
    #[test]
    fn source_file_shadows_are_kept_while_the_file_is_unchanged() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "use graph::LinkedList;\n").unwrap();
        let first = file_shadows_at(Some(&path));
        let computes = crate::schema_macro::file_cache::derived_computes();
        assert_eq!(file_shadows_at(Some(&path)), first);
        assert_eq!(
            crate::schema_macro::file_cache::derived_computes(),
            computes
        );
    }
}
