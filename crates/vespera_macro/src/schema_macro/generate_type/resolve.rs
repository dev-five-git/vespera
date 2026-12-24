//! Which struct a `schema_type!` source names: the `SCHEMA_STORAGE` entry
//! (no file I/O) when it is the requested one, else a file lookup.

use std::borrow::Cow;
use std::collections::HashMap;

use super::super::file_lookup::{
    LookupError, call_site_definition, find_struct_from_path_detailed, reexported_item,
    reexported_module, requested_module_path_in, storage_module_path,
};
use super::super::input::SchemaTypeInput;
use super::super::module_scope::{Resolved, module_scope, resolve_name};
use crate::metadata::StructMetadata;

/// The source struct and the module it is defined in.
///
/// The storage-then-file-lookup resolution is identical for qualified
/// (`crate::models::user::Model`) and simple (`Model`) source paths, and
/// `find_struct_from_path_detailed` runs at most once (a miss used to re-run
/// the whole candidate scan just to surface the error).
///
/// The module path is the defining file's (overriding the path as written:
/// `models::user::User` / `super::User` would re-root every field type and
/// serde path against it), so relative relation paths like
/// `super::user::Entity` resolve correctly. `call_site`: the module the
/// macro is invoked in (`None`: unknown).
pub(super) fn resolve_source<'a>(
    input: &SchemaTypeInput,
    source_type_name: &str,
    schema_storage: &'a HashMap<String, StructMetadata>,
    call_site: Option<&[String]>,
) -> syn::Result<(Cow<'a, StructMetadata>, Option<Vec<String>>)> {
    // A path through another crate's import is an error: read as a bare
    // name, a same-named local `#[derive(Schema)]` used to be taken.
    let requested = requested_module_path_in(&input.source_type, call_site)
        .map_err(|err| err.to_syn_error(&input.source_type))?;
    let bare = requested.is_none();
    let resolved = resolve_found(
        input,
        source_type_name,
        schema_storage,
        requested,
        call_site,
    )?;
    if let (true, Some(defined_in)) = (bare, &resolved.1)
        && let Err(error) =
            ensure_bare_name_in_scope(&input.source_type, source_type_name, defined_in, call_site)
    {
        // Another module's type of that name: the one in scope may be stored
        // under a schema name of its own (`name = ".."`).
        return super::super::stored_item(schema_storage, source_type_name, None, call_site)
            .map(|(found, module)| (Cow::Borrowed(found), Some(module)))
            .ok_or(error);
    }
    Ok(resolved)
}

