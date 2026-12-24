use rstest::rstest;

use std::path::Path;

use syn::Type;
use tempfile::TempDir;

use super::*;
use crate::schema_macro::file_cache::{bump_epoch, inject_struct_definition_for_test};

#[test]
fn bare_struct_file_lookup_returns_metadata_and_module_path() {
    let temp = TempDir::new().unwrap();
    let src_dir = temp.path().join("src");
    let model_dir = src_dir.join("models");
    std::fs::create_dir_all(&model_dir).unwrap();
    let file_path = model_dir.join("user.rs");
    std::fs::write(&file_path, "pub struct User { pub id: i32 }").unwrap();

    let (metadata, module_path) =
        find_bare_struct_in_file(&file_path, "User", &layout_for(temp.path(), None), 0).unwrap();

    assert_eq!(metadata.name, "User");
    assert!(metadata.definition.contains("pub struct User"));
    assert_eq!(module_path, ["crate", "models", "user"]);
}

#[test]
fn bare_struct_file_lookup_reports_missing_struct() {
    let temp = TempDir::new().unwrap();
    let src_dir = temp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let file_path = src_dir.join("models.rs");
    std::fs::write(&file_path, "pub struct Other;").unwrap();

    let result = find_bare_struct_in_file(&file_path, "Missing", &layout_for(temp.path(), None), 0);

    assert!(matches!(
        result,
        Err(LookupError::BareNotFound { struct_name }) if struct_name == "Missing"
    ));
}

#[test]
fn collect_rs_entry_classifies_rust_files_directly() {
    let temp = TempDir::new().unwrap();
    let rust_file = temp.path().join("model.rs");
    let text_file = temp.path().join("README.md");
    std::fs::write(&rust_file, "pub struct Model;").unwrap();
    std::fs::write(&text_file, "fixture").unwrap();
    let mut entries: Vec<_> = std::fs::read_dir(temp.path())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    entries.sort_by_key(std::fs::DirEntry::path);
    let mut files = Vec::new();

    for entry in entries {
        collect_rs_entry(&entry, entry.file_type().unwrap(), &mut files);
    }

    assert_eq!(files, vec![rust_file]);
}

#[test]
fn test_file_path_to_module_path_simple() {
    let temp_dir = TempDir::new().unwrap();
    let src_dir = temp_dir.path();
    let file_path = src_dir.join("models").join("user.rs");
    let result = file_path_to_module_path(&file_path, src_dir);
    assert_eq!(result, vec!["crate", "models", "user"]);
}

#[test]
fn test_file_path_to_module_path_mod_rs() {
    let temp_dir = TempDir::new().unwrap();
    let src_dir = temp_dir.path();
    let file_path = src_dir.join("models").join("mod.rs");
    let result = file_path_to_module_path(&file_path, src_dir);
    assert_eq!(result, vec!["crate", "models"]);
}

#[test]
fn test_file_path_to_module_path_lib_rs() {
    let temp_dir = TempDir::new().unwrap();
    let src_dir = temp_dir.path();
    let file_path = src_dir.join("lib.rs");
    let result = file_path_to_module_path(&file_path, src_dir);
    assert_eq!(result, vec!["crate"]);
}

#[test]
fn test_file_path_to_module_path_not_under_src() {
    let temp_dir = TempDir::new().unwrap();
    let src_dir = temp_dir.path().join("src");
    let file_path = temp_dir.path().join("other").join("file.rs");
    let result = file_path_to_module_path(&file_path, &src_dir);
    assert_eq!(result, vec!["crate"]);
}

#[test]
fn test_collect_rs_files_recursive_empty_dir() {
    let temp_dir = TempDir::new().unwrap();
    let mut files = Vec::new();
    collect_rs_files_recursive(temp_dir.path(), &mut files);
    assert_eq!(files, Vec::<PathBuf>::new());
}

#[test]
fn test_collect_rs_files_recursive_nonexistent_dir() {
    let mut files = Vec::new();
    collect_rs_files_recursive(Path::new("/nonexistent/path"), &mut files);
    assert_eq!(files, Vec::<PathBuf>::new());
}

