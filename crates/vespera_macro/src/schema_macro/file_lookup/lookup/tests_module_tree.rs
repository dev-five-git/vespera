//! Sources outside the `src/<module>.rs` convention: crate roots, inline
//! modules, `#[path]` modules and call-site relative (`self::` / `super::`)
//! paths.

use std::path::{Path, PathBuf};

use rstest::rstest;
use tempfile::TempDir;

use super::*;
use crate::schema_macro::crate_layout::test_call_site;
use crate::schema_macro::file_cache::{bump_epoch, facet_parses};

const TREE: &str = r#"
pub struct RootModel { pub id: i32 }
#[path = "custom/place.rs"]
pub mod placed;
pub mod models;
pub mod inline {
    pub struct InlineModel { pub id: i32 }
    pub mod deeper {
        pub struct DeepModel { pub id: i32 }
    }
}
"#;

const FILES: &[(&str, &str)] = &[
    ("custom/place.rs", "pub struct PlacedModel { pub id: i32 }"),
    (
        "models/mod.rs",
        "pub mod user;\npub struct ModsModel { pub id: i32 }",
    ),
    (
        "models/user.rs",
        "pub struct User { pub id: i32 }\nmod hidden { pub struct Hidden { pub id: i32 } }",
    ),
];

fn temp_crate(root: &str) -> (TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = TempDir::new().unwrap();
    for (path, content) in std::iter::once(&(root, TREE)).chain(FILES) {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    (dir, guard)
}

fn lookup(
    path: &str,
    call_site: Option<&Path>,
) -> Result<(StructMetadata, Vec<String>), LookupError> {
    let ty: syn::Type = syn::parse_str(path).unwrap();
    find_struct_with_call_site(&ty, call_site, 0)
}

#[rstest]
#[case::crate_root("crate::RootModel", "RootModel", "crate")]
#[case::crate_root_inline("crate::inline::InlineModel", "InlineModel", "crate::inline")]
#[case::inline_nested("inline::deeper::DeepModel", "DeepModel", "crate::inline::deeper")]
#[case::path_attribute("crate::placed::PlacedModel", "PlacedModel", "crate::placed")]
#[case::mod_rs("models::ModsModel", "ModsModel", "crate::models")]
#[case::plain_file("crate::models::user::User", "User", "crate::models::user")]
fn qualified_lookup_walks_module_tree(
    #[case] path: &str,
    #[case] name: &str,
    #[case] module: &str,
    #[values("lib.rs", "main.rs")] root: &str,
) {
    let (_dir, _guard) = temp_crate(root);
    let (metadata, module_path) = lookup(path, None).unwrap();
    assert_eq!(metadata.name, name);
    assert!(metadata.definition.contains(&format!("struct {name}")));
    assert_eq!(module_path.join("::"), module);
}

#[rstest]
#[case::self_inline(
    "self::hidden::Hidden",
    "models/user.rs",
    "crate::models::user::hidden"
)]
#[case::super_sibling("super::user::User", "models/user.rs", "crate::models::user")]
#[case::super_past_root("super::super::RootModel", "models/mod.rs", "crate")]
#[case::self_super("self::super::RootModel", "models/mod.rs", "crate")]
#[case::self_from_root("self::inline::InlineModel", "lib.rs", "crate::inline")]
fn relative_lookup_uses_call_site_module(
    #[case] path: &str,
    #[case] call_site: &str,
    #[case] module: &str,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site: PathBuf = dir.path().join("src").join(call_site);
    let (_, module_path) = lookup(path, Some(&call_site)).unwrap();
    assert_eq!(module_path.join("::"), module);
}

/// M15: a first segment the call-site module imports resolves through
/// that import (it used to be read from the crate root: `crate::user`).
#[test]
fn path_through_call_site_import() {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/handlers.rs");
    std::fs::write(
        &call_site,
        "use crate::models::user;\nuse crate::models as m;",
    )
    .unwrap();
    bump_epoch();
    let (metadata, module_path) = lookup("user::User", Some(&call_site)).unwrap();
    assert_eq!(
        (metadata.name.as_str(), module_path.join("::").as_str()),
        ("User", "crate::models::user")
    );
    let (_, module_path) = lookup("m::user::User", Some(&call_site)).unwrap();
    assert_eq!(module_path.join("::"), "crate::models::user");
    // Not imported: crate-root relative, as before.
    let (_, module_path) = lookup("models::ModsModel", Some(&call_site)).unwrap();
    assert_eq!(module_path.join("::"), "crate::models");
}