/// [`resolve_source`] before the bare-name scope check (`requested`: the
/// module the source path names, `None` for a bare name).
fn resolve_found<'a>(
    input: &SchemaTypeInput,
    source_type_name: &str,
    schema_storage: &'a HashMap<String, StructMetadata>,
    requested: Option<Vec<String>>,
    call_site: Option<&[String]>,
) -> syn::Result<(Cow<'a, StructMetadata>, Option<Vec<String>>)> {
    let schema_name_hint = input.schema_name.as_deref();
    // Storage is keyed by the bare struct name, so a qualified source path
    // only trusts a storage entry whose defining file belongs to the
    // requested module (`crate::a::User` must not pick `crate::b::User`'s
    // derive); otherwise the file lookup decides, the storage entry being the
    // fallback when the file lookup cannot find the struct either.
    let storage_hit = super::super::storage_entry(schema_storage, source_type_name);
    let storage_module = storage_hit.and_then(storage_module_path);
    // Same-named items of several modules (one stored definition): a bare
    // name is the variant of the module it resolves to at the call site (a
    // `use crate::first::Page;` read the last-derived `second::Page`).
    let variant = storage_hit
        .filter(|_| requested.is_none())
        .and_then(|stored| {
            let module = super::super::bare_name_module(&input.source_type, call_site?.to_vec())?;
            crate::schema_impl::variants::in_module(&stored.name, &module)
                .map(|found| (found, module))
        });
    if let Some((found, module)) = variant {
        return Ok((Cow::Owned(found), Some(module)));
    }
    // A bare name resolves in the call-site file: a definition there wins
    // over a same-named `#[derive(Schema)]` another file registered.
    let local = storage_hit
        .filter(|_| requested.is_none())
        .and_then(|stored| call_site_definition(stored, &input.source_type, schema_name_hint));
    let storage_trusted = local.is_none()
        && match (&requested, &storage_module) {
            // A re-export (`pub use user::User;` in `models`) names the same item.
            (Some(requested), Some(defined_in)) => {
                requested == defined_in
                    || reexported_module(requested, source_type_name).as_ref() == Some(defined_in)
            }
            // A qualified path with an entry of unknown module (outside `src/`)
            // is no proof of the requested item: the file lookup decides.
            (Some(_), None) => false,
            // A bare name imported from another crate is not the stored item
            // of this crate, whatever module the entry was derived in (R36-SM2-01).
            (None, _) => !imported_from_another_crate(source_type_name, call_site),
        };
    match storage_hit {
        Some(found) if storage_trusted => {
            // The defining file's module, else the absolute requested one
            // (`None`: the path as written).
            Ok((Cow::Borrowed(found), storage_module.or(requested)))
        }
        _ => {
            // A same-named schema of ANOTHER module is never a fallback
            // (it used to be used silently).
            let lookup: Result<(StructMetadata, Vec<String>), _> = local.map_or_else(
                || find_struct_from_path_detailed(&input.source_type, schema_name_hint),
                Ok,
            );
            let error = match lookup {
                Ok((found, module_path)) => return Ok((Cow::Owned(found), Some(module_path))),
                Err(error) => error,
            };
            let stored = super::super::stored_item(
                schema_storage,
                source_type_name,
                requested.clone(),
                call_site,
            );
            if let Some((found, module)) = stored {
                return Ok((Cow::Borrowed(found), Some(module)));
            }
            match storage_hit {
                // An entry whose module is unknown stands in when the file
                // lookup finds nothing (the fallback the doc above describes).
                Some(stored) if storage_module.is_none() && lookup_failure_falls_back(&error) => {
                    Ok((Cow::Borrowed(stored), requested))
                }
                _ => Err(with_module_note(
                    error.to_syn_error(&input.source_type),
                    &input.source_type,
                    source_type_name,
                    storage_module.as_deref(),
                )),
            }
        }
    }
}

/// Whether a failed file lookup leaves an entry of unknown module standing in
/// for the source: only when no file of the requested module could be found
/// (or no manifest dir exists to look in). A path through another crate
/// (`LookupError::ExternalCrate`) is an error: a same-named local entry is
/// not that crate's item (R25-SM2-01).
fn lookup_failure_falls_back(err: &LookupError) -> bool {
    matches!(
        err,
        LookupError::NotFound { .. }
            | LookupError::BareNotFound { .. }
            | LookupError::MissingManifestDir
    )
}

/// Whether the call site imports the bare `name` from another crate
/// (`use entity::user::Model;`): a stored `#[derive(Schema)]` of that name
/// is then not the imported struct (R36-SM2-01).
fn imported_from_another_crate(name: &str, call_site: Option<&[String]>) -> bool {
    call_site.is_some_and(|module| {
        matches!(
            resolve_name(&[name.to_string()], module),
            Resolved::Path(path) if path.first().is_some_and(|root| root != "crate")
        )
    })
}

