//! Block-scoped lookup of a bare name (R104-MLF-1, R104-MLF-2): a derive sees the
//! items and imports of its own innermost scope first, then each enclosing block up
//! to its named module, and a named `mod` is a boundary that stops the walk. A
//! same-named item or explicit import of a nearer scope shadows an outer binding.

use syn::visit::Visit;

use super::{DeriveSite, UseCollector, resolve_file_aliases};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The scope chain of the derive `Page` of `src`, outermost first.
fn page_scopes(collector: &UseCollector) -> Vec<Vec<String>> {
    collector
        .scopes_of(&DeriveSite::named("Page"))
        .expect("the derive is declared")
}

/// Whether the bare `Map` of the derive `Page` of `src` is serde_json's.
fn bare_map_of_page(src: &str) -> bool {
    let collector = collect(src);
    collector.binds_bare_map(&page_scopes(&collector))
}

/// The crate alias names the derive `Page` of `src` sees.
fn alias_names_of_page(src: &str) -> Vec<String> {
    let collector = collect(src);
    collector
        .crate_aliases(Some(page_scopes(&collector).as_slice()))
        .into_iter()
        .map(|(alias, _)| alias)
        .collect()
}

/// The full path a bare `JsonValue` of the derive `Page` of `src` stands for.
fn json_value_target_of_page(src: &str) -> Option<String> {
    let collector = collect(src);
    collector
        .bare_json_value_target(&page_scopes(&collector))
        .map(|path| quote::quote!(#path).to_string().replace(' ', ""))
}

/// The names the derive `Page` of `src` inherits through its innermost module's globs.
fn inherited_of_page(src: &str) -> Vec<(String, String)> {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    collector
        .inherited_aliases(scopes.last().expect("a scope"))
        .into_iter()
        .map(|found| (found.name, found.target))
        .collect()
}

#[rstest::rstest]
#[case::inner_module_item_shadows_the_enclosing_import(
    "mod api { use serde_json::Map; pub fn build() { mod inner { pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } } }",
    false
)]
#[case::named_module_is_a_boundary_for_the_enclosing_import(
    "mod api { use serde_json::Map; pub fn build() { mod inner { #[derive(Schema)] pub struct Page { pub m: Map } } } }",
    false
)]
#[case::block_sees_its_modules_import(
    "mod api { use serde_json::Map; pub fn build() { #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
#[case::item_of_the_block_shadows_the_module_import(
    "mod api { use serde_json::Map; pub fn f() { #[derive(Schema)] pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::block_import_shadows_the_module_import(
    "mod api { use serde_json::Map; pub fn f() { use crate::models::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::block_serde_import_shadows_the_module_import(
    "mod api { use crate::models::Map; pub fn f() { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
#[case::block_serde_glob_binds_the_bare_map(
    "mod api { pub fn f() { use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
fn a_bare_map_is_the_innermost_scope_binding(#[case] src: &str, #[case] binds: bool) {
    assert_eq!(bare_map_of_page(src), binds, "{src}");
}

#[rstest::rstest]
#[case::block_item_shadows_the_module_alias(
    "mod api { use std::collections::BTreeMap as Map; pub fn f() { #[derive(Schema)] pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::module_alias_without_a_shadow_applies(
    "mod api { use std::collections::BTreeMap as Map; pub fn f() { #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
fn a_module_alias_yields_to_a_nearer_block_item(#[case] src: &str, #[case] applies: bool) {
    assert_eq!(
        alias_names_of_page(src).contains(&"Map".to_owned()),
        applies,
        "{src}"
    );
}

#[rstest::rstest]
#[case::block_item_shadows_the_module_json_value(
    "mod api { use sea_orm::JsonValue; pub fn f() { pub struct JsonValue { pub y: u8 } #[derive(Schema)] pub struct Page { pub v: JsonValue } } }",
    None
)]
#[case::module_json_value_without_a_shadow(
    "mod api { use sea_orm::JsonValue; pub fn f() { #[derive(Schema)] pub struct Page { pub v: JsonValue } } }",
    Some("sea_orm::JsonValue")
)]
fn a_module_json_value_yields_to_a_nearer_block_item(
    #[case] src: &str,
    #[case] target: Option<&str>,
) {
    assert_eq!(json_value_target_of_page(src).as_deref(), target, "{src}");
}

/// A `use super::*;` in a nested module brings its parent's serde_json `Map` in:
/// the glob's target is the parent module, past the block the parent's fn sits in.
#[test]
fn a_super_glob_of_a_module_in_a_block_inherits_the_parent_module() {
    let src = "mod api { use serde_json::Map; pub fn build() { mod inner { use super::*; #[derive(Schema)] pub struct Page { pub m: Map } } } }";
    assert_eq!(
        inherited_of_page(src),
        vec![("Map".to_owned(), "serde_json::Map".to_owned())],
        "{src}"
    );
}

