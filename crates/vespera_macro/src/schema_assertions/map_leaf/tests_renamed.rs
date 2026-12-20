//! Renamed serde_json / SeaORM leaves (`use serde_json::Map as M;`, `use serde_json::Value as
//! V;`, `use sea_orm::JsonValue as J;`): the derive's scopes decide each renamed name by the
//! same innermost-first rule as the bare `Map` / `JsonValue`, and a name a `#[cfg]` leaves
//! undecided is left as written (it keeps its assertion, see `unrewritten_names`).

use syn::visit::Visit;

use super::{DeriveSite, UseCollector, unrewritten_names};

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

/// The renamed names the derive `Page` of `src` is decided to, with their full paths.
fn renamed_of_page(src: &str) -> Vec<(String, String)> {
    let collector = collect(src);
    collector
        .renamed_exempt_leaves(&page_scopes(&collector))
        .into_iter()
        .map(|(name, path)| (name, quote::quote!(#path).to_string().replace(' ', "")))
        .collect()
}

/// The names the derive `Page` of `src` leaves as written (refused or undecided).
fn unrewritten_of_page(src: &str) -> Vec<String> {
    let collector = collect(src);
    let mut names: Vec<String> = unrewritten_names(&collector, &page_scopes(&collector))
        .iter()
        .cloned()
        .collect();
    names.sort();
    names
}

/// The bare names the derive `Page` of `src` inherits or leaves undecided through its
/// `#[cfg]`s, as `inherited_names` reads them.
fn undecided_bare_of_page(src: &str) -> Vec<String> {
    let collector = collect(src);
    collector
        .undecided_glob_names(&page_scopes(&collector))
        .into_iter()
        .map(|found| found.name)
        .collect()
}

#[rstest::rstest]
#[case::serde_map_rename(
    "use serde_json::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[("M", "vespera::serde_json::Map")]
)]
#[case::serde_map_group_rename(
    "use serde_json::{Map as M}; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[("M", "vespera::serde_json::Map")]
)]
#[case::serde_map_module_path_rename(
    "use serde_json::map::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[("M", "vespera::serde_json::Map")]
)]
#[case::serde_value_rename(
    "use serde_json::Value as V; #[derive(Schema)] pub struct Page { pub v: V }",
    &[("V", "vespera::serde_json::Value")]
)]
#[case::serde_value_under_the_json_value_name(
    "use serde_json::Value as J; #[derive(Schema)] pub struct Page { pub v: J }",
    &[("J", "vespera::serde_json::Value")]
)]
#[case::sea_orm_json_value_rename(
    "use sea_orm::JsonValue as J; #[derive(Schema)] pub struct Page { pub v: J }",
    &[("J", "sea_orm::JsonValue")]
)]
#[case::crate_rename_stays_a_user_type(
    "use crate::models::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[]
)]
#[case::std_rename_stays_a_user_type(
    "use std::collections::BTreeMap as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[]
)]
#[case::item_of_the_derive_module_shadows_an_outer_rename(
    "use serde_json::Map as M; mod inner { pub struct M; #[derive(Schema)] pub struct Page { pub m: M } }",
    &[]
)]
#[case::rename_of_a_nearer_scope_shadows_the_outer_one(
    "use serde_json::Map as M; mod inner { use crate::models::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> } }",
    &[]
)]
#[case::block_rename_is_seen_by_the_block_derive(
    "mod api { fn build() { use serde_json::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> } } }",
    &[("M", "vespera::serde_json::Map")]
)]
#[case::rename_of_an_inline_module_reached_by_a_glob(
    "mod models { pub use serde_json::Map as M; } use crate::models::*; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[("M", "vespera::serde_json::Map")]
)]
#[case::rename_of_a_module_no_glob_reaches_stays_loose(
    "mod models { pub use serde_json::Map as M; } #[derive(Schema)] pub struct Page { pub m: M<String, u8> }",
    &[]
)]
fn renamed_leaves_are_decided_innermost_first(
    #[case] src: &str,
    #[case] expected: &[(&str, &str)],
) {
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(name, path)| ((*name).to_owned(), (*path).to_owned()))
        .collect();
    assert_eq!(renamed_of_page(src), expected, "{src}");
}

