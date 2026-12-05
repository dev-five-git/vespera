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
