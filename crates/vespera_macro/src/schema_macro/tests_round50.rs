//! Round-50 `schema_type!` fixes: an `extern crate` alias (`extern crate
//! serde_json as sj;`) names its external crate in the module that declares it
//! and in a DTO generated from that module's struct (R50-SM3-L1).

use std::collections::HashMap;

use super::generate_type::generate_schema_type_code;
use super::input::SchemaTypeInput;
use super::module_scope::module_scope;

/// A crate with the given `src` files (`path`, `content`), with
/// `CARGO_MANIFEST_DIR` pointing at it for the rest of the test.
fn crate_with(
    files: &[(&str, &str)],
) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, content) in files {
        let file = dir.path().join("src").join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

fn segments(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

/// R50-SM3-L1: `extern crate serde_json as sj;` maps `sj` to the external crate
/// (as `use serde_json as sj;` does), `extern crate self as me;` to the crate
/// root; a bare `extern crate serde;` or `as _` names nothing to import.
#[test]
fn extern_crate_alias_is_an_import_of_its_crate() {
    let (_dir, _env) = crate_with(&[(
        "models/user.rs",
        "extern crate serde_json as sj;\nextern crate self as me;\nextern crate serde;\nextern crate anyhow as _;\npub struct Model { pub meta: sj::Value }\n",
    )]);
    let scope = module_scope(&segments("crate::models::user")).expect("scope");
    assert_eq!(
        scope.imports.get("sj"),
        Some(&vec![vec!["serde_json".to_string()]])
    );
    assert_eq!(
        scope.imports.get("me"),
        Some(&vec![vec!["crate".to_string()]])
    );
    assert!(!scope.imports.contains_key("serde"), "{:?}", scope.imports);
    assert!(!scope.imports.contains_key("_"), "{:?}", scope.imports);
    // Private to `models::user`: a glob of another module cannot bring it in.
    assert!(!scope.item_readable_from("sj", Some(&segments("crate::other"))));
}

/// R50-SM3-L1: a field typed through an `extern crate` alias of its source
/// module is emitted with the crate's real path in the DTO of another module,
/// where the alias itself is not declared.
#[test]
fn extern_crate_alias_field_type_resolves_in_another_module() {
    let (_dir, _env) = crate_with(&[(
        "models/user.rs",
        "extern crate serde_json as sj;\npub struct Model {\n    pub id: i32,\n    pub meta: sj::Value,\n}\n",
    )]);
    let input: SchemaTypeInput = syn::parse_str("UserDto from crate::models::user::Model").unwrap();
    let tokens = generate_schema_type_code(&input, &HashMap::new())
        .map(|(tokens, _)| tokens.to_string())
        .unwrap();
    assert!(tokens.contains("serde_json :: Value"), "{tokens}");
    assert!(!tokens.contains("sj"), "{tokens}");
}
