//! The scope rules of the call-site `use` bindings (R98-M4-M1, R98-M4-H1): a
//! binding counts only in the module it sits in or in a child module that
//! glob-imports it (`use super::*;`, `use crate::*;`), and a same-named item
//! without `#[derive(Schema)]` is not the derived item.

use syn::visit::Visit;

use super::{DeriveSite, UseCollector, derives_schema};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The derive `ident` of `src` known by its name alone (no position).
fn by_name(ident: &str) -> DeriveSite {
    DeriveSite::named(ident)
}

/// The crate alias names the derive `site` of `src` sees.
fn alias_names_for(src: &str, site: &DeriveSite) -> Vec<String> {
    let collector = collect(src);
    collector
        .crate_aliases(collector.scopes_of(site).as_deref())
        .into_iter()
        .map(|(alias, _)| alias)
        .collect()
}

/// The crate alias names the derive `ident` of `src` sees, by name.
fn alias_names(src: &str, ident: &str) -> Vec<String> {
    alias_names_for(src, &by_name(ident))
}

/// Whether the bare `Map` of the derive `site` of `src` is serde_json's.
fn bare_map_import_for(src: &str, site: &DeriveSite) -> bool {
    let collector = collect(src);
    collector.imports_serde_json_map(collector.scopes_of(site).as_deref())
}

/// Whether the bare `Map` of the derive `ident` of `src` is serde_json's, by name.
fn bare_map_import(src: &str, ident: &str) -> bool {
    bare_map_import_for(src, &by_name(ident))
}

/// The derive site of the `nth` item named `ident` of `src`, at its position.
fn at_nth(src: &str, ident: &str, nth: usize) -> DeriveSite {
    let collector = collect(src);
    let at = collector
        .declared
        .iter()
        .filter(|item| item.name == ident)
        .nth(nth)
        .expect("the item is declared")
        .at;
    DeriveSite {
        name: ident.to_owned(),
        at: Some(at),
    }
}

#[rstest::rstest]
#[case::sibling_module_without_glob(
    "use std::collections::HashMap as Map;\nmod child { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::child_globs_its_parent(
    "use std::collections::HashMap as Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    true
)]
#[case::child_globs_the_crate_root(
    "use std::collections::HashMap as Map;\nmod child { use crate::*; #[derive(Schema)] pub struct Page; }",
    true
)]
#[case::grandchild_without_glob(
    "use std::collections::HashMap as Map;\nmod a { use super::*; mod b { #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::grandchild_with_a_glob_chain(
    "use std::collections::HashMap as Map;\nmod a { use super::*; mod b { use super::*; #[derive(Schema)] pub struct Page; } }",
    true
)]
#[case::grandchild_globs_the_crate_root(
    "use std::collections::HashMap as Map;\nmod a { mod b { use crate::*; #[derive(Schema)] pub struct Page; } }",
    true
)]
#[case::grandchild_globs_its_grandparent_by_super_chain(
    "use std::collections::HashMap as Map;\nmod a { mod b { use super::super::*; #[derive(Schema)] pub struct Page; } }",
    true
)]
#[case::grandchild_globs_an_ancestor_by_crate_path(
    "mod a { use std::collections::HashMap as Map; mod b { use crate::a::*; #[derive(Schema)] pub struct Page; } }",
    true
)]
#[case::ancestor_glob_reaches_the_ancestors_globs(
    "mod a { use std::collections::HashMap as Map; mod b { use crate::a::*; mod c { use super::*; #[derive(Schema)] pub struct Page; } } }",
    true
)]
#[case::self_super_glob_reaches_the_parent(
    "mod a { use std::collections::HashMap as Map; mod b { use self::super::*; #[derive(Schema)] pub struct Page; } }",
    true
)]
#[case::glob_of_a_non_ancestor_module_does_not_reach(
    "mod a { mod b { use std::collections::HashMap as Map; } mod c { use crate::a::b::*; #[derive(Schema)] pub struct Page; } }",
    false
)]
#[case::own_module(
    "mod a { use std::collections::HashMap as Map; #[derive(Schema)] pub struct Page; }",
    true
)]
#[case::the_binding_module_is_a_sibling(
    "mod a { use std::collections::HashMap as Map; }\nmod b { #[derive(Schema)] pub struct Page; }",
    false
)]
fn an_alias_is_in_scope_only_where_the_module_can_see_it(#[case] src: &str, #[case] visible: bool) {
    assert_eq!(
        alias_names(src, "Page").contains(&"Map".to_owned()),
        visible,
        "{src}"
    );
}

