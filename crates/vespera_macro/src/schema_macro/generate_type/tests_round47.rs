//! Round-47 `schema_type!` fixes: a `#[cfg]`-removed relation is no relation
//! (it blocks no `From`), and a `#[cfg]`-removed field's serde paths and
//! `garde` peer rules are never checked.

use std::collections::HashMap;

use super::*;
use crate::schema_macro::file_lookup::set_test_call_site_module;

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

/// R47-B2-01: a `BelongsTo` the build's `#[cfg]` removes is no relation, so it
/// blocks no `From` (the DTO used to get only `from_model`, E0277 on `from`).
#[test]
fn cfg_removed_relation_does_not_block_from() {
    let dir = crate_with(&[(
        "models/user.rs",
        "pub struct Model {\n    pub id: i32,\n    pub org_id: i32,\n    #[cfg(any())]\n    #[sea_orm(belongs_to = \"super::org::Entity\", from = \"org_id\", to = \"id\", relation_enum = \"Org\")]\n    pub org: BelongsTo<super::org::Entity>,\n}\n",
    )]);
    let tokens = dto_tokens(
        &dir,
        "crate::routes",
        "UserDto from crate::models::user::Model",
    )
    .unwrap();
    assert!(tokens.contains("impl From"), "{tokens}");
    assert!(!tokens.contains("from_model"), "{tokens}");
}

/// R47-B2-02 (a): a `#[cfg]`-removed twin's `serde(default = "..")` names a
/// private fn of the source module, which is no error (the twin is not emitted
/// in this build).
#[test]
fn cfg_removed_field_serde_path_is_not_checked() {
    let dir = crate_with(&[(
        "models/user.rs",
        "pub struct Model {\n    pub id: i32,\n    #[cfg(any())]\n    #[serde(default = \"legacy_default\")]\n    pub legacy: i32,\n}\nfn legacy_default() -> i32 {\n    0\n}\n",
    )]);
    let tokens = dto_tokens(
        &dir,
        "crate::routes",
        "UserDto from crate::models::user::Model",
    );
    assert!(tokens.is_ok(), "{tokens:?}");
}

/// R47-B2-02 (b): a `#[cfg]`-removed `#[garde(matches(password))]` field whose
/// peer `password` is omitted is no peer error (the field is not emitted).
#[test]
fn cfg_removed_field_garde_peer_is_not_checked() {
    let dir = crate_with(&[(
        "models/user.rs",
        "pub struct Model {\n    pub id: i32,\n    pub password: String,\n    #[cfg(any())]\n    #[garde(matches(password))]\n    pub confirm: String,\n}\n",
    )]);
    let tokens = dto_tokens(
        &dir,
        "crate::routes",
        "UserDto from crate::models::user::Model, omit = [\"password\"]",
    );
    assert!(tokens.is_ok(), "{tokens:?}");
}
