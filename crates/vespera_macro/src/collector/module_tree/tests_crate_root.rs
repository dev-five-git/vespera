//! Route files a declaration OUTSIDE the route folder loads
//! (`#[path = "routes/admin.rs"] mod admin;` in the crate root): the table
//! walks the crate root for them and names them from there (sidecar of
//! `module_tree`).

use rstest::rstest;

use super::*;
use crate::schema_macro::file_cache;

/// A crate under a fresh temp dir with `files` (paths relative to it), as the
/// crate the macro is expanding (`CARGO_MANIFEST_DIR`).
fn krate(files: &[(&str, &str)]) -> (tempfile::TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    file_cache::bump_epoch();
    (dir, manifest)
}

fn segs(parts: &[&str]) -> Vec<String> {
    parts.iter().map(ToString::to_string).collect()
}

/// The table of `src/routes` for the route `files` (relative to it).
fn table(dir: &tempfile::TempDir, files: &[&str]) -> ModuleTable {
    let folder = dir.path().join("src").join("routes");
    let files: Vec<PathBuf> = files.iter().map(|file| folder.join(file)).collect();
    let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    ModuleTable::for_files(&folder, &files)
}

/// `(crate root, other files, route file, its segments)` → the call path from
/// the crate root and the predicates gating it.
#[rstest]
#[case::path_in_the_crate_root(
    "mod routes;\n#[path = \"routes/admin.rs\"] mod admin;",
    &[],
    "admin.rs",
    &["admin"],
    &[]
)]
#[case::gated_declaration(
    "mod routes;\n#[cfg(feature = \"admin\")] #[path = \"routes/admin.rs\"] mod panel;",
    &[],
    "admin.rs",
    &["panel"],
    &["feature = \"admin\""]
)]
#[case::cfg_attr_path(
    "mod routes;\n#[cfg_attr(unix, path = \"routes/admin.rs\")] mod panel;",
    &[],
    "admin.rs",
    &["panel"],
    &["unix"]
)]
#[case::inline_block(
    "mod routes;\n#[cfg(unix)] #[path = \"routes\"] mod api { pub mod admin; }",
    &[],
    "admin.rs",
    &["api", "admin"],
    &["unix"]
)]
#[case::declared_by_another_module(
    "mod routes;\nmod extra;",
    &[("src/extra.rs", "#[path = \"routes/admin.rs\"] pub mod panel;")],
    "admin.rs",
    &["extra", "panel"],
    &[]
)]
#[case::nested_under_a_root_path_module(
    "mod routes;\n#[path = \"routes/deep/nested.rs\"] mod nest;",
    &[("src/routes/deep/nested.rs", "#[path = \"leaf_impl.rs\"] pub mod leaf;")],
    "deep/leaf_impl.rs",
    &["nest", "leaf"],
    &[]
)]
#[case::no_folder_module_at_all(
    "#[path = \"routes/admin.rs\"] mod admin;",
    &[],
    "admin.rs",
    &["admin"],
    &[]
)]
fn a_declaration_outside_the_folder_names_the_route_file_from_the_crate_root(
    #[case] root: &str,
    #[case] others: &[(&str, &str)],
    #[case] route_file: &str,
    #[case] names: &[&str],
    #[case] cfgs: &[&str],
) {
    let mut files = vec![
        ("src/lib.rs", root),
        ("src/routes/mod.rs", "pub mod users;"),
        ("src/routes/users.rs", ""),
        ("src/routes/admin.rs", ""),
        ("src/routes/deep/leaf_impl.rs", ""),
    ];
    files.extend_from_slice(others);
    let (dir, _manifest) = krate(&files);
    let table = table(&dir, &["users.rs", route_file]);
    let relative = Path::new(route_file);
    let segments = file_to_segments(relative, Path::new(""));

    assert!(table.crate_rooted(&segments), "{segments:?}");
    assert_eq!(table.declared_segments(&segments), names);
    assert_eq!(table.cfg_predicates(&segments), cfgs);
    assert!(table.name_conflict(&segments).is_none());
    // The folder's own files keep the folder-relative path.
    assert!(!table.crate_rooted(&segs(&["users"])));
    assert_eq!(table.declared_segments(&segs(&["users"])), ["users"]);
}

/// A crate whose route files are all loaded by the folder's declarers never
/// walks its root: the table (and its digest) is the folder walk's.
#[test]
fn a_fully_loaded_folder_never_walks_the_crate_root() {
    let (dir, _manifest) = krate(&[
        (
            "src/lib.rs",
            "mod routes;\n#[path = \"routes/users.rs\"] mod alias;",
        ),
        (
            "src/routes/mod.rs",
            "pub mod users;\n#[cfg(any())] pub mod off;",
        ),
        ("src/routes/users.rs", ""),
        ("src/routes/off.rs", ""),
        ("src/routes/notes.txt", ""),
    ]);
    let folder = dir.path().join("src").join("routes");
    let full = table(&dir, &["mod.rs", "users.rs", "off.rs", "notes.txt"]);
    assert!(full.from_root.is_empty());
    assert_eq!(full.digest(), ModuleTable::new(&folder).digest());
    assert!(!full.crate_rooted(&segs(&["users"])));
}