/// A `schema_type!` inside an inline `mod` resolves `super::` / `self::`,
/// that module's imports and bare names in THAT module, not the file's top
/// level (`line` is the macro call's line).
#[rstest]
#[case::super_from_inline("super::Model", 9, "a", "crate::models::user")]
#[case::bare_in_inline("Model", 4, "b", "crate::models::user::v2")]
#[case::bare_imported_in_inline("Model", 8, "a", "crate::models::user")]
// L8 (round 13): an aliased import (`use super::Model as User;`) names the
// struct it imports; it required the alias to be the struct's own name.
#[case::bare_aliased_in_inline("User", 13, "a", "crate::models::user")]
#[case::self_in_inline("self::Model", 4, "b", "crate::models::user::v2")]
#[case::top_level("Model", 1, "a", "crate::models::user")]
fn lookup_inside_an_inline_module(
    #[case] path: &str,
    #[case] line: usize,
    #[case] field: &str,
    #[case] module: &str,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/models/user.rs");
    std::fs::write(
        &call_site,
        "pub struct Model { pub a: i32 }\n\
         pub mod v2 {\n\
             pub struct Model { pub b: i32 }\n\
             // schema_type!(D from Model);\n\
         }\n\
         pub mod dto {\n\
             use super::Model;\n\
             // schema_type!(D from Model);\n\
             // schema_type!(D from super::Model);\n\
         }\n\
         pub mod alias {\n\
             use super::Model as User;\n\
             // schema_type!(D from User);\n\
         }\n",
    )
    .unwrap();
    bump_epoch();
    let ty: syn::Type = syn::parse_str(path).unwrap();
    let (metadata, module_path) = find_struct_with_call_site(&ty, Some(&call_site), line).unwrap();
    assert!(
        metadata.definition.contains(&format!("pub {field} :")),
        "{}",
        metadata.definition
    );
    assert_eq!(module_path.join("::"), module);
    // A bare name neither defined nor imported in the inline module.
    let missing: syn::Type = syn::parse_str("Hidden").unwrap();
    assert!(matches!(
        find_struct_with_call_site(&missing, Some(&call_site), 4),
        Err(LookupError::BareNotFound { .. })
    ));
}

/// A module path through an import of ANOTHER crate (`use entity::user;`)
/// is a clear error, not a lookup of `crate::user` in this crate.
#[test]
fn path_through_external_crate_import_is_an_error() {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/handlers.rs");
    std::fs::write(&call_site, "use entity::user;").unwrap();
    bump_epoch();
    let Err(err) = lookup("user::Model", Some(&call_site)) else {
        panic!("an external-crate source must be rejected");
    };
    assert!(matches!(&err, LookupError::ExternalCrate { path, .. } if path == "entity::user"));
    let message = err.to_syn_error(&quote::quote!(x)).to_string();
    assert!(message.contains("another crate"), "{message}");
}

/// L3 (round 12): a path written through a dependency crate the call site
/// never imports (`entity::user::Model`) is that crate's, not a missing
/// `src/entity/user.rs`: it used to be a NotFound listing local files.
#[rstest]
#[case::plain_extern("--extern\nentity=/deps/libentity.rlib", true)]
#[case::extern_option("--extern\npriv:entity=/deps/libentity.rlib", true)]
#[case::other_extern("--extern\nserde=/deps/libserde.rlib", false)]
#[case::no_extern_flag("", false)]
fn unimported_dependency_path_is_external(#[case] args: &str, #[case] external: bool) {
    let (_dir, _guard) = temp_crate("lib.rs");
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--crate-name\napp\n{args}"),
    );
    let err = lookup("entity::user::Model", None).unwrap_err();
    assert_eq!(
        matches!(&err, LookupError::ExternalCrate { path, .. } if path == "entity::user"),
        external,
        "{err:?}"
    );
    assert_eq!(matches!(err, LookupError::NotFound { .. }), !external);
}

/// R46-SM2-L1: written in a non-root module that neither defines nor imports
/// `entity`, `entity::user::Model` is the linked crate (rustc's extern
/// prelude), so the local `src/entity/user.rs` a same-named module would read
/// is not the one meant.
#[test]
fn unimported_extern_crate_beats_a_same_named_local_module() {
    let (dir, _guard) = temp_crate("lib.rs");
    let entity = dir.path().join("src/entity");
    std::fs::create_dir_all(&entity).unwrap();
    std::fs::write(entity.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let call_site = dir.path().join("src/routes.rs");
    std::fs::write(&call_site, "pub struct Routes;").unwrap();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--extern\nentity=/deps/libentity.rlib",
    );
    bump_epoch();
    let err = lookup("entity::user::Model", Some(&call_site)).unwrap_err();
    assert!(
        matches!(&err, LookupError::ExternalCrate { path, .. } if path == "entity::user"),
        "{err:?}"
    );
}

/// R46-SM2-L1 (control): the crate root that declares `mod entity;` itself
/// resolves `entity::user::Model` to that local module, extern or not.
#[test]
fn crate_root_declared_module_beats_the_extern_crate() {
    let (dir, _guard) = temp_crate("lib.rs");
    let entity = dir.path().join("src/entity");
    std::fs::create_dir_all(&entity).unwrap();
    std::fs::write(entity.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let root = dir.path().join("src/lib.rs");
    std::fs::write(&root, "pub mod entity;").unwrap();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--extern\nentity=/deps/libentity.rlib",
    );
    bump_epoch();
    let (found, path) = lookup("entity::user::Model", Some(&root)).unwrap();
    assert_eq!(found.name, "Model");
    assert_eq!(path, ["crate", "entity", "user"]);
}

