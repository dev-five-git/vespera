//! External glob imports of the source module (R20-S4-L1, round 20): a name
//! the module neither defines nor imports comes from its glob.

use rstest::rstest;

use super::*;

/// `models/toml_glob.rs` has `use toml::*;`, `models/std_glob.rs` has
/// `use std::collections::*;`, so each name has exactly one glob to come from.
fn glob_crate() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(
        src.join("models.rs"),
        "pub mod toml_glob;\npub mod std_glob;\npub mod decimal_glob;",
    )
    .unwrap();
    std::fs::write(
        src.join("models").join("toml_glob.rs"),
        "use toml::*;\npub struct Holder { pub v: Value }",
    )
    .unwrap();
    std::fs::write(
        src.join("models").join("std_glob.rs"),
        "use std::collections::*;\npub struct Holder { pub m: HashMap<String, i32> }",
    )
    .unwrap();
    // R29-SM4-01: `Decimal` is no primitive, so this glob supplies it.
    std::fs::write(
        src.join("models").join("decimal_glob.rs"),
        "use rust_decimal::*;\npub struct Holder { pub total: Decimal }",
    )
    .unwrap();
    dir
}

#[rstest]
#[case::toml_value("toml_glob", "Value", "toml :: Value")]
#[case::std_hash_map(
    "std_glob",
    "HashMap<String, i32>",
    "std :: collections :: HashMap < String , i32 >"
)]
#[case::decimal_is_not_a_prelude_name("decimal_glob", "Decimal", "rust_decimal :: Decimal")]
fn external_glob_supplies_names_the_module_does_not_define(
    #[case] module: &str,
    #[case] ty: &str,
    #[case] expected: &str,
) {
    let dir = glob_crate();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", module].map(String::from);
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        expected
    );
}

/// R22-SM4-M1: with a SeaORM glob and an external glob both imported, a name
/// the SeaORM prelude does not export (`Local`, `Utc`, `NaiveDate`) is the
/// external glob's, not the chrono alias's.
#[rstest]
#[case::local("Local", "my_domain :: Local")]
#[case::utc("Utc", "my_domain :: Utc")]
#[case::naive_date("NaiveDate", "my_domain :: NaiveDate")]
fn sea_orm_glob_does_not_shadow_names_outside_its_prelude(
    #[case] ty: &str,
    #[case] expected: &str,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod domain;").unwrap();
    std::fs::write(
        src.join("models").join("domain.rs"),
        "use sea_orm::prelude::*;\nuse my_domain::*;\npub struct Holder { pub v: u8 }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "domain"].map(String::from);
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        expected
    );
}

/// R22-SM4-L1: with two external globs and no other meaning for a name, the
/// macro does not guess which glob supplies it: a spanned error asks for an
/// explicit import instead. One glob written twice supplies it.
#[rstest]
#[case::two_modules("use toml::*;\nuse my_domain::*;", None)]
#[case::one_twice(
    "pub use my_domain::*;\nuse my_domain::*;",
    Some("my_domain :: Widget")
)]
fn name_from_two_external_globs_asks_for_an_explicit_import(
    #[case] globs: &str,
    #[case] expected: Option<&str>,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod two;").unwrap();
    std::fs::write(
        src.join("models").join("two.rs"),
        format!("{globs}\npub struct Holder {{ pub w: u8 }}"),
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "two"].map(String::from);
    let ty: syn::Type = syn::parse_str("Widget").unwrap();
    let output = resolve_type_with_params(&ty, &module, &[]).to_string();
    let refused = output.contains("compile_error") && output.contains("import it explicitly");
    assert_eq!(refused, expected.is_none(), "{output}");
    assert!(expected.is_none_or(|path| output == path), "{output}");
}