/// The folder loads a module (`a`) but not the file below it, which the crate
/// root loads: the deeper chain wins for that file only. A file nothing loads
/// keeps its own segments, relative to the folder.
#[test]
fn the_deeper_chain_wins_per_file() {
    let (dir, _manifest) = krate(&[
        (
            "src/lib.rs",
            "mod routes;\n#[path = \"routes/a/b.rs\"] mod b;",
        ),
        ("src/routes/mod.rs", "#[cfg(unix)] pub mod a;"),
        ("src/routes/a.rs", ""),
        ("src/routes/a/b.rs", ""),
        ("src/routes/a/c.rs", ""),
        ("src/routes/stray.rs", ""),
    ]);
    let table = table(&dir, &["a.rs", "a/b.rs", "a/c.rs", "stray.rs"]);
    assert!(table.crate_rooted(&segs(&["a", "b"])));
    assert_eq!(table.declared_segments(&segs(&["a", "b"])), ["b"]);
    assert_eq!(
        table.cfg_predicates(&segs(&["a", "b"])),
        Vec::<String>::new()
    );
    // `a/c.rs`: only the module above it is loaded, by the folder.
    assert!(!table.crate_rooted(&segs(&["a", "c"])));
    assert_eq!(table.declared_segments(&segs(&["a", "c"])), ["a", "c"]);
    assert_eq!(table.cfg_predicates(&segs(&["a", "c"])), ["unix"]);
    assert!(!table.crate_rooted(&segs(&["stray"])));
    assert_eq!(table.declared_segments(&segs(&["stray"])), ["stray"]);
}

/// Cfg-disjoint declarations in the crate root that name one route file
/// differently are the same conflict the folder's own declarers give.
#[test]
fn crate_root_twins_with_two_names_conflict() {
    let (dir, _manifest) = krate(&[
        (
            "src/lib.rs",
            "#[cfg(unix)] #[path = \"routes/admin.rs\"] mod nix;\n\
             #[cfg(windows)] #[path = \"routes/admin.rs\"] mod win;",
        ),
        ("src/routes/admin.rs", ""),
    ]);
    let table = table(&dir, &["admin.rs"]);
    assert_eq!(
        table.name_conflict(&segs(&["admin"])),
        Some(("nix".to_string(), "win".to_string()))
    );
}

/// The digest (part of the route-cache key) and the shared table follow the
/// crate root's declaration and the scanned file list.
#[test]
fn the_digest_and_the_shared_table_follow_the_root_declaration() {
    let (dir, _manifest) = krate(&[
        (
            "src/lib.rs",
            "mod routes;\n#[path = \"routes/admin.rs\"] mod admin;",
        ),
        ("src/routes/mod.rs", "pub mod users;"),
        ("src/routes/users.rs", ""),
        ("src/routes/admin.rs", ""),
    ]);
    let folder = dir.path().join("src").join("routes");
    let (users, admin) = (folder.join("users.rs"), folder.join("admin.rs"));
    let loaded = ModuleTable::shared(&folder, &[&users]);
    let first = ModuleTable::shared(&folder, &[&users, &admin]);
    assert!(loaded.from_root.is_empty(), "another scan, another table");
    assert_ne!(first.digest(), loaded.digest());
    file_cache::bump_epoch();
    let again = ModuleTable::shared(&folder, &[&users, &admin]);
    assert!(std::rc::Rc::ptr_eq(&first, &again), "unchanged: kept");

    std::fs::write(
        dir.path().join("src/lib.rs"),
        "mod routes;\n#[path = \"routes/admin.rs\"] mod panel;",
    )
    .unwrap();
    file_cache::bump_epoch();
    let renamed = ModuleTable::shared(&folder, &[&users, &admin]);
    assert_eq!(renamed.declared_segments(&segs(&["admin"])), ["panel"]);
    assert_ne!(renamed.digest(), first.digest());
}

/// Without a crate root on disk (or a manifest directory) nothing is walked:
/// the unloaded file keeps its folder-relative segments.
#[test]
fn a_crate_without_a_root_keeps_the_folder_relative_path() {
    let (dir, _manifest) = krate(&[("src/routes/admin.rs", "")]);
    let rootless = table(&dir, &["admin.rs"]);
    assert!(rootless.from_root.is_empty());
    assert_eq!(rootless.declared_segments(&segs(&["admin"])), ["admin"]);

    let _none = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
    file_cache::bump_epoch();
    assert!(table(&dir, &["admin.rs"]).from_root.is_empty());
}