/// A bare source name must be in scope at the call site (R24-SM2-F1): the
/// generated `impl From<Name>` and the other uses of the source type name it
/// as written. A struct of another module that the call site does not import
/// (or of an inline module) cannot be named there, so the call asks for a
/// path instead. Judged only when the call-site module is located.
fn ensure_bare_name_in_scope(
    source_type: &syn::Type,
    name: &str,
    defined_in: &[String],
    call_site: Option<&[String]>,
) -> syn::Result<()> {
    let Some(call_site) = call_site else {
        return Ok(());
    };
    let Some(scope) = module_scope(call_site) else {
        return Ok(());
    };
    if call_site == defined_in {
        return Ok(());
    }
    match resolve_name(&[name.to_string()], call_site) {
        // The import must name the module the stored entry is defined in
        // (through a `pub use` re-export too), not just any module (R36-SM2-01).
        Resolved::Path(mut path) => {
            // The name it has there (`use prelude::User as Person;`).
            let ident = path.pop().unwrap_or_default();
            let module = reexported_item(&path, &ident).map_or(path, |(defined_in, _)| defined_in);
            if module == defined_in {
                return Ok(());
            }
            Err(syn::Error::new_spanned(
                source_type,
                format!(
                    "schema_type!: `{name}` is imported from `{}`, not from `{}`, which defines it; name it with its full path (`{}::{name}`) or import it",
                    module.join("::"),
                    defined_in.join("::"),
                    defined_in.join("::")
                ),
            ))
        }
        Resolved::Unknown => {
            // An external glob (`use entity::*;`) may also supply the name
            // from another crate (R50-SM2-L2): the note says so, while the
            // not-imported diagnostic stays (the glob need not supply it).
            let path = defined_in.join("::");
            let note = scope
                .globs
                .iter()
                .find(|glob| glob.first().is_some_and(|root| root != "crate"))
                .map(|glob| {
                    format!(
                        " (an external glob, `{}::*`, may also supply `{name}`)",
                        glob.join("::")
                    )
                })
                .unwrap_or_default();
            Err(syn::Error::new_spanned(
                source_type,
                format!(
                    "schema_type!: `{name}` is defined in `{path}`, which this module does not import; name it with its full path (`{path}::{name}`) or import it{note}"
                ),
            ))
        }
    }
}

/// `error`, plus a note naming the module a same-named schema lives in.
fn with_module_note(
    mut error: syn::Error,
    source_type: &syn::Type,
    source_type_name: &str,
    storage_module: Option<&[String]>,
) -> syn::Error {
    if let Some(module) = storage_module {
        error.combine(syn::Error::new_spanned(
            source_type,
            format!(
                "note: `{source_type_name}` exists in `{}`, which is not the requested module",
                module.join("::")
            ),
        ));
    }
    error
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::metadata::StructMetadata;
    use crate::schema_macro::file_cache::bump_epoch;
    use crate::schema_macro::input::SchemaTypeInput;

    /// A temp crate holding `files` (paths relative to its root).
    fn crate_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for (path, content) in files {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
        dir
    }

    fn path(segments: &[&str]) -> Vec<String> {
        segments.iter().map(ToString::to_string).collect()
    }

    /// R24-SM2-F1: a bare source name the call site cannot name is refused
    /// (an inline module's struct, or one of another module the call site
    /// does not import); an import, a local definition or an unlocated call
    /// site are not.
    #[rstest::rstest]
    #[case::not_imported(
        "pub mod user { pub mod entity { pub struct Model; } }",
        &["crate", "user", "entity"],
        &["crate"],
        true
    )]
    #[case::imported(
        "pub mod user { pub mod entity { pub struct Model; } }\nuse user::entity::Model;",
        &["crate", "user", "entity"],
        &["crate"],
        false
    )]
    #[case::same_module("pub struct Model;", &["crate"], &["crate"], false)]
    #[case::imported_from_another_module(
        "pub mod user { pub mod entity { pub struct Model; } }