/// L17: in an integration test, `crate::` is the test crate (`tests/`), not
/// the library's `src/`.
#[test]
fn integration_test_crate_root() {
    let (dir, _guard) = temp_crate("lib.rs");
    let tests = dir.path().join("tests");
    std::fs::create_dir_all(tests.join("common")).unwrap();
    std::fs::write(tests.join("api.rs"), "mod common;").unwrap();
    std::fs::write(
        tests.join("common/mod.rs"),
        "pub struct Shared { pub id: i32 }",
    )
    .unwrap();
    let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "api");
    bump_epoch();
    let call_site = tests.join("api.rs");
    let (metadata, module_path) = lookup("crate::common::Shared", Some(&call_site)).unwrap();
    assert_eq!(
        (metadata.name.as_str(), module_path.join("::").as_str()),
        ("Shared", "crate::common")
    );
    // From the helper itself: its module is `crate::common`.
    let (_, module_path) = lookup("Shared", Some(&tests.join("common/mod.rs"))).unwrap();
    assert_eq!(module_path.join("::"), "crate::common");
}

#[test]
fn relative_lookup_without_call_site_is_crate_relative() {
    let (_dir, _guard) = temp_crate("lib.rs");
    let (_, module_path) = lookup("self::models::ModsModel", None).unwrap();
    assert_eq!(module_path.join("::"), "crate::models");
}

#[test]
fn bare_lookup_finds_unique_inline_struct() {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/models/user.rs");
    let (metadata, module_path) = lookup("Hidden", Some(&call_site)).unwrap();
    assert_eq!(metadata.name, "Hidden");
    assert_eq!(module_path.join("::"), "crate::models::user::hidden");
    assert!(matches!(
        lookup("Missing", Some(&call_site)),
        Err(LookupError::BareNotFound { .. })
    ));
    assert!(matches!(
        lookup("Hidden", None),
        Err(LookupError::BareNotFound { .. })
    ));
}

#[rstest]
#[case::crate_root("crate::Missing", 2)]
#[case::module("models::Missing", 4)]
fn missing_struct_lists_module_files_and_crate_roots(#[case] path: &str, #[case] searched: usize) {
    let (_dir, _guard) = temp_crate("lib.rs");
    let Err(LookupError::NotFound {
        searched: files, ..
    }) = lookup(path, None)
    else {
        panic!("expected NotFound");
    };
    assert_eq!(files.len(), searched);
}

#[rstest]
#[case::main("src/main.rs", "crate")]
#[case::bin_file("src/bin/tool.rs", "crate")]
#[case::bin_dir("src/bin/tool/main.rs", "crate")]
#[case::bin_dir_module("src/bin/tool/other.rs", "crate::bin::tool::other")]
#[case::nested_main("src/models/main.rs", "crate::models::main")]
fn crate_root_files_map_to_crate(#[case] file: &str, #[case] module: &str) {
    // A `src/bin/` file is a root in its binary's build only (R27-SM1-L3).
    let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "tool");
    let module_path = file_path_to_module_path(Path::new(file), Path::new("src"));
    assert_eq!(module_path.join("::"), module);
}

fn stored_user(dir: &TempDir, file: &str) -> StructMetadata {
    let file = dir.path().join("src").join(file);
    StructMetadata::new(
        "User".to_string(),
        "pub struct User { pub stored: i32 }".to_string(),
    )
    .with_source_identity(format!("{}::User@1:11", file.display()))
}

#[test]
fn storage_module_path_reads_identity_file() {
    let (dir, _guard) = temp_crate("lib.rs");
    assert_eq!(
        storage_module_path(&stored_user(&dir, "models/user.rs"))
            .unwrap()
            .join("::"),
        "crate::models::user"
    );
    let plain = StructMetadata::new("User".to_string(), String::new());
    assert!(storage_module_path(&plain).is_none());
    let outside = plain
        .clone()
        .with_source_identity("/elsewhere/x.rs::User@1:1".to_string());
    assert!(storage_module_path(&outside).is_none());
    let malformed = plain.with_source_identity("no-at-sign".to_string());
    assert!(storage_module_path(&malformed).is_none());
}

/// A storage entry declared in an inline `mod` belongs to that module: the
/// identity's ident (and its line, when the name repeats) finds the chain.
#[rstest]
#[case::inline_mod("models/user.rs", "Hidden@2:31", "crate::models::user::hidden")]
#[case::file_top_level("models/user.rs", "User@1:11", "crate::models::user")]
#[case::nested_inline("lib.rs", "DeepModel@9:19", "crate::inline::deeper")]
#[case::unknown_ident("lib.rs", "Missing@1:1", "crate")]
#[case::unparseable_line("lib.rs", "InlineModel@x:1", "crate::inline")]
// R56-SM2B-M1: a `schema_type!` DTO has no declaration in the file, only its
// invocation line (line 9 is inside `deeper`), with or without a same-named
// declaration elsewhere (`RootModel`, line 2).
#[case::dto_invoked_in_inline_mod("lib.rs", "Dto@9:5", "crate::inline::deeper")]
#[case::dto_named_like_a_declaration_elsewhere("lib.rs", "RootModel@9:5", "crate::inline::deeper")]
#[case::declaration_at_its_own_line("lib.rs", "RootModel@2:1", "crate")]
fn storage_module_path_follows_inline_modules(
    #[case] file: &str,
    #[case] at: &str,
    #[case] expected: &str,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let file = dir.path().join("src").join(file);
    let stored = StructMetadata::new("X".to_string(), String::new())
        .with_source_identity(format!("{}::{at}", file.display()));
    assert_eq!(storage_module_path(&stored).unwrap().join("::"), expected);
}

