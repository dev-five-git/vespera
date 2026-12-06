//! A glob does not bind a bare `Map` / `JsonValue` that the derive's module
//! shadows with an item of its own or an explicit import (R102-SCOPE-1,
//! R102-SCOPE-2, R102-SCHEMA-1, R102-SCHEMA-2): rustc gives the explicit name
//! precedence over the glob.

use syn::visit::Visit;

use super::*;

/// The bindings of `src` as one file, read from its root module.
fn collected(src: &str) -> UseCollector {
    let file: syn::File = syn::parse_str(src).expect("valid file");
    let mut collector = UseCollector::default();
    collector.visit_file(&file);
    collector
}

/// The root module's scope (the one a top-level derive sits in).
fn root() -> Vec<Vec<String>> {
    vec![Vec::new()]
}

#[rstest::rstest]
#[case::explicit_crate_map_beats_serde_glob("use serde_json::*; use crate::models::Map;", false)]
#[case::own_map_beats_serde_glob("use serde_json::*; pub struct Map;", false)]
#[case::explicit_crate_map_as_map_beats_serde_glob(
    "use serde_json::*; use crate::models::Map as Map;",
    false
)]
#[case::serde_glob_alone("use serde_json::*;", true)]
#[case::explicit_serde_map_with_glob("use serde_json::*; use serde_json::Map;", true)]
#[case::other_rename_does_not_shadow("use serde_json::*; use crate::models::Map as Json;", true)]
fn a_serde_json_glob_map_yields_to_the_modules_own_name(#[case] src: &str, #[case] imports: bool) {
    let collector = collected(src);
    let scopes = root();
    assert_eq!(collector.binds_bare_map(&scopes), imports, "{src}");
    assert_eq!(
        collector.imports_serde_json_map(Some(scopes.as_slice())),
        imports,
        "{src}"
    );
}

/// The file-wide view (`None`, a `schema_type!` path) tells no module apart, so
/// an explicit `Map` anywhere does not shadow the glob (the lenient reading).
#[test]
fn a_file_wide_view_shadows_no_glob() {
    let collector = collected("use serde_json::*; mod db { use crate::models::Map; }");
    assert!(collector.imports_serde_json_map(None));
}

#[rstest::rstest]
#[case::own_item_beats_sea_orm_glob(
    "use sea_orm::prelude::*; pub struct JsonValue { pub x: u8 }",
    false,
    None
)]
#[case::explicit_user_import_beats_sea_orm_glob(
    "use sea_orm::*; use crate::models::JsonValue;",
    false,
    None
)]
#[case::explicit_sea_orm_import_keeps_its_target(
    "use sea_orm::*; use sea_orm::JsonValue;",
    true,
    Some("sea_orm::JsonValue")
)]
#[case::sea_orm_glob_alone("use sea_orm::*;", true, Some("sea_orm::JsonValue"))]
#[case::explicit_extern_crate_shadows_glob(
    "use sea_orm::*; extern crate serde_json as JsonValue;",
    false,
    None
)]
fn a_sea_orm_glob_json_value_yields_to_the_modules_own_name(
    #[case] src: &str,
    #[case] imports: bool,
    #[case] target: Option<&str>,
) {
    let collector = collected(src);
    let scopes = root();
    assert_eq!(
        collector.imports_json_value(Some(scopes.as_slice())),
        imports,
        "{src}"
    );
    let resolved = collector
        .bare_json_value_target(&scopes)
        .map(|path| quote::quote!(#path).to_string().replace(' ', ""));
    assert_eq!(resolved.as_deref(), target, "{src}");
}

/// A derive whose module shadows a serde_json glob's `Map` keeps the bare name in
/// its stored text, and one whose module shadows a SeaORM glob's `JsonValue`
/// keeps it too. The unshadowed spelling is pre-resolved as before.
#[rstest::rstest]
#[case::explicit_crate_map_beats_serde_glob(
    "mod api { use serde_json::*; use crate::models::Map; #[derive(Schema)] pub struct Page { pub m: Map } }",
    "Map",
    "vespera::serde_json::Map",
    false
)]
#[case::serde_glob_map_binds(
    "mod api { use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map } }",
    "Map",
    "vespera::serde_json::Map",
    true
)]
#[case::own_item_beats_sea_orm_glob(
    "mod api { use sea_orm::*; #[derive(Schema)] pub struct JsonValue { pub y: u8 } #[derive(Schema)] pub struct Page { pub v: JsonValue } }",
    "JsonValue",
    "sea_orm::JsonValue",
    false
)]
#[case::explicit_user_import_beats_sea_orm_glob(
    "mod api { use sea_orm::*; use crate::models::JsonValue; #[derive(Schema)] pub struct Page { pub v: JsonValue } }",
    "JsonValue",
    "sea_orm::JsonValue",
    false
)]
#[case::sea_orm_glob_binds(
    "mod api { use sea_orm::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } }",
    "JsonValue",
    "sea_orm::JsonValue",
    true
)]
fn a_shadowed_glob_leaf_is_stored_bare(
    #[case] src: &str,
    #[case] leaf: &str,
    #[case] full: &str,
    #[case] stored_full: bool,
) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("derive_module.rs");
    std::fs::write(&file, src).unwrap();
    let mut input: syn::DeriveInput =
        syn::parse_str(&format!("struct Page {{ f: {leaf} }}")).expect("valid struct");
    resolve_file_aliases(&mut input, Some(&file));
    let stored = quote::quote!(#input).to_string().replace(' ', "");
    assert_eq!(stored.contains(full), stored_full, "{src}\n{stored}");
}