#[test]
fn test_collect_rs_files_recursive_with_files() {
    let temp_dir = TempDir::new().unwrap();
    std::fs::write(temp_dir.path().join("main.rs"), "fn main() {}").unwrap();
    std::fs::create_dir(temp_dir.path().join("models")).unwrap();
    std::fs::write(
        temp_dir.path().join("models").join("user.rs"),
        "struct User;",
    )
    .unwrap();
    std::fs::write(temp_dir.path().join("other.txt"), "not a rust file").unwrap();
    let mut files = Vec::new();
    collect_rs_files_recursive(temp_dir.path(), &mut files);
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.extension().unwrap() == "rs"));
}

#[test]
fn collect_rs_files_recursive_classifies_entries_by_type_before_extension() {
    let temp = TempDir::new().unwrap();
    let root_rs = temp.path().join("root.rs");
    let nested_rs = temp.path().join("nested").join("user.rs");
    let fake_rs_dir = temp.path().join("fake.rs");
    let rust_file_inside_fake_dir = fake_rs_dir.join("hidden.rs");
    let text_file = temp.path().join("README.txt");
    std::fs::create_dir_all(nested_rs.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&fake_rs_dir).unwrap();
    std::fs::write(&root_rs, "pub struct Root;").unwrap();
    std::fs::write(&nested_rs, "pub struct User;").unwrap();
    std::fs::write(&rust_file_inside_fake_dir, "pub struct Hidden;").unwrap();
    std::fs::write(&text_file, "not Rust").unwrap();

    let mut files = Vec::new();
    collect_rs_files_recursive(temp.path(), &mut files);
    files.sort();
    let mut expected = vec![root_rs, nested_rs, rust_file_inside_fake_dir];
    expected.sort();

    assert_eq!(files, expected);
}

#[test]
fn test_find_struct_from_path_non_path_type() {
    let ty: Type = syn::parse_str("&str").unwrap();
    let temp_dir = TempDir::new().unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp_dir.path());
    let result = find_struct_from_path(&ty, None);
    assert!(result.is_none(), "Non-path type should return None");
}

#[test]
fn test_find_struct_from_path_file_with_non_matching_items() {
    let temp_dir = TempDir::new().unwrap();
    let src_dir = temp_dir.path().join("src");
    let models_dir = src_dir.join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    let content = r"
pub enum SomeEnum { A, B }
pub fn some_function() {}
pub const SOME_CONST: i32 = 42;
pub trait SomeTrait {}
pub struct NotTarget { pub x: i32 }
pub struct Target { pub id: i32 }
";
    std::fs::write(models_dir.join("mixed.rs"), content).unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp_dir.path());
    let ty: Type = syn::parse_str("crate::models::mixed::Target").unwrap();
    let result = find_struct_from_path(&ty, None);
    assert!(result.is_some(), "Should find Target struct");
    let (metadata, _) = result.unwrap();
    assert!(metadata.definition.contains("Target"));
}

#[test]
fn lookup_errors_render_each_diagnostic_and_empty_search_set() {
    let ty: Type = syn::parse_str("Model").unwrap();
    assert!(
        LookupError::InvalidTypePath
            .to_syn_error(&ty)
            .to_string()
            .contains("must be a type path")
    );
    assert!(
        LookupError::MissingManifestDir
            .to_syn_error(&ty)
            .to_string()
            .contains("CARGO_MANIFEST_DIR is not set")
    );
    assert_eq!(render_paths(&[]), "<none>");
    // `::Model` names the struct, not a module: the diagnostic names the path
    // with its leading `::` and never calls it a module (R70-SM2-L1).
    let leading: Type = syn::parse_str("::Model").unwrap();
    let rendered = LookupError::ExternalCrate {
        path: "Model".to_string(),
        rooted: true,
    }
    .to_syn_error(&leading)
    .to_string();
    assert!(rendered.contains("source `::Model` is in another crate"));
    assert!(!rendered.contains("module"));
}