/// The files that load the file of a stored type are parsed for its module, the
/// file itself only for a type in a fn body.
#[rstest]
#[case::at_the_top("pub struct User;", "1:11", "crate::models::user", 2)]
#[case::in_a_module("mod a { struct User; }", "1:15", "crate::models::user::a", 2)]
#[case::in_a_body(
    "mod a { fn f() { struct User; } }",
    "1:24",
    "crate::models::user::a",
    3
)]
fn the_file_of_a_stored_type_is_parsed_for_one_in_a_body(
    #[case] content: &str,
    #[case] at: &str,
    #[case] expected: &str,
    #[case] parses: usize,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let file = dir.path().join("src/models/user.rs");
    std::fs::write(&file, content).unwrap();
    bump_epoch();
    let stored = StructMetadata::new("User".to_string(), String::new())
        .with_source_identity(format!("{}::User@{at}", file.display()));
    let parsed = facet_parses();
    assert_eq!(storage_module_path(&stored).unwrap().join("::"), expected);
    assert_eq!(facet_parses() - parsed, parses);
}

#[rstest]
#[case::bare("User", None)]
#[case::qualified("models::user::User", Some("crate::models::user"))]
#[case::crate_qualified("crate::models::User", Some("crate::models"))]
fn requested_module_path_absolutizes(#[case] path: &str, #[case] expected: Option<&str>) {
    let ty: syn::Type = syn::parse_str(path).unwrap();
    assert_eq!(
        requested_module_path(&ty).unwrap().map(|m| m.join("::")),
        expected.map(str::to_string)
    );
    assert!(
        requested_module_path(&syn::parse_str("(i32, i32)").unwrap())
            .unwrap()
            .is_none()
    );
    // Unit tests have no call-site file.
    assert!(shared_call_site_module().is_none());
}

/// M4 (round 13): a source path through an import of another crate
/// (`use entity::types;` -> `types::User`) is an error, not a bare name: a
/// bare name let a same-named local `#[derive(Schema)]` win silently.
#[test]
fn requested_module_path_through_external_import_is_an_error() {
    let (dir, _guard) = temp_crate("lib.rs");
    std::fs::write(dir.path().join("src/handlers.rs"), "use entity::types;").unwrap();
    bump_epoch();
    let module = ["crate", "handlers"].map(String::from);
    let ty: syn::Type = syn::parse_str("types::User").unwrap();
    assert!(matches!(
        requested_module_path_in(&ty, Some(&module)),
        Err(LookupError::ExternalCrate { path, .. }) if path == "entity::types"
    ));
    let local: syn::Type = syn::parse_str("models::User").unwrap();
    assert_eq!(
        requested_module_path_in(&local, Some(&module)).unwrap(),
        Some(vec!["crate".to_string(), "models".to_string()])
    );
}