/// R103-SCOPE-1: an item or `use` inside a fn body (or any block) belongs to that
/// block, as rustc scopes it: it neither shadows the module's serde_json / SeaORM
/// glob nor counts as a module-level import. A derive inside the block still sees
/// its own block's items and its module's bindings.
#[rstest::rstest]
#[case::block_use_does_not_shadow_glob(
    "mod api { use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map } fn helper() { use crate::models::Map; let _: Option<Map> = None; } }",
    "Map",
    "vespera::serde_json::Map",
    true
)]
#[case::block_struct_does_not_shadow_sea_orm_glob(
    "mod api { use sea_orm::*; #[derive(Schema)] pub struct Page { pub v: JsonValue } const X: () = { struct JsonValue; }; }",
    "JsonValue",
    "sea_orm::JsonValue",
    true
)]
#[case::nested_block_item_does_not_shadow_glob(
    "mod api { use serde_json::*; #[derive(Schema)] pub struct Page { pub m: Map } fn helper() { { struct Map; } } }",
    "Map",
    "vespera::serde_json::Map",
    true
)]
#[case::derive_in_block_sees_its_own_use(
    "mod api { fn helper() { use serde_json::Map; #[derive(Schema)] pub struct Page { pub m: Map } } }",
    "Map",
    "vespera::serde_json::Map",
    true
)]
#[case::derive_in_block_sees_module_glob(
    "mod api { use serde_json::*; fn helper() { #[derive(Schema)] pub struct Page { pub m: Map } } }",
    "Map",
    "vespera::serde_json::Map",
    true
)]
#[case::derive_in_block_shadowed_by_block_struct(
    "mod api { use serde_json::*; fn helper() { struct Map { x: u8 } #[derive(Schema)] pub struct Page { pub m: Map } } }",
    "Map",
    "vespera::serde_json::Map",
    false
)]
fn block_scoped_items_stay_in_their_block(
    #[case] src: &str,
    #[case] leaf: &str,
    #[case] full: &str,
    #[case] stored_full: bool,
) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let file = dir.path().join("block_scope.rs");
    std::fs::write(&file, src).unwrap();
    let mut input: syn::DeriveInput =
        syn::parse_str(&format!("struct Page {{ f: {leaf} }}")).expect("valid struct");
    resolve_file_aliases(&mut input, Some(&file));
    let stored = quote::quote!(#input).to_string().replace(' ', "");
    assert_eq!(stored.contains(full), stored_full, "{src}\n{stored}");
}

