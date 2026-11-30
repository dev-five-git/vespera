//! Round-64 `schema_type!` fixes: a private item reached through an aliased
//! import is named by the item it resolves to, not by the alias written at the
//! call site (R64-TU-1).

use std::collections::HashMap;

use super::file_lookup::set_test_call_site_module;
use super::generate_type::generate_schema_type_code;
use super::input::SchemaTypeInput;

/// A crate with the given `src` files (`path`, `content`).
fn crate_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let file = dir.path().join("src").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    dir
}

/// The DTO `dsl` generates for a call site in `call_site`, as its tokens.
fn dto_tokens(dir: &tempfile::TempDir, call_site: &str, dsl: &str) -> syn::Result<String> {
    let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let _call_site = set_test_call_site_module(call_site);
    let input: SchemaTypeInput = syn::parse_str(dsl)?;
    generate_schema_type_code(&input, &HashMap::new()).map(|(tokens, _)| tokens.to_string())
}

/// R64-TU-1: `use super::memo::Status as S;` reaches a `pub(super)` enum; the
/// refusal names `Status`, the item that is private, not `S` (no such item).
#[test]
fn private_item_reached_through_an_aliased_import_is_named_by_its_item() {
    let dir = crate_with(&[
        (
            "models/memo.rs",
            "#[sea_orm(table_name = \"memos\")]\npub struct Model {\n    pub id: i32,\n}\npub(super) enum Status {\n    Draft,\n}\n",
        ),
        (
            "models/dto.rs",
            "use super::memo::Status as S;\npub struct Model {\n    pub id: i32,\n    pub status: S,\n}\n",
        ),
    ]);
    let dsl = "DtoSchema from crate::models::dto::Model";
    let error = dto_tokens(&dir, "crate::routes", dsl).unwrap();
    assert!(
        error.contains("`Status` is private to `crate::models::memo`"),
        "{error}"
    );
    assert!(!error.contains("`S` is private"), "{error}");
}