#[test]
fn detailed_lookup_reports_missing_manifest_and_invalid_type_path() {
    let _env_guard = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
    bump_epoch();
    let path_ty: Type = syn::parse_str("Model").unwrap();
    assert!(matches!(
        find_struct_from_path_detailed(&path_ty, None),
        Err(LookupError::MissingManifestDir)
    ));

    let temp = TempDir::new().unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    bump_epoch();
    let reference: Type = syn::parse_str("&str").unwrap();
    assert!(matches!(
        find_struct_from_path_detailed(&reference, None),
        Err(LookupError::InvalidTypePath)
    ));
}

#[test]
fn detailed_lookup_rejects_empty_type_path() {
    let temp = TempDir::new().unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    bump_epoch();
    let ty = Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        },
    });
    assert!(matches!(
        find_struct_from_path_detailed(&ty, None),
        Err(LookupError::InvalidTypePath)
    ));
}

#[test]
fn bare_lookup_uses_injected_call_site_definition() {
    // A call-site file that does not itself define the struct: only the
    // injected cache entry can answer (proc-macro2's fallback has no
    // `local_file()`, so the real call site is unusable in unit tests).
    let temp = TempDir::new().unwrap();
    let file_path = temp.path().join("src").join("models").join("user.rs");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    std::fs::write(&file_path, "pub struct Other;").unwrap();
    inject_struct_definition_for_test(
        &file_path,
        "InjectedCallSiteModel",
        "pub struct InjectedCallSiteModel { pub id: i32 }",
    );

    let (metadata, module_path) = find_bare_struct_in_file(
        &file_path,
        "InjectedCallSiteModel",
        &layout_for(temp.path(), None),
        0,
    )
    .expect("injected call-site definition resolves");
    assert_eq!(metadata.name, "InjectedCallSiteModel");
    assert!(metadata.definition.contains("pub id"));
    assert_eq!(module_path, ["crate", "models", "user"]);
}

/// L17: a `src` component of a path outside the crate's `src` used to root the
/// module path (`crate::models::user`).
#[test]
fn module_path_ignores_an_unrelated_src_ancestor() {
    let file = Path::new("unrelated/root/src/models/user/mod.rs");
    let unrelated_src = Path::new("different/src");
    assert_eq!(file_path_to_module_path(file, unrelated_src), ["crate"]);
}

#[test]
fn string_schema_and_model_lookups_reject_empty_paths() {
    let temp = TempDir::new().unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    bump_epoch();

    assert!(find_struct_from_schema_path(":: ::").is_none());
    assert!(find_model_from_schema_path("Schema").is_none());
    assert!(find_model_from_schema_path("crate::Schema").is_none());
}

#[test]
fn qualified_schema_path_ignores_empty_namespace_segments() {
    let temp = TempDir::new().unwrap();
    let models = temp.path().join("src").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    bump_epoch();

    let metadata = find_struct_from_schema_path("crate::::models::user::Model")
        .expect("empty namespace segments should be ignored");

    assert_eq!(metadata.name, "Model");
    assert!(metadata.definition.contains("pub struct Model"));
}

/// R44-SM1-L1: a leading `::` names a crate the compiler links, so a same-named
/// local module (`src/shared_api/user.rs`) is never read for it; the `crate::`
/// spelling of the same module still resolves.
#[test]
fn leading_colons_path_never_reads_a_same_named_local_module() {
    let temp = TempDir::new().unwrap();
    let shared = temp.path().join("src").join("shared_api");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("user.rs"), "pub struct Model { pub id: i32 }").unwrap();
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", temp.path());
    bump_epoch();

    assert!(find_struct_from_schema_path("::shared_api::user::Model").is_none());
    assert!(find_model_from_schema_path("::shared_api::user::Schema").is_none());
    assert!(find_struct_from_schema_path("crate::shared_api::user::Model").is_some());
    assert!(find_model_from_schema_path("crate::shared_api::user::Schema").is_some());
}

/// `..` folds: `src/../models/user.rs` is outside `src`.
#[test]
fn test_file_path_to_module_path_folds_parent_components() {
    let src_dir = Path::new("/project/src");
    let file_path = Path::new("/project/src/../models/user.rs");
    assert_eq!(file_path_to_module_path(file_path, src_dir), vec!["crate"]);
}