/// R103-SCOPE-2: a `#[cfg]`-gated import or item named `Map` / `JsonValue` beside a
/// glob of serde_json / SeaORM decides in some builds only, so the name is reported
/// as undecided (the derive refuses a field that names it). An ungated shadow decides
/// it, a serde / SeaORM import of the name is no shadow, and a statically decided or
/// absent cfg is not undecided.
#[rstest::rstest]
#[case::gated_import_beats_serde_glob(
    "mod api { use serde_json::*; #[cfg(test)] use crate::models::Map; }",
    &["Map"]
)]
#[case::gated_item_beats_serde_glob("mod api { use serde_json::*; #[cfg(test)] pub struct Map; }", &["Map"])]
#[case::gated_import_beats_sea_orm_glob(
    "mod api { use sea_orm::*; #[cfg(test)] use crate::models::JsonValue; }",
    &["JsonValue"]
)]
#[case::gated_serde_map_is_no_shadow(
    "mod api { use serde_json::*; #[cfg(test)] use serde_json::Map; }",
    &[]
)]
#[case::ungated_shadow_decides(
    "mod api { use serde_json::*; #[cfg(test)] use crate::models::Map; use crate::x::Map as Map; }",
    &[]
)]
#[case::decided_cfg_is_ungated("mod api { use serde_json::*; #[cfg(all())] use crate::models::Map; }", &[])]
#[case::gated_name_of_another_module("mod api { use serde_json::*; } mod other { #[cfg(test)] use crate::models::Map; }", &[])]
#[case::gated_rename_beats_serde_glob(
    "mod api { use serde_json::*; #[cfg(test)] use crate::models::Json as Map; }",
    &["Map"]
)]
#[case::gated_glob_shadows_nothing("mod api { use serde_json::*; #[cfg(test)] use crate::models::*; }", &[])]
#[case::statically_false_item_is_gone("mod api { use serde_json::*; #[cfg(any())] pub struct Map; }", &[])]
#[case::no_glob_no_undecided_name("mod api { #[cfg(test)] use crate::models::Map; }", &[])]
// R110-MLF-4: a gated serde_json / SeaORM glob decides the bare name only in the builds
// that keep it, so another source of the name the module sees makes it undecided. A
// gated glob that is the only source keeps its reading, and so does an exempt explicit
// import or an ungated serde glob beside it.
#[case::gated_serde_glob_beside_a_crate_glob(
    "mod api { use crate::models::*; #[cfg(test)] use serde_json::*; }",
    &["Map"]
)]
// R111-MLF-1: an ungated explicit binding or item of the name in the glob's scope decides
// it in every build, so the gated glob changes no reading and is no refusal.
#[case::gated_serde_glob_beside_an_own_item("mod api { pub struct Map; #[cfg(test)] use serde_json::*; }", &[])]
#[case::gated_serde_glob_beside_an_ungated_crate_import(
    "mod api { use crate::models::Map; #[cfg(test)] use serde_json::*; }",
    &[]
)]
#[case::three_sources_with_an_ungated_serde_map(
    "mod api { use serde_json::Map; use crate::models::*; #[cfg(test)] use serde_json::*; }",
    &[]
)]
#[case::gated_serde_glob_alone("mod api { #[cfg(test)] use serde_json::*; }", &[])]
#[case::gated_serde_glob_beside_an_ungated_serde_glob(
    "mod api { use serde_json::*; #[cfg(test)] use serde_json::*; }",
    &[]
)]
#[case::gated_serde_glob_beside_an_exempt_explicit_map(
    "mod api { use serde_json::Map; #[cfg(test)] use serde_json::*; }",
    &[]
)]
#[case::gated_sea_orm_glob_beside_an_ungated_crate_import(
    "mod api { use crate::models::JsonValue; #[cfg(test)] use sea_orm::*; }",
    &[]
)]
#[case::gated_sea_orm_glob_beside_a_gated_crate_import(
    "mod api { #[cfg(test)] use crate::models::JsonValue; #[cfg(test)] use sea_orm::*; }",
    &["JsonValue"]
)]
#[case::gated_sea_orm_glob_alone("mod api { #[cfg(test)] use sea_orm::*; }", &[])]
fn cfg_gated_shadow_of_a_glob_is_undecided(#[case] src: &str, #[case] names: &[&str]) {
    let collector = collected(src);
    let scopes = vec![vec!["api".to_string()]];
    let found: Vec<String> = collector
        .undecided_glob_names(&scopes)
        .into_iter()
        .map(|name| name.name)
        .collect();
    assert_eq!(found, names, "{src}");
}

