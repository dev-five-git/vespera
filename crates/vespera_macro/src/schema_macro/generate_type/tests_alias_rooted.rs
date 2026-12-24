//! R84-P4-L1: a model that writes `sj::Map` / `sj::Value` through
//! `use vespera::serde_json as sj;` (R83-AL-1). The field text the model
//! stores is re-emitted by `schema_type!`, so the DTO must name the crate
//! through vespera; a bare `serde_json::` only compiles where serde_json is a
//! direct dependency. The `vespera/tests` integration test is the compile
//! smoke test; this pins the spelling itself.

use std::collections::HashMap;

use super::*;
use crate::schema_macro::file_lookup::set_test_call_site_module;

/// A crate whose `models/model.rs` writes its JSON types through the
/// `vespera::serde_json` alias `sj`.
fn alias_crate() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let models = dir.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(
        models.join("model.rs"),
        "use vespera::serde_json as sj;\n\
         pub struct Model {\n    pub id: u32,\n    pub extra: sj::Map<String, sj::Value>,\n    pub data: sj::Value,\n}",
    )
    .unwrap();
    dir
}

/// The `ModelDto` DTO of the alias crate, as tokens, from a call site in
/// `crate::routes`.
fn alias_dto_tokens() -> proc_macro2::TokenStream {
    let dir = alias_crate();
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::routes");
    let input: SchemaTypeInput =
        syn::parse_str("ModelDto from crate::models::model::Model").unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
    tokens
}

#[test]
fn aliased_serde_json_paths_are_rooted_at_vespera() {
    let tokens = alias_dto_tokens().to_string();
    assert!(
        tokens.contains("vespera :: serde_json :: Map"),
        "the map is rooted at vespera: {tokens}"
    );
    assert!(
        tokens.contains("vespera :: serde_json :: Value"),
        "the value is rooted at vespera: {tokens}"
    );
    let bare = tokens.replace("vespera :: serde_json", "");
    assert!(
        !bare.contains("serde_json"),
        "no bare serde_json path may remain: {tokens}"
    );
}

#[test]
fn aliased_serde_json_dto_snapshot() {
    let file: syn::File = syn::parse2(alias_dto_tokens()).unwrap();
    insta::assert_snapshot!(
        "round84_aliased_serde_json_dto",
        prettyplease::unparse(&file)
    );
}

/// `Self` in a source is the source, not the DTO it is copied to: it is named
/// and rooted at the source's module in the field types and the attribute
/// paths, a generic source with the call's type arguments.
#[rstest::rstest]
#[case::plain(
    "Node",
    "Node { #[serde(default = \"Self::top\")] pub up: Option<Box<Self>> }",
    "# [serde (default = \"crate::models::model::Node::top\")] \
     pub up : Option < Box < crate :: models :: model :: Node > >"
)]
#[case::generic(
    "Page<u8>",
    "Page<T> { #[serde(default = \"Self::none\")] pub up: Option<Box<Self>>, pub item: T }",
    "# [serde (default = \"crate::models::model::Page::< u8 >::none\")] \
     pub up : Option < Box < crate :: models :: model :: Page < u8 > > >"
)]
fn self_names_the_source(#[case] source: &str, #[case] definition: &str, #[case] expected: &str) {
    let dir = alias_crate();
    let model = dir.path().join("src").join("models").join("model.rs");
    std::fs::write(model, format!("pub struct {definition}")).unwrap();
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::routes");
    let input: SchemaTypeInput =
        syn::parse_str(&format!("Dto from crate::models::model::{source}")).unwrap();
    let (tokens, _) = generate_schema_type_code(&input, &HashMap::new()).unwrap();
    let code = tokens.to_string();
    assert!(code.contains(expected), "{code}");
}

/// R84-SM3-L1 end to end: two circular relation fields whose names differ
/// only by a `_` before a digit (`user_1` / `user1`) would both emit
/// `MemoDto_User1`; the DTO is refused with an error naming both fields.
#[test]
fn colliding_circular_relation_fields_are_refused() {
    let dir = tempfile::TempDir::new().unwrap();
    let models = dir.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(
        models.join("memo.rs"),
        "#[sea_orm(table_name = \"memos\")]\npub struct Model {\n    pub id: i32,\n    pub user_1_id: i32,\n    pub user1_id: i32,\n    #[sea_orm(belongs_to = \"super::user::Entity\", from = \"user_1_id\", to = \"id\", relation_enum = \"First\")]\n    pub user_1: BelongsTo<super::user::Entity>,\n    #[sea_orm(belongs_to = \"super::user::Entity\", from = \"user1_id\", to = \"id\", relation_enum = \"Second\")]\n    pub user1: BelongsTo<super::user::Entity>,\n}",
    )
    .unwrap();
    std::fs::write(
        models.join("user.rs"),
        "pub struct Model {\n    pub id: i32,\n    pub memo: HasOne<super::memo::Entity>,\n}",
    )
    .unwrap();
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module("crate::routes");
    let input: SchemaTypeInput = syn::parse_str("MemoDto from crate::models::memo::Model").unwrap();
    let err = generate_schema_type_code(&input, &HashMap::new())
        .expect_err("colliding inline names are refused");
    let message = err.to_string();
    assert!(message.contains("`user_1` and `user1`"), "{message}");
}