/// R24-SM4-L1: a chrono-only name (`NaiveDate`) stays the chrono alias with two
/// chrono-family external globs (valid input used to be a hard error); the
/// globs cannot give it another meaning.
#[test]
fn chrono_only_name_from_two_chrono_family_globs_keeps_its_alias() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dated;").unwrap();
    std::fs::write(
        src.join("models").join("dated.rs"),
        "use chrono::*;\nuse chrono::naive::*;\npub struct Holder { pub d: u8 }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dated"].map(String::from);
    let ty: syn::Type = syn::parse_str("NaiveDate").unwrap();
    let output = resolve_type_with_params(&ty, &module, &[]).to_string();
    assert!(
        output.contains("chrono :: NaiveDate") && !output.contains("compile_error"),
        "{output}"
    );
}

/// R25-SM4-L1: a chrono-only name (`NaiveDate`) with a non-chrono external glob
/// (`my_domain` may export its own `NaiveDate`) asks for an explicit import
/// rather than taking the chrono alias.
#[test]
fn chrono_only_name_with_a_non_chrono_glob_asks_for_an_explicit_import() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dated;").unwrap();
    std::fs::write(
        src.join("models").join("dated.rs"),
        "use toml::*;\nuse my_domain::*;\npub struct Holder { pub d: u8 }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dated"].map(String::from);
    let ty: syn::Type = syn::parse_str("NaiveDate").unwrap();
    let output = resolve_type_with_params(&ty, &module, &[]).to_string();
    assert!(
        output.contains("compile_error") && output.contains("import it explicitly"),
        "{output}"
    );
}

/// R23-SM4-L1: a name that a SeaORM alias also knows (`Utc`) is not exempt
/// from the several-external-globs error: the alias is no reason to pick one
/// of the globs silently (it used to emit `std :: collections :: Utc`).
#[test]
fn alias_named_type_from_two_external_globs_asks_for_an_explicit_import() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod stamped;").unwrap();
    std::fs::write(
        src.join("models").join("stamped.rs"),
        "use std::collections::*;\nuse my_domain::*;\npub struct Holder { pub v: u8 }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "stamped"].map(String::from);
    let ty: syn::Type = syn::parse_str("Utc").unwrap();
    let output = resolve_type_with_params(&ty, &module, &[]).to_string();
    assert!(
        output.contains("compile_error") && output.contains("import it explicitly"),
        "{output}"
    );
}

/// R21-B4-M1 / M2 (round 21): with the SeaORM prelude and an external glob
/// both imported, a SeaORM prelude name is SeaORM's (the external glob took
/// `DateTimeUtc`, `Uuid`, `Json`), and `char` / `str` are never a glob's.
#[rstest]
#[case::date_time_utc(
    "DateTimeUtc",
    "vespera :: chrono :: DateTime < vespera :: chrono :: Utc >"
)]
#[case::uuid("Uuid", "sea_orm :: prelude :: Uuid")]
#[case::json("Json", "vespera :: serde_json :: Value")]
// R43-SM4-M1 (round 43): feature-gated prelude names the glob cannot export
// stay the SeaORM prelude's, not an external glob's `IpNetwork`.
#[case::ip_network("IpNetwork", "sea_orm :: prelude :: IpNetwork")]
#[case::time_date_time("TimeDateTime", "sea_orm :: prelude :: TimeDateTime")]
#[case::char_primitive("char", "char")]
#[case::str_primitive("str", "str")]
fn sea_orm_prelude_and_external_glob_together(#[case] ty: &str, #[case] expected: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod both;").unwrap();
    std::fs::write(
        src.join("models").join("both.rs"),
        "use sea_orm::prelude::*;\nuse std::collections::*;\npub struct Holder { pub v: u8 }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "both"].map(String::from);
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        expected
    );
}