/// A statically false `#[cfg]` removes its `use` altogether (R103-SCOPE-2): the glob
/// still binds the name, as it does when the import is not written.
#[rstest::rstest]
#[case::statically_false_import_is_gone(
    "mod api { use serde_json::*; #[cfg(any())] use crate::models::Map; }",
    true
)]
#[case::statically_true_import_shadows(
    "mod api { use serde_json::*; #[cfg(all())] use crate::models::Map; }",
    false
)]
fn a_statically_decided_cfg_import_is_read_as_its_build(#[case] src: &str, #[case] binds: bool) {
    let collector = collected(src);
    assert_eq!(
        collector.binds_bare_map(&[vec!["api".to_string()]]),
        binds,
        "{src}"
    );
}

/// A gated name the refusal reports names the cfg-gated item and the full path, and
/// says the cfg is not evaluated (R103-SCOPE-2); an ungated one keeps the glob message.
#[test]
fn a_cfg_gated_inherited_name_is_refused_with_the_cfg_message() {
    let ty: syn::Type = syn::parse_str("Map<String, u8>").expect("type");
    let gated = super::inherited::InheritedName {
        name: "Map".to_owned(),
        module: vec!["api".to_owned()],
        import: "`use crate::models::Map`".to_owned(),
        target: "serde_json::Map".to_owned(),
        gated: true,
        pair: false,
        decider: false,
    };
    let errors = inherited_errors(&ty, &HashSet::new(), &[gated]);
    assert_eq!(errors.len(), 1);
    let message = errors[0].to_string();
    assert!(
        message.contains("`#[cfg]`-gated `use crate::models::Map` in module `api`"),
        "{message}"
    );
    assert!(
        message.contains("write the full path of the type you mean, or remove the cfg"),
        "{message}"
    );
}

/// R106-MLF-1: a `cfg` twin pair of a serde_json / SeaORM binding and a crate binding of
/// one name in one module is undecided in either source order, since a build that drops
/// the gated one reads the other: rustc decided it by source order before. A pair whose
/// members are all ungated has no cfg to decide it, and a gated pair of two serde_json
/// imports is no crate member.
#[rstest::rstest]
#[case::serde_map_first(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; }",
    &["Map"]
)]
#[case::crate_map_first(
    "mod api { #[cfg(not(test))] use crate::models::Map; #[cfg(test)] use serde_json::Map; }",
    &["Map"]
)]
#[case::sea_orm_json_value_first(
    "mod api { #[cfg(test)] use sea_orm::JsonValue; #[cfg(not(test))] use crate::models::JsonValue; }",
    &["JsonValue"]
)]
#[case::crate_json_value_first(
    "mod api { #[cfg(not(test))] use crate::models::JsonValue; #[cfg(test)] use sea_orm::JsonValue; }",
    &["JsonValue"]
)]
#[case::serde_value_renamed_to_json_value(
    "mod api { #[cfg(test)] use serde_json::Value as JsonValue; #[cfg(not(test))] use crate::models::JsonValue; }",
    &["JsonValue"]
)]
#[case::gated_serde_map_beside_a_gated_crate_item(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] pub struct Map; }",
    &["Map"]
)]
#[case::ungated_crate_map_beside_a_gated_serde_map(
    "mod api { use crate::models::Map; #[cfg(test)] use serde_json::Map; }",
    &["Map"]
)]
#[case::two_gated_serde_imports("mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use serde_json::Map; }", &[])]
#[case::ungated_pair_has_no_cfg("mod api { use serde_json::Map; use crate::models::Map; }", &[])]
#[case::gated_pair_in_another_module(
    "mod api { } mod other { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; }",
    &[]
)]
fn a_cfg_twin_pair_of_serde_and_crate_names_is_undecided(
    #[case] src: &str,
    #[case] names: &[&str],
) {
    let collector = collected(src);
    let scopes = vec![vec!["api".to_string()]];
    let found: Vec<String> = collector
        .undecided_glob_names(&scopes)
        .into_iter()
        .map(|name| name.name)
        .collect();
    assert_eq!(found, names, "{src}");
}