use crate::other::Model;",
        &["crate", "user", "entity"],
        &["crate"],
        true
    )]
    #[case::unlocated_call_site(
        "pub mod user { pub mod entity { pub struct Model; } }",
        &["crate", "user", "entity"],
        &["crate", "gone"],
        false
    )]
    fn bare_source_names_must_be_in_scope(
        #[case] lib: &str,
        #[case] defined_in: &[&str],
        #[case] call_site: &[&str],
        #[case] refused: bool,
    ) {
        let dir = crate_with(&[("src/lib.rs", lib)]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let source: syn::Type = syn::parse_str("Model").unwrap();
        let result =
            ensure_bare_name_in_scope(&source, "Model", &path(defined_in), Some(&path(call_site)));
        assert_eq!(result.is_err(), refused, "{result:?}");
        if let Err(error) = result {
            assert!(
                error.to_string().contains("crate::user::entity::Model"),
                "{error}"
            );
        }
    }

    /// R36-SM2-01: a bare name the call site imports from another crate
    /// (`use entity::user::Model;`) is refused, not the same-named
    /// `#[derive(Schema)]` of this crate stored under the same name.
    #[test]
    fn bare_extern_import_is_not_replaced_by_a_same_named_entry() {
        let dir = crate_with(&[
            (
                "src/lib.rs",
                "pub mod models;
pub mod routes;",
            ),
            ("src/models.rs", "pub mod memo;"),
            (
                "src/models/memo.rs",
                "pub struct Model { pub id: i32, pub title: String }",
            ),
            ("src/routes.rs", "use entity::user::Model;"),
        ]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let memo = dir.path().join("src/models/memo.rs");
        let stored = StructMetadata {
            source_identity: Some(format!("{}::Model@1:1", memo.display())),
            ..StructMetadata::new(
                "Model".to_string(),
                "pub struct Model { pub id: i32, pub title: String }".to_string(),
            )
        };
        let storage = HashMap::from([("Model".to_string(), stored)]);
        let _call_site =
            crate::schema_macro::file_lookup::set_test_call_site_module("crate::routes");
        bump_epoch();
        let routes = path(&["crate", "routes"]);
        assert!(
            imported_from_another_crate("Model", Some(&routes)),
            "the call site imports `Model` from another crate"
        );
        let input: SchemaTypeInput = syn::parse_str("UserDto from Model").unwrap();
        let error = resolve_source(&input, "Model", &storage, Some(&routes))
            .expect_err("the extern import must not resolve to the local entry");
        // The file lookup's own not-found diagnostic, not the stored-entry
        // fallback (which would have been `Ok`).
        assert!(
            error.to_string().contains("not found"),
            "not-found diagnostic expected: {error}"
        );
    }

    /// R50-SM2-L2 / R51-SM2-L2: `use entity::*;` may also supply the bare
    /// `Model` from another crate, but the glob need not supply it: the
    /// not-imported diagnostic stays, with a note that the glob may.
    #[test]
    fn bare_name_under_an_extern_glob_keeps_the_not_imported_diagnostic() {
        let dir = crate_with(&[(
            "src/lib.rs",
            "pub mod models { pub mod memo { pub struct Model; } }\nuse entity::*;\n",
        )]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let source: syn::Type = syn::parse_str("Model").unwrap();
        let error = ensure_bare_name_in_scope(
            &source,
            "Model",
            &path(&["crate", "models", "memo"]),
            Some(&path(&["crate"])),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("does not import"), "{error}");
        assert!(error.contains("`crate::models::memo::Model`"), "{error}");
        assert!(
            error.contains("an external glob, `entity::*`, may also supply `Model`"),
            "{error}"
        );
        assert!(!error.contains("in another crate"), "{error}");
    }

    /// Two models, each with a `schema_type!(Schema from Model, ..)` beside it,
    /// and the storage of a crate where only the second has a schema name of
    /// its own (`plain`) or both do. A DTO of either used to be refused, or
    /// read as the other module's.
    #[rstest::rstest]
    #[case::qualified("crate::memo::Schema", "crate::routes", "", "Memo")]
    #[case::the_other_module("crate::user::Schema", "crate::routes", "", "User")]
    #[case::beside_it("Schema", "crate::user", "", "User")]
    #[case::imported("Schema", "crate::routes", "use crate::user::Schema;", "User")]
    #[case::renamed_import("Own", "crate::routes", "use crate::user::Schema as Own;", "User")]
    #[case::glob_import("Schema", "crate::routes", "use crate::user::*;", "User")]
    #[case::reexport("crate::UserSchema", "crate::routes", "", "User")]
    #[case::import_of_a_reexport("Own", "crate::routes", "use crate::UserSchema as Own;", "User")]
    #[case::not_in_scope("Schema", "crate::routes", "", "")]
    #[case::another_module("crate::routes::Schema", "crate::routes", "", "")]
    fn a_dto_is_the_one_of_its_module(
        #[case] source: &str,
        #[case] call_site: &str,
        #[case] routes: &str,
        #[case] expected: &str,
        #[values(false, true)] plain: bool,
    ) {
        let dir = crate_with(&[
            (
                "src/lib.rs",
                "pub mod memo;\npub mod user;\npub mod routes;\npub use user::Schema as UserSchema;",
            ),
            (
                "src/memo.rs",
                "pub struct Model;\nschema_type!(Schema from Model);",
            ),
            (
                "src/user.rs",
                "pub struct Model;\nschema_type!(Schema from Model, name = \"User\");",
            ),
            ("src/routes.rs", routes),
        ]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let entry = |name: &str, file: &str, renamed: bool| StructMetadata {
            rust_ident: renamed.then(|| "Schema".to_string()),
            source_identity: Some(format!(
                "{}::Schema@2:14",
                dir.path().join("src").join(file).display()
            )),
            ..StructMetadata::new(name.to_string(), "pub struct Schema;".to_string())
        };
        let memo = if plain { "Schema" } else { "Memo" };
        let storage = HashMap::from([
            (memo.to_string(), entry(memo, "memo.rs", !plain)),
            ("User".to_string(), entry("User", "user.rs", true)),
        ]);
        let input: SchemaTypeInput = syn::parse_str(&format!("Dto from {source}")).unwrap();
        let name = source.rsplit("::").next().unwrap();
        let call_site: Vec<String> = call_site.split("::").map(str::to_string).collect();
        let found = resolve_source(&input, name, &storage, Some(&call_site));
        if expected.is_empty() {
            let error = found.unwrap_err().to_string();
            assert!(
                error.contains("not found") || error.contains("does not import"),
                "{error}"
            );
            return;
        }
        let expected = if expected == "Memo" { memo } else { expected };
        let (found, module) = found.unwrap();
        assert_eq!(found.name, expected);
        let module = module.unwrap().join("::");
        assert_eq!(module == "crate::user", expected == "User", "{module}");
    }

    /// A DTO named by a keyword: the source path writes it with its `r#`, the
    /// storage and the module scopes know it without (it was "not found").
    #[rstest::rstest]
    #[case::qualified("crate::dto::r#type", "")]
    #[case::imported("r#type", "use crate::dto::r#type;")]
    #[case::renamed_import("Own", "use crate::dto::r#type as Own;")]
    #[case::glob_import("r#type", "use crate::dto::*;")]
    fn a_raw_named_dto_is_found(#[case] source: &str, #[case] routes: &str) {
        let dir = crate_with(&[
            ("src/lib.rs", "pub mod dto;\npub mod routes;"),
            ("src/dto.rs", "schema_type!(r#type from crate::User);"),
            ("src/routes.rs", routes),
        ]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let file = dir.path().join("src").join("dto.rs");
        let storage = HashMap::from([(
            "type".to_string(),
            StructMetadata {
                source_identity: Some(format!("{}::type@1:14", file.display())),
                ..StructMetadata::new("type".to_string(), "pub struct r#type;".to_string())
            },
        )]);
        let input: SchemaTypeInput = syn::parse_str(&format!("Dto from {source}")).unwrap();
        let name = super::super::extract_type_name(&input.source_type).unwrap();
        let call_site = ["crate", "routes"].map(str::to_string);
        let (found, module) = resolve_source(&input, &name, &storage, Some(&call_site)).unwrap();
        assert_eq!(found.name, "type");
        assert_eq!(module.unwrap().join("::"), "crate::dto");
    }

    /// An import renamed from a renamed re-export names the item the
    /// re-export does (the module check looked the import's name up there).
    #[test]
    fn a_renamed_import_of_a_renamed_reexport_is_in_scope() {
        let dir = crate_with(&[(
            "src/lib.rs",
            "pub mod models { pub struct User; }\npub mod prelude { pub use crate::models::User as Person; }\npub mod routes { use crate::prelude::Person as P; }",
        )]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let source: syn::Type = syn::parse_str("P").unwrap();
        let routes = path(&["crate", "routes"]);
        let check = |defined_in: &[&str]| {
            ensure_bare_name_in_scope(&source, "P", &path(defined_in), Some(&routes))
        };
        assert!(check(&["crate", "models"]).is_ok());
        assert!(check(&["crate", "other"]).is_err());
    }

    #[test]
    fn no_call_site_judges_nothing() {
        let source: syn::Type = syn::parse_str("Model").unwrap();
        assert!(ensure_bare_name_in_scope(&source, "Model", &path(&["crate", "a"]), None).is_ok());
    }

    /// R24-SM2-F2: a stored entry of unknown module (outside `src/`) is no
    /// proof for a qualified path: the file lookup's `User` wins.
    #[test]
    fn unknown_storage_module_does_not_override_the_file_lookup() {
        let dir = crate_with(&[
            ("src/lib.rs", "pub mod models;"),
            ("src/models/mod.rs", "pub mod user;"),
            ("src/models/user.rs", "pub struct User { pub id: i32 }"),
        ]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let legacy = StructMetadata::new(
            "User".to_string(),
            "pub struct User { pub legacy: String }".to_string(),
        );
        let storage = HashMap::from([("User".to_string(), legacy)]);
        let input: SchemaTypeInput =
            syn::parse_str("UserDto from crate::models::user::User").unwrap();
        let (found, module) = resolve_source(&input, "User", &storage, None).unwrap();
        assert!(found.definition.contains("id"), "{}", found.definition);
        assert_eq!(module, Some(path(&["crate", "models", "user"])));
    }

    /// R24-SM2-F2: the same entry stands in when the file lookup finds nothing.
    #[test]
    fn unknown_storage_module_is_the_fallback_when_the_lookup_fails() {
        let dir = crate_with(&[("src/lib.rs", "")]);
        let _env = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        bump_epoch();
        let legacy = StructMetadata::new(
            "User".to_string(),
            "pub struct User { pub legacy: String }".to_string(),
        );
        let storage = HashMap::from([("User".to_string(), legacy)]);
        let input: SchemaTypeInput = syn::parse_str("UserDto from crate::nowhere::User").unwrap();
        let (found, module) = resolve_source(&input, "User", &storage, None).unwrap();
        assert!(found.definition.contains("legacy"), "{}", found.definition);
        assert_eq!(module, Some(path(&["crate", "nowhere"])));
    }

    /// R25-SM2-01: a source path through another crate (`entity::user::Model`,
    /// `entity` an `--extern` crate) is refused, not replaced by an entry of
    /// unknown module that happens to share the name.
    #[test]
    fn extern_crate_source_is_not_replaced_by_a_same_named_entry() {
        let dir = crate_with(&[("src/lib.rs", "pub struct Model;\n")]);
        let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            "rustc\n--crate-name\napp\n--extern\nentity=/deps/libentity.rlib",
        );
        bump_epoch();
        let storage = HashMap::from([(
            "Model".to_string(),
            StructMetadata::new(
                "Model".to_string(),
                "pub struct Model { pub id: i32 }".to_string(),
            ),
        )]);
        let input: SchemaTypeInput = syn::parse_str("Dto from entity::user::Model").unwrap();
        let err = resolve_source(&input, "Model", &storage, None)
            .expect_err("an external-crate source must be an error");
        assert!(err.to_string().contains("another crate"), "{err}");
    }
}