/// R59-SM4-L1: a std-resolved trait in a bound (`Box<dyn Send>`, `Box<dyn Fn(u8)>`) stays
/// bare in a module with an external glob, whatever globs it has; it is never
/// emitted through them (`std::collections::Send`) nor refused as ambiguous.
#[rstest]
#[case::one_std_glob("use std::collections::*;", "dyn Send", "dyn Send")]
#[case::one_std_glob_fn("use std::collections::*;", "dyn Fn(u8) + Send", "dyn Fn (u8) + Send")]
#[case::two_external_globs("use std::collections::*;\nuse toml::*;", "dyn Send", "dyn Send")]
#[case::two_external_globs_fn(
    "use std::collections::*;\nuse toml::*;",
    "dyn Fn(u8) + Send",
    "dyn Fn (u8) + Send"
)]
fn std_resolved_trait_in_a_bound_stays_bare_with_an_external_glob(
    #[case] imports: &str,
    #[case] ty: &str,
    #[case] expected: &str,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod marked;").unwrap();
    std::fs::write(
        src.join("models").join("marked.rs"),
        format!("{imports}\npub struct Holder {{ pub marker: u8 }}"),
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "marked"].map(String::from);
    let ty: syn::Type = syn::parse_str(&format!("Box<{ty}>")).unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        format!("Box < {expected} >")
    );
}

/// R95-SM4-1: `use crate::consts::*;` supplies the const generic argument
/// `HASH_LEN` of `Digest<HASH_LEN>`. A glob is searched in the type namespace
/// only, so the name is found in the value namespace and emitted as its crate
/// path (it used to fall back to `crate::models::card::HASH_LEN`, an unknown item).
#[rstest]
#[case::glob_supplied_const("HASH_LEN", "crate :: consts :: HASH_LEN")]
#[case::braced_const_kept("{ HASH_LEN }", "{ crate :: consts :: HASH_LEN }")]
fn glob_supplied_const_generic_argument_resolves_in_the_value_namespace(
    #[case] arg: &str,
    #[case] expected: &str,
) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const HASH_LEN: usize = 32;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod card;").unwrap();
    std::fs::write(
        src.join("models").join("card.rs"),
        "use crate::consts::*;\npub struct Digest<const N: usize> { pub bytes: [u8; N] }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "card"].map(String::from);
    let ty: syn::Type = syn::parse_str(&format!("Digest<{arg}>")).unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        format!("crate :: models :: card :: Digest < {expected} >")
    );
}

/// R97-SM4-L1: `use crate::consts::*;` exports only the `const Foo`, so the
/// field type `Foo` (a type position, never a value) is the external glob's
/// type, not the const's path (`crate::consts::Foo` is E0573 in a DTO).
#[test]
fn glob_const_does_not_shadow_an_external_glob_type_in_a_field_type() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const Foo: u8 = 1;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dto;").unwrap();
    std::fs::write(
        src.join("models").join("dto.rs"),
        "use crate::consts::*;\nuse ext_crate::*;\npub struct Dto { pub f: Foo }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dto"].map(String::from);
    let ty: syn::Type = syn::parse_str("Foo").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "ext_crate :: Foo"
    );
}

/// R98-SM4-L1: the type argument of a std type-only constructor is a type, so
/// the const glob's `const Foo` does not stand in for it: `Option<Foo>` takes
/// the external glob's `Foo`, as the bare field type does (R97-SM4-L1).
#[test]
fn glob_const_does_not_shadow_an_external_glob_type_in_a_std_generic_argument() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const Foo: u8 = 1;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dto;").unwrap();
    std::fs::write(
        src.join("models").join("dto.rs"),
        "use crate::consts::*;\nuse ext_crate::*;\npub struct Dto { pub f: Option<Foo> }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dto"].map(String::from);
    let ty: syn::Type = syn::parse_str("Option<Foo>").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "Option < ext_crate :: Foo >"
    );
}