/// R49-SM2-L1: `::shared::user::Model` names the linked crate `shared` even
/// with a local `src/shared/user.rs` next to it and an unrelated call site, so
/// the local struct is never read (rustc would fail on the generated `From`).
#[test]
fn leading_colon_module_path_never_reads_a_same_named_local_module() {
    let (dir, _guard) = temp_crate("lib.rs");
    let shared = dir.path().join("src/shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let call_site = dir.path().join("src/routes.rs");
    std::fs::write(&call_site, "pub struct Routes;").unwrap();
    bump_epoch();
    let Err(err) = lookup("::shared::user::Model", Some(&call_site)) else {
        panic!("a leading-colon path must not read the local module");
    };
    assert!(
        matches!(&err, LookupError::ExternalCrate { path, .. } if path == "shared::user::Model"),
        "{err:?}"
    );
    let ty: syn::Type = syn::parse_str("::shared::user::Model").unwrap();
    let module = ["crate", "routes"].map(String::from);
    assert!(matches!(
        requested_module_path_in(&ty, Some(&module)),
        Err(LookupError::ExternalCrate { path, .. }) if path == "shared::user::Model"
    ));
    // The `crate::` spelling of the same module is still the local one.
    let (found, path) = lookup("crate::shared::user::Model", Some(&call_site)).unwrap();
    assert_eq!(found.name, "Model");
    assert_eq!(path, ["crate", "shared", "user"]);
}

/// Storage keyed by bare name must not answer a qualified path into another
/// module: the file lookup wins.
#[rstest]
#[case::other_module_uses_file("crate::models::user::User", "models/mod.rs", "pub id")]
#[case::same_module_uses_storage("crate::models::user::User", "models/user.rs", "pub stored")]
#[case::bare_uses_storage("User", "models/mod.rs", "pub stored")]
fn storage_hit_must_match_requested_module(
    #[case] source: &str,
    #[case] stored_in: &str,
    #[case] expected_field: &str,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let storage =
        std::collections::HashMap::from([("User".to_string(), stored_user(&dir, stored_in))]);
    let input: crate::schema_macro::SchemaTypeInput =
        syn::parse_str(&format!("UserDto from {source}")).unwrap();
    let (tokens, _) = crate::schema_macro::generate_schema_type_code(&input, &storage).unwrap();
    let rendered = tokens.to_string();
    assert!(rendered.contains(expected_field), "{rendered}");
}

/// M15: a qualified path the file lookup cannot find is an error, also when
/// a same-named schema of another module is stored (it used to be used).
#[rstest]
#[case::other_module_stored(
    Some("models/mod.rs"),
    "note: `User` exists in `crate::models`, which is not the requested module"
)]
#[case::nothing_stored(None, "")]
fn missing_qualified_source_never_falls_back(#[case] stored_in: Option<&str>, #[case] note: &str) {
    let (dir, _guard) = temp_crate("lib.rs");
    let storage: std::collections::HashMap<_, _> = stored_in
        .map(|file| ("User".to_string(), stored_user(&dir, file)))
        .into_iter()
        .collect();
    let input: crate::schema_macro::SchemaTypeInput =
        syn::parse_str("UserDto from crate::nowhere::User").unwrap();
    let error = crate::schema_macro::generate_schema_type_code(&input, &storage).unwrap_err();
    let messages: Vec<String> = error.into_iter().map(|e| e.to_string()).collect();
    assert!(messages[0].contains("User"), "{messages:?}");
    assert_eq!(messages.get(1).map_or("", String::as_str), note);
}

