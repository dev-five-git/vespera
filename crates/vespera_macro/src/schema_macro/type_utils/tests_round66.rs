//! Round 66: the `Fn(A) -> B` inputs and output are re-rooted (R66-SM4-L2), and
//! an alias whose target no scope names takes that target's default
//! (R66-SM4-L1).

use super::*;

/// A crate whose `models/memo.rs` is `memo` (`src/models.rs` is left out: the
/// module scope reads the file of `crate::models::memo` alone).
fn crate_with_memo(memo: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let models = dir.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("memo.rs"), memo).unwrap();
    dir
}

/// R66-SM4-L2: a module-local type inside a `Fn(..)` bound is written as its
/// full path where the DTO is emitted, not bare (`Status` is not imported at
/// the call site).
#[test]
fn fn_bound_inputs_and_output_are_re_rooted() {
    let dir = crate_with_memo("pub enum Status { Open }\n");
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let ty: syn::Type = syn::parse_str("Box<dyn Fn(Status) -> Status>").unwrap();
    let module = ["crate", "models", "memo"].map(String::from);
    let rendered = resolve_type_to_absolute_path(&ty, &module).to_string();
    assert!(
        rendered.contains(
            "Fn (crate :: models :: memo :: Status) -> crate :: models :: memo :: Status"
        ),
        "{rendered}"
    );
}

/// A bound without a return type gets no `->` clause; its input is re-rooted.
#[test]
fn fn_bound_without_output_re_roots_only_its_inputs() {
    let dir = crate_with_memo("pub enum Status { Open }\n");
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let ty: syn::Type = syn::parse_str("Box<dyn Fn(Status)>").unwrap();
    let module = ["crate", "models", "memo"].map(String::from);
    let rendered = resolve_type_to_absolute_path(&ty, &module).to_string();
    assert!(
        rendered.contains("Fn (crate :: models :: memo :: Status)"),
        "{rendered}"
    );
    assert!(!rendered.contains("->"), "{rendered}");
}

/// R66-SM4-L1: an alias of a name only an external glob supplies
/// (`use sea_orm::prelude::*;`) takes the default of the name it aliases; an
/// unknown target keeps none.
#[test]
fn glob_supplied_alias_target_takes_its_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "use sea_orm::prelude::*;\n\
         pub type OrderId = Uuid;\n\
         pub type Stamp = DateTimeUtc;\n\
         pub type Plain = Unknown;\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("OrderId"), &root),
        Some(serde_json::json!("00000000-0000-0000-0000-000000000000"))
    );
    assert_eq!(
        get_type_default(&ty("Stamp"), &root),
        Some(serde_json::json!("1970-01-01T00:00:00Z"))
    );
    assert_eq!(get_type_default(&ty("Plain"), &root), None);
}