/// The pair's refusal names the crate member as written and the serde_json / SeaORM
/// member's full path, whichever source order (R106-MLF-1).
#[rstest::rstest]
#[case::serde_first(
    "mod api { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use crate::models::Map; }"
)]
#[case::crate_first(
    "mod api { #[cfg(not(test))] use crate::models::Map; #[cfg(test)] use serde_json::Map; }"
)]
fn a_cfg_twin_pair_names_both_members(#[case] src: &str) {
    let collector = collected(src);
    let found = collector.undecided_glob_names(&[vec!["api".to_string()]]);
    assert_eq!(found.len(), 1, "{src}");
    assert!(found[0].pair, "{src}");
    assert_eq!(found[0].import, "`use crate::models::Map`", "{src}");
    assert_eq!(found[0].target, "serde_json::Map", "{src}");
}

/// The pair refusal reads as a cfg-gated disagreement, with the full path to write
/// (R106-MLF-1), and the glob refusal keeps its own message.
#[test]
fn a_cfg_twin_pair_is_refused_with_the_disagreement_message() {
    let ty: syn::Type = syn::parse_str("Map<String, u8>").expect("type");
    let pair = super::inherited::InheritedName {
        name: "Map".to_owned(),
        module: vec!["api".to_owned()],
        import: "`use crate::models::Map`".to_owned(),
        target: "serde_json::Map".to_owned(),
        gated: true,
        pair: true,
        decider: false,
    };
    let errors = inherited_errors(&ty, &HashSet::new(), &[pair]);
    assert_eq!(errors.len(), 1);
    let message = errors[0].to_string();
    assert!(
        message.contains("bound by `#[cfg]`-gated bindings in module `api` that disagree"),
        "{message}"
    );
    assert!(
        message.contains("`use crate::models::Map` and `use serde_json::Map`"),
        "{message}"
    );
    assert!(
        message.contains("write the full path of the type you mean, or remove the cfg"),
        "{message}"
    );
    assert!(!message.contains("glob-imported"), "{message}");
}