/// A crate whose `models` module re-exports `user::User` and whose
/// `user.rs` imports the field type `Money` from `crate::common`.
fn reexporting_crate() -> (TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = TempDir::new().unwrap();
    for (path, content) in [
        ("lib.rs", "pub mod common;\npub mod models;"),
        ("common.rs", "pub struct Money(pub i64);"),
        (
            "models/mod.rs",
            "pub mod user;\npub use user::User;\npub use user::Model as Account;",
        ),
        (
            "models/user.rs",
            "use crate::common::Money;\npub struct User { pub price: Money }\npub struct Model { pub owner: Money }",
        ),
    ] {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    (dir, guard)
}

fn stored_priced_user(dir: &TempDir) -> StructMetadata {
    let file = dir.path().join("src/models/user.rs");
    StructMetadata::new(
        "User".to_string(),
        "pub struct User { pub price: Money }".to_string(),
    )
    .with_source_identity(format!("{}::User@2:12", file.display()))
}

/// MED-1 / MED-2: a trusted storage hit takes its defining module, not the
/// path as written (`models::user::Money` names a private import), and a
/// path through a `pub use` re-export names the same item - with and
/// without a storage entry.
#[rstest]
#[case::relative_path_storage("models::user::User", true)]
#[case::reexport_storage("crate::models::User", true)]
#[case::reexport_file_lookup("crate::models::User", false)]
fn field_types_resolve_from_the_defining_module(#[case] source: &str, #[case] stored: bool) {
    let (dir, _guard) = reexporting_crate();
    let storage: std::collections::HashMap<_, _> = stored
        .then(|| ("User".to_string(), stored_priced_user(&dir)))
        .into_iter()
        .collect();
    let input: crate::schema_macro::SchemaTypeInput =
        syn::parse_str(&format!("UserDto from {source}")).unwrap();
    let (tokens, _) = crate::schema_macro::generate_schema_type_code(&input, &storage).unwrap();
    let rendered = tokens.to_string();
    assert!(
        rendered.contains("price : crate :: common :: Money"),
        "{rendered}"
    );
}

/// T-1: of cfg twins the lookup takes the one the build compiles, and a
/// `#[cfg(any())]` struct (or inline module) is no definition at all.
#[rstest]
#[case::pg_enabled("--cfg\nfeature=\"pg\"", "pub big")]
#[case::pg_disabled("--cfg\nfeature=\"other\"", "pub small")]
fn cfg_inactive_structs_are_skipped(#[case] cfg: &str, #[case] expected: &str) {
    let dir = TempDir::new().unwrap();
    let user = dir.path().join("src/models/user.rs");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(
        &user,
        "#[cfg(feature = \"pg\")] pub struct User { pub big: i64 }\n\
         #[cfg(not(feature = \"pg\"))] pub struct User { pub small: i32 }\n\
         #[cfg(any())] pub struct Dead { pub id: i32 }\n\
         #[cfg(any())] mod gone { pub struct Gone { pub id: i32 } }",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--crate-name\napp\n{cfg}"),
    );
    bump_epoch();
    let (metadata, _) = lookup("crate::models::user::User", None).unwrap();
    assert!(
        metadata.definition.contains(expected),
        "{}",
        metadata.definition
    );
    assert!(matches!(
        lookup("crate::models::user::Dead", None),
        Err(LookupError::NotFound { .. })
    ));
    assert!(matches!(
        lookup("Gone", Some(&user)),
        Err(LookupError::BareNotFound { .. })
    ));
    let items = syn::parse_file(&std::fs::read_to_string(&user).unwrap())
        .unwrap()
        .items;
    let in_items = crate::schema_macro::module_scope::struct_in_items(&items, "User").unwrap();
    assert!(in_items.contains(expected), "{in_items}");
}

/// MED-2 (round 12): a parent declaring the module with `#[path]` (one cfg
/// twin of it) or inline overrides `src/<module>.rs`: the fast path used to
/// read the plain file whatever the declaration said.
#[rstest]
#[case::redirected_twin_on("--cfg\nfeature=\"v2\"", "crate::models::Model", "pub v2")]
#[case::redirected_twin_off("--cfg\nfeature=\"other\"", "crate::models::Model", "pub v1")]
#[case::nested_redirect("--cfg\nfeature=\"v2\"", "crate::models::user::User", "pub v2_user")]
#[case::inline_parent("--cfg\nfeature=\"other\"", "crate::shadow::Model", "pub inline")]
fn parent_declarations_override_the_module_file(
    #[case] cfg: &str,
    #[case] path: &str,
    #[case] expected: &str,
) {
    let dir = TempDir::new().unwrap();
    let files = [
        (
            "lib.rs",
            "#[cfg(feature = \"v2\")] #[path = \"models_v2.rs\"] pub mod models;\n\
             #[cfg(not(feature = \"v2\"))] pub mod models;\n\
             pub mod shadow { pub struct Model { pub inline: i32 } }",
        ),
        (
            "models.rs",
            "pub mod user;\npub struct Model { pub v1: i32 }",
        ),
        ("models/user.rs", "pub struct User { pub v1_user: i32 }"),
        (
            "models_v2.rs",
            "pub mod user;\npub struct Model { pub v2: i32 }",
        ),
        // A `#[path]` file is mod-rs like: its `mod user;` is `src/user.rs`.
        ("user.rs", "pub struct User { pub v2_user: i32 }"),
        ("shadow.rs", "pub struct Model { pub stale: i32 }"),
    ];
    for (file, content) in files {
        let file = dir.path().join("src").join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--crate-name\napp\n{cfg}"),
    );
    bump_epoch();
    let (metadata, _) = lookup(path, None).unwrap();
    assert!(
        metadata.definition.contains(expected),
        "{}",
        metadata.definition
    );
    let module: Vec<String> = path
        .rsplit_once("::")
        .unwrap()
        .0
        .split("::")
        .map(String::from)
        .collect();
    let items = crate::schema_macro::module_scope::module_items(&module).unwrap();
    let name = path.rsplit("::").next().unwrap();
    let in_items = crate::schema_macro::module_scope::struct_in_items(&items, name).unwrap();
    assert!(in_items.contains(expected), "{in_items}");
}

#[test]
fn reexported_module_follows_crate_imports_only() {
    let (_dir, _guard) = reexporting_crate();
    let module = |path: &str| path.split("::").map(str::to_string).collect::<Vec<_>>();
    assert_eq!(
        reexported_module(&module("crate::models"), "User"),
        Some(module("crate::models::user"))
    );
    // Defined there (no re-export) and unknown names stay put.
    assert_eq!(
        reexported_module(&module("crate::models::user"), "User"),
        None
    );
    assert_eq!(reexported_module(&module("crate::models"), "Missing"), None);
    // L4 (round 12): an `as` alias is followed to the item it renames.
    assert_eq!(reexported_module(&module("crate::models"), "Account"), None);
    assert_eq!(
        reexported_item(&module("crate::models"), "Account"),
        Some((module("crate::models::user"), "Model".to_string()))
    );
    let (metadata, defined_in) = lookup("crate::models::Account", None).unwrap();
    assert!(
        metadata.definition.contains("owner"),
        "{}",
        metadata.definition
    );
    assert_eq!(defined_in.join("::"), "crate::models::user");
}

/// A bare source name: the call-site file's own definition is preferred
/// over a storage entry derived in another file; an entry of the call-site
/// file itself, one without a (well-formed) identity, or a name the file does
/// not define keeps the storage entry.
#[test]
fn call_site_definition_prefers_the_local_struct() {
    let (dir, _guard) = temp_crate("lib.rs");
    let lib = dir.path().join("src/lib.rs");
    let stored = |identity: Option<String>| StructMetadata {
        source_identity: identity,
        ..StructMetadata::new("RootModel".to_string(), String::new())
    };
    let ty: syn::Type = syn::parse_str("RootModel").unwrap();
    let other = format!(
        "{}::RootModel@1:1",
        dir.path().join("src/other.rs").display()
    );
    let (found, module) = call_site_definition_in(&stored(Some(other.clone())), &ty, &lib, 0)
        .expect("the call-site file defines RootModel");
    assert!(
        found.definition.contains("RootModel"),
        "{}",
        found.definition
    );
    assert_eq!(module, ["crate"]);
    let own = format!("{}::RootModel@2:1", lib.display());
    assert!(call_site_definition_in(&stored(Some(own)), &ty, &lib, 0).is_none());
    assert!(call_site_definition_in(&stored(None), &ty, &lib, 0).is_none());
    assert!(call_site_definition_in(&stored(Some("no-position".into())), &ty, &lib, 0).is_none());
    assert!(call_site_definition_in(&stored(Some("file@1:1".into())), &ty, &lib, 0).is_none());
    let missing: syn::Type = syn::parse_str("Missing").unwrap();
    assert!(call_site_definition_in(&stored(Some(other)), &missing, &lib, 0).is_none());
}

/// M1 (round 18): an entry of the call-site file itself is trusted only when
/// the bare name resolves to its module there; in a sibling inline `mod`
/// the name is that module's own same-named struct (it used to take the
/// other module's `#[derive(Schema)]` silently).
#[test]
fn call_site_definition_checks_the_inline_module_of_an_own_entry() {
    let (dir, _guard) = temp_crate("lib.rs");
    let models = dir.path().join("src/models.rs");
    std::fs::write(
        &models,
        "pub mod a {\n    pub struct User { pub x: i32 }\n}\npub mod b {\n    pub struct User { pub y: String }\n    // schema_type!(UserDto from User);\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub mod models;\n").unwrap();
    bump_epoch();
    let stored = StructMetadata {
        source_identity: Some(format!("{}::User@2:16", models.display())),
        ..StructMetadata::new("User".to_string(), String::new())
    };
    let ty: syn::Type = syn::parse_str("User").unwrap();
    let invoked_on = |line: usize| {
        let _site = test_call_site::expand_at(models.clone(), line);
        call_site_definition(&stored, &ty, None)
    };
    let (found, module) = invoked_on(6).expect("`User` in `mod b` is `b::User`");
    assert!(found.definition.contains('y'), "{}", found.definition);
    assert_eq!(module.join("::"), "crate::models::b");
    // Called inside `mod a`, the name is the stored entry itself.
    assert!(invoked_on(2).is_none());
    // Nothing is beside a call site the compiler does not name.
    assert!(call_site_definition(&stored, &ty, None).is_none());
}

/// L6 (round 14): a bare source name follows a `use` import at a file's top
/// level too (it did only inside an inline `mod`), and both follow `pub use`
/// re-export chains; a name neither defined nor imported stays not found.
#[rstest]
#[case::top_level_import("Model", 1, "crate::models::user")]
#[case::top_level_reexport("User", 1, "crate::models::user")]
#[case::inline_reexport("User", 6, "crate::models::user")]
#[case::reexport_missing("Gone", 1, "")]
#[case::external_import("Foreign", 1, "other_crate::Foreign")]
#[case::unknown("Nothing", 1, "")]
fn bare_lookup_follows_imports_and_reexports(
    #[case] name: &str,
    #[case] line: usize,
    #[case] module: &str,
) {
    let (dir, _guard) = temp_crate("lib.rs");
    let src = dir.path().join("src");
    std::fs::write(src.join("lib.rs"), "pub mod models;\npub mod routes;").unwrap();
    std::fs::write(
        src.join("models/mod.rs"),
        "pub mod user;\npub use user::User;\npub use user::Gone;",
    )
    .unwrap();
    std::fs::write(
        src.join("models/user.rs"),
        "pub struct Model { pub m: i32 }\npub struct User { pub u: i32 }",
    )
    .unwrap();
    let call_site = src.join("routes.rs");
    std::fs::write(
        &call_site,
        "use crate::models::user::Model;\n\
         use crate::models::{User, Gone};\n\
         use other_crate::Foreign;\n\
         pub mod dto {\n\
             use crate::models::User;\n\
             // schema_type!(D from User);\n\
         }\n",
    )
    .unwrap();
    bump_epoch();
    let ty: syn::Type = syn::parse_str(name).unwrap();
    let result = find_struct_with_call_site(&ty, Some(&call_site), line);
    if module.is_empty() {
        assert!(
            matches!(result, Err(LookupError::BareNotFound { .. })),
            "{result:?}"
        );
        return;
    }
    // R36-SM2-01: a name imported from another crate is that crate's, not a
    // `BareNotFound` (which would send the caller to a qualified path).
    if module == "other_crate::Foreign" {
        assert!(
            matches!(&result, Err(LookupError::ExternalCrate { path, .. }) if path.as_str() == module),
            "{result:?}"
        );
        return;
    }
    let (metadata, module_path) = result.unwrap();
    assert_eq!(metadata.name, name);
    assert!(metadata.definition.contains(&format!("struct {name}")));
    assert_eq!(module_path.join("::"), module);
}

/// R32-SM1-L1 / R32-SM3-L1: a struct twin the compiler drops through
/// `cfg_attr(p, cfg(q))` is not the definition, in either declaration order
/// (the disabled one first is the one the first-wins lookup used to take).
#[rstest]
#[case::pg_enabled("--cfg\nfeature=\"pg\"", "pub big")]
#[case::pg_disabled("--cfg\nfeature=\"other\"", "pub small")]
fn cfg_attr_inactive_structs_are_skipped(#[case] cfg: &str, #[case] expected: &str) {
    let dir = TempDir::new().unwrap();
    let user = dir.path().join("src/models/user.rs");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(
        &user,
        "#[cfg_attr(feature = \"pg\", cfg(any()))] pub struct User { pub small: i32 }\n\
         #[cfg_attr(not(feature = \"pg\"), cfg(any()))] pub struct User { pub big: i64 }\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--crate-name\napp\n{cfg}"),
    );
    bump_epoch();
    let (metadata, _) = lookup("crate::models::user::User", None).unwrap();
    assert!(
        metadata.definition.contains(expected),
        "{}",
        metadata.definition
    );
}

