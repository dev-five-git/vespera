//! Which build of the exporting crate a merge reads the document of
//! ([`linked_copy`]).

use std::fs;

use tempfile::TempDir;

use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
use crate::router_codegen::ProcessedVesperaInput;
use crate::vespera_impl::cache::{MergeSpecCache, compute_config_hash_with_merge_cache, hash_str};
use crate::vespera_impl::sidecar_write::content_addressed;

/// What a build of the crate `child` leaves behind for each `(app, document)`:
/// the published file, the copy it includes, and `child-<id>.d` in `dir`.
/// Returns the copies.
fn build(dir: &Path, id: &str, variant: &str, apps: &[(&str, &str)]) -> Vec<PathBuf> {
    let vespera_dir = crate::vespera_impl::path_utils::find_target_dir(dir).join("vespera");
    let copies: Vec<PathBuf> = apps
        .iter()
        .map(|(app, document)| {
            let published = child_spec_path(&vespera_dir, "child", app);
            let sidecar = format!("{document} with its marker");
            fs::write(&published, &sidecar).unwrap();
            let copy = content_addressed(
                published.parent().unwrap(),
                &format!("{app}.openapi{variant}"),
                hash_str(&sidecar),
            );
            fs::write(&copy, document).unwrap();
            copy
        })
        .collect();
    let named: Vec<String> = copies
        .iter()
        .map(|copy| copy.display().to_string().replace(' ', "\\ "))
        .collect();
    let dep_info = format!(
        "child-{id}.d: src/lib.rs {}\n\nsrc/lib.rs:\n{}:\n",
        named.join(" "),
        named.join(":\n")
    );
    fs::write(dir.join(format!("child-{id}.d")), dep_info).unwrap();
    copies
}

/// The file `merge` reads in a build with the argument `--extern <name>=<file>`,
/// the file below `dir`, and what it adds to the key of the route cache.
fn read(dir: &Path, merge: &str, name: &str, file: &str) -> (PathBuf, u64) {
    let _manifest = set_var("CARGO_MANIFEST_DIR", dir);
    let artifact = dir.join(file).display().to_string();
    let _args = set_var(COMPILER_ARGS_KEY, format!("--extern\n{name}={artifact}"));
    let merge: syn::Path = syn::parse_str(merge).unwrap();
    let mut cache = MergeSpecCache::with_call_site(None);
    let (_, file) = cache.spec_file_for(&merge).unwrap();
    let app = ProcessedVesperaInput {
        merge: vec![merge],
        ..ProcessedVesperaInput::default()
    };
    (file, compute_config_hash_with_merge_cache(&app, &mut cache))
}

fn read_by(dir: &Path, merge: &str, name: &str, file: &str) -> PathBuf {
    read(dir, merge, name, file).0
}

fn published(dir: &Path, app: &str) -> PathBuf {
    let vespera_dir = crate::vespera_impl::path_utils::find_target_dir(dir).join("vespera");
    export_spec_path(&vespera_dir, "child", app)
}

/// Cargo keeps the artifacts of every build of a crate, and all of them publish
/// to one file: after `child` was built with other features, the parent of the
/// first artifact documented the second one's routes.
#[test]
fn the_document_is_the_one_of_the_linked_build() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let admin = build(dir, "aa", ".0a1b2c3d", &[("ChildApp", "admin")]);
    build(dir, "bb", "", &[("ChildApp", "plain")]);
    let published = published(dir, "ChildApp");

    for merge in ["dep::ChildApp", "routes::ChildApp"] {
        for (file, expected) in [
            ("libchild-aa.rmeta", &admin[0]),
            ("libchild-aa.rlib", &admin[0]),
            ("libchild-bb.rmeta", &published),
            // Built by something that writes no dep-info.
            ("libchild-cc.rmeta", &published),
        ] {
            assert_eq!(read_by(dir, merge, "dep", file), *expected, "{file}");
        }
    }
    // A dynamic library is named without `lib` on Windows.
    assert_eq!(
        read_by(dir, "child::ChildApp", "child", "child-aa.dll"),
        admin[0]
    );
    // The copy is gone, or the dep-info names none.
    fs::remove_file(&admin[0]).unwrap();
    fs::write(dir.join("child-dd.d"), "child-dd.d: src/lib.rs\n").unwrap();
    for file in ["libchild-aa.rmeta", "libchild-dd.rmeta"] {
        assert_eq!(read_by(dir, "dep::ChildApp", "dep", file), published);
    }
}

/// The route cache of a parent is a hit whichever build of the child published
/// last, and a miss for another document.
#[test]
fn the_cache_key_does_not_tell_which_build_was_the_last() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    build(dir, "aa", ".0a1b2c3d", &[("ChildApp", "admin")]);
    let key = |file: &str| read(dir, "child::ChildApp", "child", file).1;
    let last = key("libchild-aa.rmeta");
    build(dir, "bb", "", &[("ChildApp", "plain")]);
    assert_eq!(key("libchild-aa.rmeta"), last);
    assert_ne!(key("libchild-bb.rmeta"), last);
}

/// An app is found by its whole name, beside others of the crate.
#[test]
fn every_app_has_its_own_document() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let apps = ["App", "ChildApp", "AppTwo"];
    let first = build(dir, "aa", ".test", &apps.map(|app| (app, "first")));
    build(dir, "bb", "", &apps.map(|app| (app, "second")));
    for (app, copy) in apps.iter().zip(&first) {
        let merge = format!("child::{app}");
        assert_eq!(read_by(dir, &merge, "child", "libchild-aa.rmeta"), *copy);
        assert_eq!(
            read_by(dir, &merge, "child", "libchild-bb.rmeta"),
            published(dir, app)
        );
    }
}
