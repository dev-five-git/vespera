//! Round-46 `schema_type!` fixes: a `#[cfg]`-removed field is never read (so it
//! neither blocks `From` nor counts for `serde(transparent)`), and a crate path
//! through a private import is refused from another module (E0603).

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

/// R46-SM2-M1: a private field the build's `#[cfg]` removes is not read, so
/// the DTO still gets its `From` (it used to be left out as unreadable).
#[test]
fn cfg_removed_private_field_does_not_block_from() {
    let dir = crate_with(&[(
        "models/user.rs",
        "pub struct Model {\n    pub id: i32,\n    #[cfg(any())]\n    secret: String,\n}\n",
    )]);
    let tokens = dto_tokens(
        &dir,
        "crate::routes",
        "UserSchema from crate::models::user::Model",
    )
    .unwrap();
    assert!(tokens.contains("impl From"), "{tokens}");
    assert!(!tokens.contains("is private to"), "{tokens}");
}

/// R46-SM2-M1: a `#[cfg]`-removed twin is not one of the fields a
/// `serde(transparent)` DTO keeps, so a live field alone satisfies it (the
/// twin used to count as a second field: "emits 2").
#[test]
fn cfg_removed_twin_does_not_count_for_serde_transparent() {
    let dir = crate_with(&[(
        "models/user.rs",
        "#[serde(transparent)]\npub struct Model {\n    #[cfg(any())]\n    pub legacy: i32,\n    pub id: i32,\n}\n",
    )]);
    let tokens = dto_tokens(
        &dir,
        "crate::routes",
        "IdSchema from crate::models::user::Model",
    );
    assert!(tokens.is_ok(), "{tokens:?}");
}

/// R46-SM3-M1: `Status` is a private import of `models` (`use enums::Status;`),
/// so the crate path `crate::models::Status` is E0603 from `crate::routes`.
/// It used to be emitted, since only item definitions were checked.
#[test]
fn crate_path_through_a_private_import_is_refused_from_another_module() {
    let dir = crate_with(&[
        (
            "models.rs",
            "mod enums;\nuse enums::Status;\npub mod user;\n",
        ),
        ("models/enums.rs", "pub enum Status {\n    Active,\n}\n"),
        (
            "models/user.rs",
            "pub struct Model {\n    pub id: i32,\n    pub status: crate::models::Status,\n}\n",
        ),
    ]);
    let dsl = "UserDto from crate::models::user::Model";
    let refused = dto_tokens(&dir, "crate::routes", dsl).unwrap();
    assert!(
        refused.contains("`Status` is private to `crate::models`"),
        "{refused}"
    );
    // Readable from `models` itself (and its descendants, `models::user`).
    let accepted = dto_tokens(&dir, "crate::models::user", dsl).unwrap();
    assert!(!accepted.contains("is private to"), "{accepted}");
}
