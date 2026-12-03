//! Round 71 (R71-SM4-L1): a serde function path names a value, so its last
//! segment is resolved in the value namespace; a same-named struct of an
//! earlier glob does not stand in for the fn.

use super::*;

/// The crate `models/user.rs` (importing `types::*` and `defaults::*`) of a
/// source module, written beside the two glob targets.
fn glob_crate() -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod defaults;\npub mod models;\npub mod types;\n",
    )
    .unwrap();
    std::fs::write(src.join("models.rs"), "pub mod user;\n").unwrap();
    std::fs::write(
        src.join("models").join("user.rs"),
        "use crate::types::*;\nuse crate::defaults::*;\n",
    )
    .unwrap();
    std::fs::write(src.join("types.rs"), "pub struct Status;\n").unwrap();
    std::fs::write(src.join("defaults.rs"), "pub fn Status() -> u8 { 0 }\n").unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    super::super::file_cache::bump_epoch();
    (dir, guard)
}

/// R71-SM4-L1: `default = "Status"` re-roots to the glob that supplies the
/// fn, not to the struct of the earlier glob.
#[test]
fn serde_value_path_skips_a_same_named_glob_type() {
    let (_dir, _guard) = glob_crate();
    let field: syn::ItemStruct =
        syn::parse_str(r#"struct Dto { #[serde(default = "Status")] pub level: u8 }"#).unwrap();
    let module = ["crate", "models", "user"].map(String::from);
    let attrs = reroot_serde_paths(&field.fields.iter().next().unwrap().attrs, &module);
    assert_eq!(
        quote!(#(#attrs)*).to_string(),
        quote!(#[serde(default = "crate::defaults::Status")]).to_string()
    );
}