/// The walk belongs to the crate the folder is in: a folder outside the crate
/// being compiled is not looked for in that crate's module tree (which would
/// read every module file of an unrelated crate to find nothing).
#[test]
fn a_folder_outside_the_crate_is_not_walked_from_its_root() {
    let outside = tempfile::tempdir().unwrap();
    let folder = outside.path().join("routes");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("admin.rs");
    std::fs::write(&file, "").unwrap();
    // The crate root does load the file: only the folder's place decides.
    let root = format!("#[path = {:?}] mod admin;", file.display().to_string());
    let (_dir, _manifest) = krate(&[("src/lib.rs", &root)]);
    let table = ModuleTable::for_files(&folder, &[file.as_path()]);
    assert!(table.from_root.is_empty());
    assert!(!table.crate_rooted(&segs(&["admin"])));
}

/// A custom target root (`[lib] path = "src/core/root.rs"`) reaches the
/// layout as the compiler's own argument, which cargo gives relative to the
/// directory it runs rustc in: the walk still finds the route file below the
/// (absolute) folder.
#[test]
fn a_root_given_relative_to_the_working_directory_is_walked() {
    // Below the working directory, so the crate has a relative spelling.
    let dir = tempfile::Builder::new()
        .prefix("vespera-relative-root-")
        .tempdir_in(".")
        .unwrap();
    let src = Path::new(dir.path().file_name().unwrap()).join("src");
    for (file, content) in [
        (
            "core/root.rs",
            "#[path = \"../routes/admin.rs\"] mod panel;",
        ),
        ("routes/admin.rs", ""),
    ] {
        let file = src.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    assert!(src.is_relative());
    file_cache::bump_epoch();
    let layout = crate::schema_macro::crate_layout::CrateLayout::new(
        src.join("core"),
        vec![src.join("core").join("root.rs")],
    );
    let folder = fold_dots(&std::env::current_dir().unwrap().join(&src).join("routes"));
    let chains = chains_from_root(&folder, &layout);
    assert_eq!(chains[&segs(&["admin"])][0][0].name, "panel");
}

/// The folder is the module the crate has it as: a binary with route files of its own is
/// rooted below `src/`, and a declaration may give the folder another name. One that is
/// where its name says needs no module of its own.
#[rstest]
#[case::library("lib.rs", "mod routes;", "routes", None)]
#[case::library_below_a_module("lib.rs", "mod api { mod routes; }", "api/routes", None)]
#[case::under_another_name(
    "lib.rs",
    "#[path = \"routes/mod.rs\"] mod api;",
    "routes",
    Some("api")
)]
#[case::under_another_name_below_a_module(
    "api/mod.rs",
    "pub mod inner { #[path = \"v1/mod.rs\"] pub mod first; }",
    "api/inner/v1",
    Some("api::inner::first")
)]
#[case::not_loaded("lib.rs", "", "routes", None)]
#[case::not_loaded_beside_a_path("lib.rs", "#[path = \"x.rs\"] mod other;", "routes", None)]
#[case::binary(
    "bin/server/main.rs",
    "mod routes;",
    "bin/server/routes",
    Some("routes")
)]
#[case::binary_of_one_file("bin/server.rs", "mod routes;", "bin/routes", Some("routes"))]
#[case::binary_under_another_name(
    "bin/server/main.rs",
    "mod v1 { #[path = \"routes/mod.rs\"] pub mod api; }",
    "bin/server/v1/routes",
    Some("v1::api")
)]
#[case::binary_with_modules_named_like_the_folder(
    "bin/server/main.rs",
    "#[path = \"..\"] mod bin { pub mod server { pub mod routes; } }",
    "bin/server/routes",
    None
)]
fn the_folder_is_the_module_the_crate_has_it_as(
    #[case] root: &str,
    #[case] text: &str,
    #[case] folder: &str,
    #[case] expected: Option<&str>,
) {
    let (declarer, users) = (
        format!("src/{folder}/mod.rs"),
        format!("src/{folder}/users.rs"),
    );
    let root = format!("src/{root}");
    let (dir, _manifest) = krate(&[
        ("src/lib.rs", "mod api;"),
        (&root, text),
        (&declarer, "pub mod users;"),
        (&users, ""),
    ]);
    let _bin = root
        .contains("/bin/")
        .then(|| crate::env_access::test_env::set_var("CARGO_BIN_NAME", "server"));
    let at = dir.path().join(&root);
    let _site = crate::schema_macro::crate_layout::test_call_site::expand_at(at, 1);
    file_cache::bump_epoch();
    let (folder, users) = (dir.path().join("src").join(folder), dir.path().join(&users));
    let table = ModuleTable::for_files(&folder, &[&users]);
    assert_eq!(table.folder_module().as_deref(), expected);
    // The rest of the call path is the folder's own, and the key tells the two apart.
    let segments = segs(&["users"]);
    assert!(!table.crate_rooted(&segments));
    assert_eq!(table.declared_segments(&segments), ["users"]);
    let by_name = ModuleTable::new(&folder).digest();
    assert_eq!(table.digest() == by_name, expected.is_none());
}

/// A folder no file declares is where its name says.
#[test]
fn a_folder_without_a_declarer_has_no_module_of_its_own() {
    let (dir, _manifest) = krate(&[("src/lib.rs", ""), ("src/routes/users.rs", "")]);
    assert_eq!(table(&dir, &["users.rs"]).folder_module(), None);
}
