//! Crate-local types named like std types (R79-SM4-L1).

use super::*;

/// An absolute module path from its segments.
fn module(segments: &[&str]) -> Vec<String> {
    segments.iter().map(|s| (*s).to_string()).collect()
}

/// A crate-local type named like a std type (`use crate::types::Vec;`) is not
/// std's: its `[]` / `""` defaults are not advertised. The std `Vec` of a module
/// that imports nothing still is (the control).
#[test]
fn crate_local_std_named_type_has_no_std_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "mod types;\nmod user;\nmod plain;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/types.rs"),
        "pub struct Vec<T>(pub T);\npub struct String(pub u8);\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/user.rs"),
        "use crate::types::{String, Vec};\npub struct Holder { pub v: Vec<u8>, pub s: String }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/plain.rs"),
        "pub struct Holder { pub v: Vec<u8> }\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let vec: syn::Type = syn::parse_quote!(Vec<u8>);
    let string: syn::Type = syn::parse_quote!(String);
    assert_eq!(get_type_default(&vec, &module(&["crate", "user"])), None);
    assert_eq!(get_type_default(&string, &module(&["crate", "user"])), None);
    assert_eq!(
        get_type_default(&vec, &module(&["crate", "plain"])),
        Some(serde_json::json!([]))
    );
}
