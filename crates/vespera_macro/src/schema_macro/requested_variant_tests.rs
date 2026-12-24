//! `requested_variant` (R20-SM3-03, round 20): a bare name the call site
//! imports explicitly, or defines itself, is named; a glob import is not.

use super::*;
use crate::metadata::StructMetadata;

/// A crate with `a::Page` (no `#[derive(Schema)]`), `b::Page` (the stored,
/// derived one) and `routes` holding `routes_source` as its only `use`.
fn write_crate(dir: &std::path::Path, routes_source: &str) -> String {
    let files = [
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod routes;\n"),
        ("src/a.rs", "pub struct Page { pub x: i32 }\n"),
        ("src/b.rs", "pub struct Page { pub y: i32 }\n"),
        ("src/routes.rs", routes_source),
    ];
    for (path, content) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    dir.join("src/b.rs").display().to_string()
}

#[rstest::rstest]
#[case::explicit_import_of_an_underived_item("use crate::a::Page;\n", true)]
#[case::glob_import_stays_lenient("use crate::a::*;\n", false)]
// R30-SM3-M1: the call site's own underived `Page` is named like an import; it
// must not silently fall back to the stored `b::Page`.
#[case::own_underived_definition("pub struct Page { pub q: u32 }\n", true)]
fn bare_name_import_of_an_underived_item(#[case] routes_source: &str, #[case] rejected: bool) {
    let dir = tempfile::TempDir::new().unwrap();
    let stored_file = write_crate(dir.path(), routes_source);
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _call_site = set_test_call_site_module("crate::routes");
    let stored = StructMetadata::new(
        "Page".to_string(),
        "pub struct Page { pub y: i32 }".to_string(),
    )
    .with_source_identity(format!("{stored_file}::Page@1:1"));
    let ty: syn::Type = syn::parse_quote!(Page);
    let result = requested_variant(&ty, &stored);
    // R21-SM3-05 (round 21): the rejection is the explicit-import diagnostic,
    // not any error (a missing file would also be an error).
    if rejected {
        let Err(error) = result else {
            panic!("an explicit import of an underived item is rejected")
        };
        assert!(
            error
                .to_string()
                .contains("has no `#[derive(Schema)]` in this crate"),
            "{error}"
        );
    } else {
        assert!(result.is_ok(), "a glob import stays lenient");
    }
}

/// `schema!` of a type named by a keyword: the storage knows it without the
/// `r#` the path writes (it was "not found").
#[test]
fn schema_reads_a_raw_named_type() {
    let storage = HashMap::from([(
        "type".to_string(),
        StructMetadata::new(
            "type".to_string(),
            "pub struct r#type { pub email: String }".to_string(),
        ),
    )]);
    let input: SchemaInput = syn::parse_str("r#type").unwrap();
    let schema = generate_schema_code(&input, &storage).unwrap().to_string();
    assert!(schema.contains("email"), "{schema}");
}

/// Two models, each with a `schema_type!(Schema from Model, ..)` of its own:
/// `schema!` reads the one of the module the path names. It used to find none
/// (two types named `Schema`), or to report the other module's.
#[rstest::rstest]
#[case::qualified("crate::user::Schema", "crate::routes", "", "email")]
#[case::the_plainly_named("crate::memo::Schema", "crate::routes", "", "title")]
#[case::beside_it("Schema", "crate::user", "", "email")]
#[case::imported("Schema", "crate::routes", "use crate::user::Schema;", "email")]
#[case::renamed_import("Own", "crate::routes", "use crate::user::Schema as Own;", "email")]
#[case::of_another_crate("types::Schema", "crate::routes", "use other::types;", "")]
#[case::undeclared("crate::routes::Schema", "crate::routes", "", "")]
fn schema_reads_the_dto_of_the_named_module(
    #[case] ty: &str,
    #[case] call_site: &str,
    #[case] routes: &str,
    #[case] field: &str,
    #[values(false, true)] plain: bool,
) {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    for (file, content) in [
        ("lib.rs", "pub mod memo;\npub mod user;\npub mod routes;\n"),
        ("memo.rs", "schema_type!(Schema from crate::M);\n"),
        (
            "user.rs",
            "schema_type!(Schema from crate::U, name = \"User\");\n",
        ),
        ("routes.rs", routes),
    ] {
        std::fs::write(dir.path().join("src").join(file), content).unwrap();
    }
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _call_site = set_test_call_site_module(call_site);
    file_cache::bump_epoch();
    let entry = |name: &str, file: &str, renamed: bool, field: &str| StructMetadata {
        rust_ident: renamed.then(|| "Schema".to_string()),
        source_identity: Some(format!(
            "{}::Schema@1:14",
            dir.path().join("src").join(file).display()
        )),
        ..StructMetadata::new(
            name.to_string(),
            format!("pub struct Schema {{ pub {field}: String }}"),
        )
    };
    let memo = if plain { "Schema" } else { "Memo" };
    let storage = HashMap::from([
        (memo.to_string(), entry(memo, "memo.rs", !plain, "title")),
        ("User".to_string(), entry("User", "user.rs", true, "email")),
    ]);
    let input: SchemaInput = syn::parse_str(ty).unwrap();
    let result = generate_schema_code(&input, &storage).map(|tokens| tokens.to_string());
    if field.is_empty() {
        assert!(result.is_err(), "{result:?}");
    } else {
        let schema = result.unwrap();
        assert!(schema.contains(field), "{schema}");
    }
}