/// R98-M4-H1: the derive is in `v1`, so `v2`'s same-named struct (no derive)
/// does not hide `v1`'s `sj` alias, and `v1`'s alias does not reach `v2`.
#[rstest::rstest]
#[case::derive_module_keeps_its_alias(
    "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { pub struct Page; }",
    true
)]
#[case::same_name_without_derive_is_not_the_derived_item(
    "mod v1 { use vespera::serde_json as sj; pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::both_modules_derive_a_page_so_no_alias_applies_by_name(
    "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
#[case::no_derived_item_falls_back_to_the_declaring_module(
    "mod v1 { use vespera::serde_json as sj; pub struct Page; }",
    true
)]
#[case::macro_expanded_derive_sees_the_whole_file(
    "mod v1 { use vespera::serde_json as sj; }",
    true
)]
fn a_same_named_module_item_does_not_narrow_the_alias_wrongly(
    #[case] src: &str,
    #[case] visible: bool,
) {
    assert_eq!(
        alias_names(src, "Page").contains(&"sj".to_owned()),
        visible,
        "{src}"
    );
}

/// R98-M4-M1 / R98-M4-H1 for the bare `use vespera::serde_json::Map;` import.
#[rstest::rstest]
#[case::sibling_module_does_not_inherit_it(
    "use vespera::serde_json::Map;\nmod child { #[derive(Schema)] pub struct Page { pub m: Map } }",
    false
)]
#[case::child_with_a_parent_glob_inherits_it(
    "use vespera::serde_json::Map;\nmod child { use super::*; #[derive(Schema)] pub struct Page; }",
    true
)]
#[case::derive_module_import_counts_despite_a_same_named_struct_elsewhere(
    "mod v1 { use vespera::serde_json::Map; #[derive(Schema)] pub struct Page; }\nmod v2 { pub struct Page; }",
    true
)]
#[case::import_in_the_module_without_the_derive_is_not_used(
    "mod v1 { use vespera::serde_json::Map; pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    false
)]
fn bare_map_import_follows_the_derived_module(#[case] src: &str, #[case] imported: bool) {
    assert_eq!(bare_map_import(src, "Page"), imported, "{src}");
}

/// `#[derive(Schema)]` is found by its last path segment, among other derives.
#[rstest::rstest]
#[case::plain("#[derive(Schema)] struct A;", true)]
#[case::qualified("#[derive(Debug, vespera::Schema)] struct A;", true)]
#[case::other_derive("#[derive(Debug)] struct A;", false)]
#[case::not_a_derive("#[serde(rename_all = \"camelCase\")] struct A;", false)]
fn derives_schema_reads_the_derive_list(#[case] src: &str, #[case] derives: bool) {
    let item = syn::parse_str::<syn::ItemStruct>(src).expect("the item parses");
    assert_eq!(derives_schema(&item.attrs), derives, "{src}");
}

/// R98-P4-L1: nested declaring items restore the outer one when they return.
#[test]
fn with_declaring_item_restores_the_outer_item() {
    use super::{DECLARING_ITEM, with_declaring_item};
    let read = || DECLARING_ITEM.with(|current| current.borrow().clone());
    assert_eq!(read(), None);
    with_declaring_item("Outer", || {
        assert_eq!(read().as_deref(), Some("Outer"));
        with_declaring_item("Inner", || assert_eq!(read().as_deref(), Some("Inner")));
        assert_eq!(read().as_deref(), Some("Outer"));
    });
    assert_eq!(read(), None);
}

/// R99-S-1: two modules derive a `Page`. Each derive sees its own module's alias
/// through its position; the name alone is ambiguous and applies none.
#[test]
fn a_derive_at_its_own_position_sees_its_own_module() {
    let src = "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { use std::collections::HashMap as Map; #[derive(Schema)] pub struct Page; }";
    assert_eq!(alias_names_for(src, &at_nth(src, "Page", 0)), ["sj"]);
    assert_eq!(alias_names_for(src, &at_nth(src, "Page", 1)), ["Map"]);
    assert!(alias_names(src, "Page").is_empty(), "ambiguous by name");
}

/// R99-S-2: the bare `Map` of `v2`'s `Page` is `v2`'s own struct, not the
/// serde_json map `v1` imports, so `v2` gets no serde_json exemption.
#[test]
fn a_bare_map_import_stays_with_the_derive_module_by_position() {
    let src = "mod v1 { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } }\nmod v2 { pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } }";
    assert!(bare_map_import_for(src, &at_nth(src, "Page", 0)));
    assert!(!bare_map_import_for(src, &at_nth(src, "Page", 1)));
    assert!(!bare_map_import(src, "Page"), "ambiguous by name");
}

/// A name the file does not declare has no scope (a derive from a macro body or
/// another file): the caller decides what that means.
#[test]
fn a_name_the_file_does_not_declare_has_no_scope() {
    let collector = collect("use vespera::serde_json as sj;");
    assert!(collector.scopes_of(&by_name("Holder")).is_none());
}