/// R108-SCOPE-1, R108-SCOPE-2: the derive's bare name is refused when the binding or item
/// that decides it is `#[cfg]`-gated and a build without it reads the name differently.
/// The derive's scopes are its module and the blocks in it (as `chain` builds them). An
/// enclosing module's bindings and items count only when a glob of the derive's scopes
/// reaches that module (`use super::*;`, R109-SCOPE-1): a child module does not see its
/// parent's names otherwise. A gated exempt decider beside an exempt glob or a gated exempt
/// twin means the same in every build, so it is not refused; a gated decider beside a crate
/// binding or item the derive sees (its own, or one a glob reaches) is.
#[rstest::rstest]
#[case::gated_serde_map_beside_an_unreached_crate_map(
    "mod api { use crate::models::Map; pub mod page { #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_serde_map_beside_a_reached_crate_map(
    "mod api { use crate::models::Map; pub mod page { use super::*; #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &["Map"]
)]
#[case::gated_serde_map_beside_an_enclosing_serde_glob(
    "mod api { use serde_json::*; pub mod page { #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_serde_map_beside_a_reached_serde_glob(
    "mod api { use serde_json::*; pub mod page { use super::*; #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_serde_map_beside_an_unreached_crate_glob(
    "mod api { use crate::models::*; pub mod page { #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_serde_map_beside_a_reached_crate_glob(
    "mod api { use crate::models::*; pub mod page { use super::*; #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &["Map"]
)]
#[case::two_gated_serde_maps_in_the_decider_scope(
    "mod api { pub mod page { #[cfg(test)] use serde_json::Map; #[cfg(not(test))] use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_crate_map_with_no_other_binding(
    "mod api { pub mod page { #[cfg(test)] use crate::models::Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_item_beside_a_reached_serde_glob(
    "mod api { use serde_json::*; pub mod page { use super::*; #[cfg(test)] pub struct Map; } }",
    &["api::page"],
    &["Map"]
)]
#[case::gated_item_beside_an_unreached_serde_glob(
    "mod api { use serde_json::*; pub mod page { #[cfg(test)] pub struct Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_item_with_no_other_binding(
    "mod api { pub mod page { #[cfg(test)] pub struct Map; } }",
    &["api::page"],
    &[]
)]
#[case::gated_sea_orm_json_value_beside_an_unreached_crate_import(
    "mod api { use crate::models::JsonValue; pub mod page { #[cfg(test)] use sea_orm::JsonValue; } }",
    &["api::page"],
    &[]
)]
#[case::gated_sea_orm_json_value_beside_a_reached_crate_import(
    "mod api { use crate::models::JsonValue; pub mod page { use super::*; #[cfg(test)] use sea_orm::JsonValue; } }",
    &["api::page"],
    &["JsonValue"]
)]
#[case::ungated_decider_past_a_gated_serde_map(
    "mod api { use crate::models::Map; pub mod page { use serde_json::Map; } }",
    &["api::page"],
    &[]
)]
// R111-MLF-1: an explicit binding of the module does not reach a gated glob in a block
// below it, so the glob still refuses the name (the block glob is nearer).
#[case::gated_block_glob_past_an_outer_crate_import(
    "mod api { use crate::models::Map; pub fn f() { #[cfg(test)] use serde_json::*; } }",
    &["api", "api::{block 1}"],
    &["Map"]
)]
#[case::gated_serde_map_in_a_block_past_a_module_crate_glob(
    "mod api { use crate::models::*; pub fn f() { #[cfg(test)] use serde_json::Map; } }",
    &["api", "api::{block 1}"],
    &["Map"]
)]
#[case::block_glob_blocks_an_enclosing_serde_map(
    "mod api { #[cfg(test)] use serde_json::Map; pub fn f() { use serde_json::*; } }",
    &["api", "api::{block 1}"],
    &[]
)]
#[case::ungated_rename_beside_a_gated_crate_map(
    "mod api { pub mod page { #[cfg(test)] use crate::models::Map; use crate::x::Map as Map; } }",
    &["api::page"],
    &[]
)]
#[case::block_pair_past_a_module_serde_glob(
    "mod api { use serde_json::*; pub fn f() { #[cfg(test)] use serde_json::Map; use crate::models::Map; } }",
    &["api", "api::{block 1}"],
    &["Map"]
)]
// R110-MLF-2: the root's `Map` is reached from `api::page` only through two globs
// (`page` -> `api` -> root), so the second hop is what makes it a crate binding here.
#[case::crate_root_map_reached_through_two_globs(
    "use crate::models::Map; mod api { use super::*; pub mod page { use super::*; #[cfg(test)] use serde_json::Map; } }",
    &["api::page"],
    &["Map"]
)]
fn a_gated_decider_is_refused_when_a_build_without_it_reads_the_name_differently(
    #[case] src: &str,
    #[case] scopes: &[&str],
    #[case] names: &[&str],
) {
    let collector = collected(src);
    let scopes: Vec<Vec<String>> = scopes
        .iter()
        .map(|scope| scope.split("::").map(str::to_owned).collect())
        .collect();
    let found: Vec<String> = collector
        .undecided_glob_names(&scopes)
        .into_iter()
        .map(|name| name.name)
        .collect();
    assert_eq!(found, names, "{src}");
}

/// The decider refusal names the gated binding as written and says another source of the
/// name may bind it in a build without the gated one, with the neutral full-path-or-remove-cfg
/// fix (R108-SCOPE-4, R111-MLF-3).
#[test]
fn a_gated_decider_is_refused_with_the_decider_message() {
    let collector = collected(
        "mod api { use crate::models::Map; pub mod page { use super::*; #[cfg(test)] use serde_json::Map; } }",
    );
    let found = collector.undecided_glob_names(&[vec!["api".to_owned(), "page".to_owned()]]);
    assert_eq!(found.len(), 1);
    assert!(found[0].decider && !found[0].pair, "decider flags");
    assert_eq!(found[0].import, "`use serde_json::Map`");
    let ty: syn::Type = syn::parse_str("Map<String, u8>").expect("type");
    let errors = inherited_errors(&ty, &HashSet::new(), &found);
    assert_eq!(errors.len(), 1);
    let message = errors[0].to_string();
    assert!(
        message.contains("bound by the `#[cfg]`-gated `use serde_json::Map` in module `api::page`, and another binding or glob of the name may bind it in a build without it"),
        "{message}"
    );
    assert!(
        message.contains("write the full path of the type you mean, or remove the cfg"),
        "{message}"
    );
    assert!(!message.contains("(`"), "{message}");
}