/// R32-SM1-L1: a `#[path]` module declared twice under `cfg_attr` twins is
/// descended into the one the compiler keeps.
#[rstest]
#[case::pg_enabled("--cfg\nfeature=\"pg\"", "pub big")]
#[case::pg_disabled("--cfg\nfeature=\"other\"", "pub small")]
fn cfg_attr_inactive_module_twins_are_not_descended(#[case] cfg: &str, #[case] expected: &str) {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "#[cfg_attr(feature = \"pg\", cfg(any()))]\n#[path = \"old.rs\"]\npub mod models;\n\
         #[cfg_attr(not(feature = \"pg\"), cfg(any()))]\n#[path = \"new.rs\"]\npub mod models;\n",
    )
    .unwrap();
    std::fs::write(src.join("old.rs"), "pub struct User { pub small: i32 }\n").unwrap();
    std::fs::write(src.join("new.rs"), "pub struct User { pub big: i64 }\n").unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        format!("rustc\n--crate-name\napp\n{cfg}"),
    );
    bump_epoch();
    let (metadata, _) = lookup("crate::models::User", None).unwrap();
    assert!(
        metadata.definition.contains(expected),
        "{}",
        metadata.definition
    );
}

/// R50-SM2-L1: without a call-site file the linked crate still wins over a
/// same-named local module, as with a call site that does not import it.
#[test]
fn unimported_extern_crate_beats_a_local_module_without_a_call_site() {
    let (dir, _guard) = temp_crate("lib.rs");
    let entity = dir.path().join("src/entity");
    std::fs::create_dir_all(&entity).unwrap();
    std::fs::write(entity.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--extern\nentity=/deps/libentity.rlib",
    );
    bump_epoch();
    let err = lookup("entity::user::Model", None).unwrap_err();
    assert!(
        matches!(&err, LookupError::ExternalCrate { path, .. } if path == "entity::user"),
        "{err:?}"
    );
}