#[rstest::rstest]
#[case::cfg_gated_serde_rename_alone_is_decided(
    "#[cfg(test)] use serde_json::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }"
)]
#[case::gated_serde_rename_over_an_ungated_one_with_the_same_meaning(
    "use serde_json::Map as M; mod inner { #[cfg(test)] use serde_json::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> } }"
)]
fn a_cfg_that_keeps_one_reading_is_decided(#[case] src: &str) {
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    assert!(
        unrewritten_names(&collector, &scopes).is_empty(),
        "{src}: {:?}",
        unrewritten_of_page(src)
    );
}

#[rstest::rstest]
#[case::gated_serde_and_gated_crate_rename_differ(
    "#[cfg(test)] use serde_json::Map as M; #[cfg(not(test))] use crate::models::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }"
)]
#[case::gated_serde_rename_beside_a_crate_glob_of_the_scope(
    "mod inner { fn block_1() { #[cfg(test)] use serde_json::Map as M; #[cfg(not(test))] use crate::models::*; #[derive(Schema)] pub struct Page { pub m: M<String, u8> } } pub use serde_json::Map as M; }"
)]
fn a_cfg_that_changes_the_reading_leaves_the_name_as_written(#[case] src: &str) {
    assert!(
        unrewritten_of_page(src).contains(&"M".to_owned()),
        "{src}: {:?}",
        unrewritten_of_page(src)
    );
}

/// The bare `Map` a `#[cfg(test)]` serde_json import and a `#[cfg(not(test))]` crate glob
/// of one block bind differently in the two builds, while an outer module's serde_json
/// import shadows nothing of the block: the bare name is undecided (refused), not exempt.
#[test]
fn a_gated_serde_map_beside_a_crate_glob_is_undecided() {
    let src = "mod case_0 { mod inner { fn block_1() { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::*; #[derive(Schema)] pub struct Page { pub m: Map<String, u8> } } pub use serde_json::Map; } }";
    assert!(
        undecided_bare_of_page(src).contains(&"Map".to_owned()),
        "{:?}",
        undecided_bare_of_page(src)
    );
}

/// A module's own serde_json `Map` with no `#[cfg]` in play is decided and not undecided.
#[test]
fn an_ungated_serde_map_in_the_derive_module_is_not_undecided() {
    let src = "use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map<String, u8> }";
    assert!(!undecided_bare_of_page(src).contains(&"Map".to_owned()));
}

/// The bare names the derive `Page` of `src` is rewritten to (see `bare_targets`).
fn rewritten_names_of_page(src: &str) -> Vec<String> {
    let collector = collect(src);
    super::bare_targets(&collector, &page_scopes(&collector))
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// A renamed name a `#[cfg]` leaves undecided keeps its spelling in the stored derive text
/// (so its assertion stays), while a decided one is rewritten.
#[test]
fn an_undecided_rename_is_not_rewritten_and_a_decided_one_is_rewritten() {
    let undecided = "#[cfg(test)] use serde_json::Map as M; #[cfg(not(test))] use crate::models::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }";
    assert!(!rewritten_names_of_page(undecided).contains(&"M".to_owned()));
    let decided =
        "use serde_json::Map as M; #[derive(Schema)] pub struct Page { pub m: M<String, u8> }";
    assert_eq!(rewritten_names_of_page(decided), vec!["M".to_owned()]);
}

/// The per-scopes answers are worked out once per file version: asking again for the
/// same scopes hands back the first answer (the same allocation), another set of scopes
/// gets its own, and both equal what an uncached walk reads.
#[test]
fn scope_answers_are_worked_out_once_per_scopes() {
    let src = "mod a { use std::collections::BTreeMap as Map; mod b { use super::*; #[derive(Schema)] pub struct Page { pub m: Map<String, u8> } } }";
    let collector = collect(src);
    let scopes = page_scopes(&collector);
    let first = unrewritten_names(&collector, &scopes);
    assert!(std::rc::Rc::ptr_eq(
        &first,
        &unrewritten_names(&collector, &scopes)
    ));
    assert!(first.contains("Map"));
    let compute = || super::scopes_inherited(&collector, &scopes);
    let inherited = collector.memo.inherited(&scopes, compute);
    let again = collector
        .memo
        .inherited(&scopes, || unreachable!("served from the memo"));
    assert!(std::rc::Rc::ptr_eq(&inherited, &again));
    let names: Vec<&str> = inherited.iter().map(|found| found.name.as_str()).collect();
    assert_eq!(names, ["Map"]);
    // Other scopes are not served the first answer.
    let other = collector
        .memo
        .inherited(&[], || super::scopes_inherited(&collector, &[]));
    assert!(other.is_empty());
}
