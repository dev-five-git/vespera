//! The scope rules of the call-site `use` bindings (R98-M4-M1, R98-M4-H1): a
//! binding counts only in the module it sits in or in a child module that
//! glob-imports it (`use super::*;`, `use crate::*;`), and a same-named item
//! without `#[derive(Schema)]` is not the derived item.

use syn::visit::Visit;

use super::{UseCollector, derives_schema};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The crate alias names the derive `ident` of `src` sees.
fn alias_names(src: &str, ident: &str) -> Vec<String> {
    let collector = collect(src);
    collector
        .crate_aliases(&collector.scopes_of(ident))
        .into_iter()
        .map(|(alias, _)| alias)
        .collect()
}

/// Whether the bare `Map` of the derive `ident` of `src` is serde_json's.
fn bare_map_import(src: &str, ident: &str) -> bool {
    let collector = collect(src);
    collector.imports_serde_json_map(&collector.scopes_of(ident))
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
#[case::both_modules_derive_a_page_so_either_alias_applies(
    "mod v1 { use vespera::serde_json as sj; #[derive(Schema)] pub struct Page; }\nmod v2 { #[derive(Schema)] pub struct Page; }",
    true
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