/// The stored text of a derive whose bare `Map` a nearer item of its own module
/// shadows keeps the bare name (no `vespera::serde_json::Map` pre-resolution).
/// The last two cases (`decide_guard_`) are `decide()` regression guards: a block-local
/// binding decides the stored text whatever the module's cfg pair says. They pass without
/// the R107-MLF-1 fix, which is not what they test.
#[rstest::rstest]
#[case::inner_module_item_shadows_the_enclosing_import(
    "mod api { use serde_json::Map; pub fn build() { mod inner { pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } } }",
    false
)]
#[case::block_item_shadows_the_module_import(
    "mod api { use serde_json::Map; pub fn f() { #[derive(Schema)] pub struct Map { pub x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::block_sees_its_modules_import(
    "mod api { use serde_json::Map; pub fn build() { #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
#[case::decide_guard_block_crate_import_past_a_module_cfg_pair(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; pub fn f() { use crate::other::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::decide_guard_block_serde_import_past_a_module_gated_crate_import(
    "mod api { #[cfg(not(test))] use crate::models::Map; pub fn f() { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
fn a_stored_derive_text_is_pre_resolved_as_its_scope_binds_it(
    #[case] src: &str,
    #[case] pre_resolved: bool,
) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("scope_module.rs");
    std::fs::write(&file, src).unwrap();
    let mut input: syn::DeriveInput =
        syn::parse_str("struct Page { pub m: Map }").expect("valid struct");
    resolve_file_aliases(&mut input, Some(&file));
    let stored = quote::quote!(#input).to_string().replace(' ', "");
    assert_eq!(
        stored.contains("vespera::serde_json::Map"),
        pre_resolved,
        "{src}\n{stored}"
    );
}

/// A macro-expanded derive has no scope (`None`): the file-wide view reads every
/// binding and shadows nothing, so a SeaORM `JsonValue` of any module counts.
#[rstest::rstest]
#[case::sea_orm_import_in_a_block("fn f() { use sea_orm::JsonValue; }", true)]
#[case::sea_orm_glob_in_a_module("mod db { use sea_orm::*; }", true)]
#[case::crate_import_only("use crate::models::JsonValue;", false)]
fn a_file_wide_view_reads_every_json_value_binding(#[case] src: &str, #[case] imports: bool) {
    assert_eq!(collect(src).imports_json_value(None), imports, "{src}");
}

/// A glob of another crate nearer than the serde_json / SeaORM binding may bring its
/// own `Map` / `JsonValue`, which rustc would prefer: vespera cannot tell, so the
/// name is left bare (R104-MLF-2). An explicit import in the same scope still wins.
#[rstest::rstest]
#[case::nearer_crate_glob_leaves_the_serde_map_bare(
    "mod api { use serde_json::Map; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::same_scope_explicit_serde_map_beats_the_crate_glob(
    "mod api { use crate::models::*; use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } }",
    true
)]
fn a_nearer_crate_glob_leaves_the_bare_map_undecided(#[case] src: &str, #[case] binds: bool) {
    assert_eq!(bare_map_of_page(src), binds, "{src}");
}

#[test]
fn a_nearer_crate_glob_leaves_the_bare_json_value_undecided() {
    let src = "mod api { use sea_orm::JsonValue; pub fn f() { use crate::models::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } } }";
    assert_eq!(json_value_target_of_page(src), None, "{src}");
}

/// R107-MLF-1: a nearer ungated explicit binding decides the bare name in every build,
/// so a module's `#[cfg]` twin pair beyond it does not make the name undecided. The
/// walk is innermost-first (as `decide` is): a gated member of the deciding scope or an
/// inner one still refuses.
#[rstest::rstest]
#[case::block_crate_import_shadows_the_module_pair(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; pub fn f() { use crate::other::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    &[]
)]
#[case::block_serde_import_beside_a_module_gated_crate_import(
    "mod api { #[cfg(not(test))] use crate::models::Map; pub fn f() { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    &[]
)]
#[case::gated_serde_in_a_block_beside_a_module_crate_import(
    "mod api { use crate::models::Map; pub fn f() { #[cfg(test)] use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    &["Map"]
)]
fn a_nearer_ungated_binding_decides_past_a_module_cfg_pair(
    #[case] src: &str,
    #[case] names: &[&str],
) {
    let collector = collect(src);
    let found: Vec<String> = collector
        .undecided_glob_names(&page_scopes(&collector))
        .into_iter()
        .map(|name| name.name)
        .collect();
    assert_eq!(found, names, "{src}");
}

/// `decide()` regression guard (not the R107-MLF-1 fix, which these pass without): the
/// block-local `Map` decides the bare name as the innermost binding does: a crate import
/// stays asserted (not serde_json), a serde_json import is pre-resolved, whatever the
/// module's cfg twin pair says.
#[rstest::rstest]
#[case::decide_guard_block_crate_import_is_not_serde(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; pub fn f() { use crate::other::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    false
)]
#[case::decide_guard_block_serde_import_is_serde(
    "mod api { #[cfg(not(test))] use crate::models::Map; pub fn f() { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    true
)]
fn decide_guard_a_block_binding_decides_the_bare_map_past_a_module_cfg_pair(
    #[case] src: &str,
    #[case] binds: bool,
) {
    assert_eq!(bare_map_of_page(src), binds, "{src}");
}
