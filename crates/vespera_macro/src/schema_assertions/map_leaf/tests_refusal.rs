//! R111-B / R111-C / R111-D: a `#[cfg]` pair of a serde_json rename and a std alias of the
//! same name is refused (the readings disagree), a serde_json glob in a nearer scope
//! shadows a module's std alias, and a module's own glob does not hide an inherited
//! crate name that the exempt glob would otherwise decide.

use syn::visit::Visit;

use super::{DeriveSite, UseCollector};

fn collect(src: &str) -> UseCollector {
    let file = syn::parse_str::<syn::File>(src).expect("the source parses");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

fn page_scopes(collector: &UseCollector) -> Vec<Vec<String>> {
    collector
        .scopes_of(&DeriveSite::named("Page"))
        .expect("the derive is declared")
}

#[rstest::rstest]
#[case::serde_rename_gated_in_either_order_pair_refuses(
    "#[cfg(test)] use serde_json::Map as M; #[cfg(not(test))] use std::collections::BTreeMap as M; pub struct Page;",
    true
)]
#[case::std_alias_first_pair_refuses(
    "#[cfg(not(test))] use std::collections::BTreeMap as M; #[cfg(test)] use serde_json::Map as M; pub struct Page;",
    true
)]
#[case::pair_of_equal_std_readings_agrees(
    "#[cfg(test)] use std::collections::BTreeMap as M; #[cfg(not(test))] use std::collections::BTreeMap as M; pub struct Page;",
    false
)]
#[case::ungated_duplicate_is_not_a_cfg_pair(
    "use serde_json::Map as M; use std::collections::BTreeMap as M; pub struct Page;",
    false
)]
#[case::a_second_gated_std_alias_of_the_pair_is_refused_once(
    "#[cfg(test)] use serde_json::Map as M; #[cfg(not(test))] use std::collections::BTreeMap as M; #[cfg(feature = \"x\")] use std::collections::HashMap as M; pub struct Page;",
    true
)]
#[case::pair_of_an_unrelated_name_is_not_refused(
    "#[cfg(test)] use serde_json::Map as M; pub struct Page;",
    false
)]
fn a_cfg_pair_of_a_serde_rename_and_a_std_alias_is_refused(
    #[case] src: &str,
    #[case] refused: bool,
) {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    let names: Vec<String> = collector
        .undecided_glob_names(&scopes)
        .into_iter()
        .map(|found| found.name)
        .collect();
    assert_eq!(names.iter().any(|name| name == "M"), refused, "{src}");
}

#[test]
fn a_block_serde_glob_shadows_the_module_std_alias() {
    let src = "use std::collections::BTreeMap as Map; pub fn block_1() { use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map<String, u8> } }";
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    let aliases = collector.crate_aliases(Some(scopes.as_slice()));
    assert!(
        !aliases.iter().any(|(alias, _)| alias == "Map"),
        "the serde_json glob of the block binds `Map` before the module's alias: {aliases:?}"
    );
    assert!(
        collector.imports_serde_json_map(Some(scopes.as_slice())),
        "{src}"
    );
}

#[test]
fn a_block_glob_of_another_crate_shadows_the_module_std_alias() {
    let src = "use std::collections::BTreeMap as Map; pub fn block_1() { use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map<String, u8> } }";
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    let aliases = collector.crate_aliases(Some(scopes.as_slice()));
    assert!(
        !aliases.iter().any(|(alias, _)| alias == "Map"),
        "a nearer glob that may bind `Map` leaves the module alias unexpanded: {aliases:?}"
    );
}

#[test]
fn a_module_std_alias_is_still_expanded_without_a_nearer_glob() {
    let src = "use std::collections::BTreeMap as Map; pub fn block_1() { #[derive(Schema)] pub struct Page { pub m: Map<String, u8> } }";
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    let aliases = collector.crate_aliases(Some(scopes.as_slice()));
    assert!(
        aliases
            .iter()
            .any(|(alias, target)| alias == "Map" && target == "std::collections::BTreeMap"),
        "{aliases:?}"
    );
}

#[test]
fn a_sea_orm_glob_does_not_hide_the_inherited_crate_map() {
    let src = "mod outer { use crate::models::Map as Map; pub mod inner { use super::*; use sea_orm::*; #[derive(Schema)] pub struct Page { pub m: Map } } }";
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    assert!(
        !collector.imports_serde_json_map(Some(scopes.as_slice())),
        "the inherited crate `Map` is not serde_json's: {src}"
    );
}