/// R50-SM2-L1: a call site that imports `entity` from this crate
/// (`use crate::models::entity;`) names that local module even with an
/// `--extern entity`, so a missing file is `NotFound`, not the linked crate.
#[test]
fn local_import_named_like_an_extern_crate_is_not_external() {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/handlers.rs");
    std::fs::write(&call_site, "use crate::models::entity;").unwrap();
    let _args = crate::env_access::test_env::set_var(
        crate::env_access::COMPILER_ARGS_KEY,
        "rustc\n--crate-name\napp\n--extern\nentity=/deps/libentity.rlib",
    );
    bump_epoch();
    let err = lookup("entity::user::Model", Some(&call_site)).unwrap_err();
    assert!(matches!(err, LookupError::NotFound { .. }), "{err:?}");
}

/// R69-SM2-L1: `::Model` (no module segments) names an extern crate's item, so
/// it is refused as external and never read as the call-site file's own
/// `Model`; the bare `Model` still reads that file.
#[test]
fn leading_colon_bare_name_never_reads_the_call_site_struct() {
    let (dir, _guard) = temp_crate("lib.rs");
    let call_site = dir.path().join("src/routes.rs");
    std::fs::write(&call_site, "pub struct Model { pub id: i32 }").unwrap();
    bump_epoch();
    let Err(err) = lookup("::Model", Some(&call_site)) else {
        panic!("a leading-colon bare name must not read the call-site struct");
    };
    assert!(
        matches!(&err, LookupError::ExternalCrate { path, .. } if path == "Model"),
        "{err:?}"
    );
    let ty: syn::Type = syn::parse_str("::Model").unwrap();
    let module = ["crate", "routes"].map(String::from);
    assert!(matches!(
        requested_module_path_in(&ty, Some(&module)),
        Err(LookupError::ExternalCrate { path, .. }) if path == "Model"
    ));
    let (found, _) = lookup("Model", Some(&call_site)).unwrap();
    assert_eq!(found.name, "Model");
}
