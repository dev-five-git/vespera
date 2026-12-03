//! Round 66 (R66-SM4-L3): a serde function path only an external glob import
//! supplies is re-rooted at that glob (`use shared_utils::*;`), while a name the
//! module defines, a prelude path and a module with several external globs
//! stay as written.

use super::*;

/// A crate whose `models/user.rs` is `user`.
fn user_crate(user: &str) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::TempDir::new().unwrap();
    let models = dir.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("user.rs"), user).unwrap();
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    (dir, guard)
}

/// The serde value of the single `serde(..)` attribute `attr` of a field,
/// after re-rooting it in `crate::models::user`.
fn rerooted_default(user: &str, attr: &str) -> String {
    let (_dir, _guard) = user_crate(user);
    let field: syn::ItemStruct =
        syn::parse_str(&format!("struct S {{ {attr} pub f: u8 }}")).unwrap();
    let module = ["crate", "models", "user"].map(String::from);
    let attrs = reroot_serde_paths(&field.fields.iter().next().unwrap().attrs, &module);
    attrs[0].to_token_stream().to_string()
}

#[test]
fn glob_supplied_serde_path_is_the_globs() {
    let text = rerooted_default("use shared_utils::*;\n", r#"#[serde(default = "helper")]"#);
    assert!(text.contains(r#""shared_utils::helper""#), "{text}");
}

#[test]
fn module_defined_serde_path_is_rerooted_not_glob() {
    let text = rerooted_default(
        "use shared_utils::*;\nfn helper() -> u8 { 0 }\n",
        r#"#[serde(default = "helper")]"#,
    );
    // The module's own `helper` is re-rooted at the module, not the glob.
    assert!(text.contains(r#""crate::models::user::helper""#), "{text}");
}

#[test]
fn prelude_serde_path_is_kept() {
    let text = rerooted_default(
        "use shared_utils::*;\n",
        r#"#[serde(skip_serializing_if = "Option::is_none")]"#,
    );
    assert!(text.contains(r#""Option::is_none""#), "{text}");
}

#[test]
fn several_external_globs_keep_the_path() {
    let text = rerooted_default(
        "use shared_utils::*;\nuse other_crate::*;\n",
        r#"#[serde(default = "helper")]"#,
    );
    assert!(text.contains(r#""helper""#), "{text}");
}

#[test]
fn a_path_root_serde_path_is_not_glob_supplied() {
    let text = rerooted_default(
        "use shared_utils::*;\n",
        r#"#[serde(default = "Self::helper")]"#,
    );
    assert!(text.contains(r#""Self::helper""#), "{text}");
}