/// R99-SM4-1: a fully qualified user `Cell<HASH_LEN>` is no std type-only
/// constructor (only a bare or std-rooted `Cell` is one), so its const argument
/// keeps the value-namespace fallback and resolves to the glob's `const`.
#[test]
fn glob_const_argument_of_a_qualified_user_generic_resolves_in_the_value_namespace() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const HASH_LEN: usize = 32;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod card;\npub mod other;").unwrap();
    std::fs::write(
        src.join("models").join("card.rs"),
        "use crate::consts::*;\npub struct Card { pub f: crate::models::other::Cell<HASH_LEN> }",
    )
    .unwrap();
    std::fs::write(
        src.join("models").join("other.rs"),
        "pub struct Cell<const N: usize> { pub bytes: [u8; N] }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "card"].map(String::from);
    let ty: syn::Type = syn::parse_str("crate::models::other::Cell<HASH_LEN>").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "crate :: models :: other :: Cell < crate :: consts :: HASH_LEN >"
    );
}

/// R99-SM4-1: a std-rooted `std::option::Option<Foo>` is the std type-only
/// constructor whatever the imports, so its `Foo` is the external glob's type,
/// not the const glob's `const Foo` (as the bare `Option<Foo>` is, R98-SM4-L1).
#[test]
fn glob_const_does_not_shadow_an_external_glob_type_in_a_std_rooted_generic_argument() {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const Foo: u8 = 1;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dto;").unwrap();
    std::fs::write(
        src.join("models").join("dto.rs"),
        "use crate::consts::*;\nuse ext_crate::*;\npub struct Dto { pub f: Foo }",
    )
    .unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dto"].map(String::from);
    let ty: syn::Type = syn::parse_str("std::option::Option<Foo>").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "std :: option :: Option < ext_crate :: Foo >"
    );
}

/// A crate whose `models/dto.rs` is `dto_src`, with `consts::Foo` a const and
/// the `ext_crate` glob's `Foo` a type (R100-SCHEMA-1/-2).
fn const_and_external_type_crate(dto_src: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("models")).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod consts;\npub mod models;").unwrap();
    std::fs::write(src.join("consts.rs"), "pub const Foo: u8 = 1;").unwrap();
    std::fs::write(src.join("models.rs"), "pub mod dto;").unwrap();
    std::fs::write(src.join("models").join("dto.rs"), dto_src).unwrap();
    dir
}

/// R100-SCHEMA-1: `collections::HashMap` after `use std::collections;` is the
/// std constructor (the first segment resolves to `std`), so its `Foo` is the
/// external glob's type, not the const glob's `const Foo`.
#[test]
fn glob_const_does_not_shadow_an_external_glob_type_behind_a_std_module_alias() {
    let dir = const_and_external_type_crate(
        "use crate::consts::*;\nuse ext_crate::*;\nuse std::collections;\n\
         pub struct Dto { pub f: collections::HashMap<String, Foo> }",
    );
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dto"].map(String::from);
    let ty: syn::Type = syn::parse_str("collections::HashMap<String, Foo>").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "std :: collections :: HashMap < String , ext_crate :: Foo >"
    );
}

/// R100-SCHEMA-2: an imported item named `Option` shadows the bare name, but
/// `option::Option<Foo>` after `use std::option;` is still the std constructor
/// (the first segment resolves to `std`), so its `Foo` is the external glob's
/// type (rustc: the type namespace). The spelled `std::option::Option` path
/// would not exercise the resolved-alias branch (R101-SCHEMA-2).
#[test]
fn glob_const_does_not_shadow_an_external_glob_type_behind_a_shadowed_option() {
    let dir = const_and_external_type_crate(
        "use crate::consts::*;\nuse ext_crate::*;\nuse other_crate::Option;\n\
         use std::option;\npub struct Dto { pub f: option::Option<Foo> }",
    );
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    crate::schema_macro::file_cache::bump_epoch();
    let module = ["crate", "models", "dto"].map(String::from);
    let ty: syn::Type = syn::parse_str("option::Option<Foo>").unwrap();
    assert_eq!(
        resolve_type_with_params(&ty, &module, &[]).to_string(),
        "std :: option :: Option < ext_crate :: Foo >"
    );
}