/// Symlinked model directories and files are part of the crate (rustc
/// follows them), so the lookup walk follows them too; a link back to an
/// ancestor is walked once and a dangling link is skipped.
#[test]
fn collect_rs_files_recursive_follows_symlinks_without_cycling() {
    #[cfg(unix)]
    fn link(target: &Path, link: &Path, _dir: bool) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    fn link(target: &Path, link: &Path, dir: bool) -> std::io::Result<()> {
        if dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }

    let temp = TempDir::new().unwrap();
    let src = temp.path().join("src");
    let shared = temp.path().join("shared");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(src.join("lib.rs"), "").unwrap();
    std::fs::write(shared.join("user.rs"), "pub struct User;").unwrap();
    std::fs::write(temp.path().join("extra.rs"), "").unwrap();
    // The walk over a tree without links always runs and is asserted.
    let mut plain = Vec::new();
    collect_rs_files_recursive(&src, &mut plain);
    assert_eq!(plain.len(), 1, "{plain:?}");
    // Creating links needs privileges on Windows (Developer Mode). Without
    // them the link part cannot run; on CI that is a failure, not a silent
    // pass (R21-SM1-02, round 21), and locally it is announced.
    if link(&shared, &src.join("models"), true).is_err() {
        assert!(
            std::env::var_os("CI").is_none(),
            "symlink privilege missing on CI: the symlink part of this test cannot run"
        );
        eprintln!("symlink privilege missing: the symlink part of this test was not run");
        return;
    }
    link(&temp.path().join("extra.rs"), &src.join("extra.rs"), false).unwrap();
    link(&src, &shared.join("back"), true).unwrap();
    link(&temp.path().join("gone.rs"), &src.join("gone.rs"), false).unwrap();

    let mut files = Vec::new();
    collect_rs_files_recursive(&src, &mut files);
    let mut names: Vec<String> = files
        .iter()
        .map(|file| {
            file.strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.sort();

    assert_eq!(names, ["extra.rs", "lib.rs", "models/user.rs"]);
}

/// R71-SM2-L1: the leading `::` of the diagnostic is printed only for a source
/// written with one; a module-only or imported source renders as written.
#[rstest]
#[case::rooted("entity::user", true, "source `::entity::user` is in another crate")]
#[case::as_written("entity::user", false, "source `entity::user` is in another crate")]
#[case::imported_item(
    "other_crate::Foreign",
    false,
    "source `other_crate::Foreign` is in another crate"
)]
fn external_crate_renders_the_leading_colon_only_when_written(
    #[case] path: &str,
    #[case] rooted: bool,
    #[case] expected: &str,
) {
    let source: syn::Type = syn::parse_str("Model").unwrap();
    let rendered = LookupError::ExternalCrate {
        path: path.to_string(),
        rooted,
    }
    .to_syn_error(&source)
    .to_string();
    assert!(rendered.contains(expected), "{rendered}");
}

/// The call-site module is the file's module plus the inline `mod`s around the
/// line, kept for the invocation (a repeated ask in the same epoch, a new epoch
/// with the files unchanged and a line elsewhere all answer like a fresh
/// computation), and an edit of the file is seen by the next invocation.
#[rstest::rstest]
#[case::inside_inline_mod(3, "crate::models::inner")]
#[case::top_level(1, "crate::models")]
fn the_call_site_module_is_read_once_per_invocation(#[case] line: usize, #[case] expected: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "pub mod models;\n").unwrap();
    let models = src.join("models.rs");
    std::fs::write(
        &models,
        "pub struct Top;\npub mod inner {\n    pub struct In;\n}\n",
    )
    .unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    let _site = crate::schema_macro::crate_layout::test_call_site::expand_at(models.clone(), line);
    let ask = || shared_call_site_module().map(|module| module.join("::"));

    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(ask().as_deref(), Some(expected));
    assert_eq!(
        ask().as_deref(),
        Some(expected),
        "a hit in the same invocation"
    );
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(
        ask().as_deref(),
        Some(expected),
        "a new invocation recomputes"
    );

    // The inline module moves below the line: the next invocation sees it.
    std::fs::write(
        &models,
        // A different length, so the edit is seen even within one mtime tick.
        "pub struct Top;\npub struct Moved;\n\n\n\npub mod inner {}\n",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert_eq!(ask().as_deref(), Some("crate::models"));
}
