//! An alias of an ecosystem type (`use uuid::Uuid as Id;`) takes the default
//! of the type it names: the written name is not the type's name (R62-SM4-L1).

use super::*;

/// The default follows the resolved path, not the written name: an alias of
/// an ecosystem type gets that type's default, an alias of another type (or
/// of a crate-local type of an ecosystem name) gets none.
#[test]
fn ecosystem_alias_takes_the_aliased_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "use uuid::Uuid as Id;\n\
         use chrono::NaiveDate as Day;\n\
         use rust_decimal::Decimal as Money;\n\
         use my_crate::Thing as Other;\n\
         pub struct Own(pub i64);\n\
         use crate::Own as Mine;\n\
         use crate::nothing::Missing as Ghost;\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("Id"), &root),
        Some(serde_json::json!("00000000-0000-0000-0000-000000000000"))
    );
    assert_eq!(
        get_type_default(&ty("Day"), &root),
        Some(serde_json::json!("1970-01-01"))
    );
    assert_eq!(
        get_type_default(&ty("Money"), &root),
        Some(serde_json::json!("0"))
    );
    assert_eq!(get_type_default(&ty("Other"), &root), None);
    assert_eq!(get_type_default(&ty("Mine"), &root), None);
    // A path into a module the scope cannot read is taken as written.
    assert_eq!(get_type_default(&ty("Ghost"), &root), None);
}

/// R63-SM4-L1: the default follows the resolved item, not the written name. An
/// ecosystem type written under another ecosystem name (`Time` for chrono's
/// `NaiveDate`) takes its own default, and `DateTime` for `time::OffsetDateTime`
/// (no default the macro names) is not chrono's naive epoch.
#[test]
fn ecosystem_name_under_another_ecosystem_alias_takes_the_resolved_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "use chrono::NaiveDate as Time;\n\
         use time::OffsetDateTime as DateTime;\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("Time"), &root),
        Some(serde_json::json!("1970-01-01"))
    );
    assert_eq!(get_type_default(&ty("DateTime"), &root), None);
}

/// R63-SM4-L2: a module-local `type` alias of an ecosystem type takes that
/// type's default, a chain of local aliases included; a local alias of a
/// crate-local type gets none.
#[test]
fn local_type_alias_takes_the_aliased_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "use chrono::NaiveDate as Day;\n\
         pub type UserId = uuid::Uuid;\n\
         pub type Stamp = Day;\n\
         pub type Plain = Own;\n\
         pub type Pair = (u8, u8);\n\
         pub struct Own(pub i64);\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("UserId"), &root),
        Some(serde_json::json!("00000000-0000-0000-0000-000000000000"))
    );
    assert_eq!(
        get_type_default(&ty("Stamp"), &root),
        Some(serde_json::json!("1970-01-01"))
    );
    assert_eq!(get_type_default(&ty("Plain"), &root), None);
    // An alias of a non-path type names no ecosystem type.
    assert_eq!(get_type_default(&ty("Pair"), &root), None);
}

/// R64-SM4-1: a type alias of `chrono::DateTime<Zone>` keeps the zone argument
/// it names, so its default is the zone's epoch (`Z` / `+00:00`), not the naive
/// one a bare `DateTime` gets; a chain of aliases keeps it too.
#[test]
fn zoned_datetime_alias_keeps_its_zone_argument() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "pub type Stamp = chrono::DateTime<chrono::Utc>;\n\
         pub type Local = chrono::DateTime<chrono::FixedOffset>;\n\
         pub type Chained = Stamp;\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("Stamp"), &root),
        Some(serde_json::json!("1970-01-01T00:00:00Z"))
    );
    assert_eq!(
        get_type_default(&ty("Local"), &root),
        Some(serde_json::json!("1970-01-01T00:00:00+00:00"))
    );
    assert_eq!(
        get_type_default(&ty("Chained"), &root),
        Some(serde_json::json!("1970-01-01T00:00:00Z"))
    );
}

/// R65-SM4-B4-1: a module-local alias of a std or primitive type takes that
/// type's default (`pub type Count = u32;` gave none, so a bare
/// `#[serde(default)]` on it was refused as "cannot statically determine").
/// An std item under an import alias (`HashMap as Map`) takes its own, while a
/// crate import under another name stays unknown.
#[test]
fn std_and_primitive_aliases_take_the_aliased_default() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "pub type Count = u32;\n\
         pub type Tags = Vec<String>;\n\
         pub type Name = String;\n\
         use std::collections::HashMap as Map;\n\
         use my_crate::Thing as Other;\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let root = vec!["crate".to_string()];
    let ty = |source: &str| -> syn::Type { syn::parse_str(source).unwrap() };
    assert_eq!(
        get_type_default(&ty("Count"), &root),
        Some(serde_json::json!(0))
    );
    assert_eq!(
        get_type_default(&ty("Tags"), &root),
        Some(serde_json::json!([]))
    );
    assert_eq!(
        get_type_default(&ty("Name"), &root),
        Some(serde_json::json!(""))
    );
    assert_eq!(
        get_type_default(&ty("Map<String, u8>"), &root),
        Some(serde_json::json!({}))
    );
    assert_eq!(get_type_default(&ty("Other"), &root), None);
}
