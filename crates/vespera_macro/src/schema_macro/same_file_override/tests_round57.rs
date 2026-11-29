//! Round-57 (R57-SM4-L1): a raw identifier root (`r#type::Kind`) is judged
//! by its unraw name, as every other scope lookup does. The call site and the
//! DTO's module both import `crate::r#type`, so the name resolves the same way.

use super::*;
use crate::schema_macro::set_test_call_site_module;

/// A crate with a `r#type` module imported by the DTO's module and by the
/// call site (`crate::routes`).
fn raw_type_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod r#type { pub enum Kind { A } pub fn de() {} }\npub mod models;\npub mod routes;\n",
    )
    .unwrap();
    std::fs::write(src.join("models.rs"), "use crate::r#type;\n").unwrap();
    std::fs::write(src.join("routes.rs"), "use crate::r#type;\n").unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

#[test]
fn raw_identifier_root_resolves_like_its_unraw_name() {
    let (_dir, _guard) = raw_type_crate();
    let _call_site = set_test_call_site_module("crate::routes");
    let dto_module = ["crate", "models"].map(String::from);
    let field: syn::ItemStruct = syn::parse_str("struct Dto { kind: r#type::Kind }").unwrap();
    assert_eq!(
        unresolved::unresolved_at_call_site(&field, Some(&dto_module)),
        None
    );
    let serde: syn::ItemStruct =
        syn::parse_str("struct Dto { #[serde(deserialize_with = \"r#type::de\")] value: i32 }")
            .unwrap();
    assert_eq!(
        unresolved::unresolved_at_call_site(&serde, Some(&dto_module)),
        None
    );
}
