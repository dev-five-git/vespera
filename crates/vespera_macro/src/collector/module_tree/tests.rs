use rstest::rstest;

use super::*;
use crate::schema_macro::file_cache;

/// Writes `files` (relative path, content) under a fresh temp dir.
fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    file_cache::bump_epoch();
    dir
}

fn segs(parts: &[&str]) -> Vec<String> {
    parts.iter().map(ToString::to_string).collect()
}

#[rstest]
#[case::plain_module("mod admin;", &["admin"], &[])]
#[case::gated_module("#[cfg(feature = \"admin\")] mod admin;", &["admin"], &["feature = \"admin\""])]
#[case::two_cfgs("#[cfg(unix)] #[cfg(test)] #[cfg] mod admin;", &["admin"], &["unix", "test"])]
#[case::other_module_gated("#[cfg(test)] mod tests; mod admin;", &["admin"], &[])]
#[case::folder_root(r#"#[cfg(feature = "x")] mod admin;"#, &[], &[])]
#[case::raw_keyword_module("#[cfg(unix)] pub mod r#type;", &["type"], &["unix"])]
// A `#[path]` module loads the file its path names, not its own name.
#[case::path_attribute(
    "#[cfg(feature = \"admin\")] #[path = \"admin_impl.rs\"] mod admin;",
    &["admin_impl"],
    &["feature = \"admin\""]
)]
#[case::path_attribute_by_own_name(
    "#[cfg(feature = \"admin\")] #[path = \"admin_impl.rs\"] mod admin;",
    &["admin"],
    &[]
)]
#[case::path_mod_rs("#[cfg(unix)] #[path = \"admin/mod.rs\"] mod admin;", &["admin"], &["unix"])]
#[case::path_mod_rs_bare("#[cfg(unix)] #[path = \"mod.rs\"] mod admin;", &["admin"], &["unix"])]
#[case::path_without_stem("#[cfg(unix)] #[path = \"\"] mod admin;", &["admin"], &["unix"])]
#[case::non_literal_path("#[cfg(unix)] #[path = concat!(\"a\", \".rs\")] mod admin;", &["admin"], &["unix"])]
#[case::undeclared_module("mod other;", &["admin"], &[])]
// A file under a gated module that no `mod` names inherits the module's
// gate (R67-MR1-L1): it is a child of `admin`, which exists only under it.
#[case::undeclared_child_of_gated_module(
    "#[cfg(feature = \"admin\")] mod admin;",
    &["admin", "users"],
    &["feature = \"admin\""]
)]
// A `mod` inside an inline block loads `<dir>/<block>/<name>` (round-40
// MR1-L1), under the block's own cfg chain as well as its own.
#[case::inline_block_module("mod v1 { #[cfg(unix)] pub mod users; }", &["v1", "users"], &["unix"])]
#[case::inline_block_gated("#[cfg(unix)] mod v1 { pub mod users; }", &["v1", "users"], &["unix"])]
#[case::nested_inline_blocks(
    "#[cfg(unix)] mod v1 { #[cfg(feature = \"x\")] mod v2 { #[cfg(test)] pub mod users; } }",
    &["v1", "v2", "users"],
    &["unix", "feature = \"x\"", "test"]
)]
#[case::inline_block_path(
    "mod v1 { #[cfg(unix)] #[path = \"impl/users.rs\"] pub mod users; }",
    &["v1", "impl", "users"],
    &["unix"]
)]
#[case::inline_block_path_attribute(
    "#[path = \"base\"] mod v1 { pub mod users; }",
    &["base", "users"],
    &[]
)]
// A `#[path]` file in a subdirectory is one module loading both
// directories (round-33 R33-M1), so its gate applies at the root.
#[case::path_subdirectory(
    "#[cfg(feature = \"admin\")] #[path = \"beside/support.rs\"] pub mod support;",
    &["beside", "support"],
    &["feature = \"admin\""]
)]
#[case::path_mod_rs_subdirectory(
    "#[cfg(unix)] #[path = \"x/admin/mod.rs\"] pub mod nested;",
    &["x", "admin"],
    &["unix"]
)]
// The declaration loading the longest run of segments wins over a `mod`
// of the first segment alone.
#[case::longest_declaration_wins(
    "#[cfg(unix)] pub mod beside;\n#[cfg(feature = \"x\")] #[path = \"beside/support.rs\"] pub mod support;",
    &["beside", "support"],
    &["feature = \"x\""]
)]
// Cfg-disjoint twins load the module under either predicate (round-30 M1):
// ANDing them would never load it.
#[case::cfg_twins(
    "#[cfg(unix)] pub mod admin;\n#[cfg(not(unix))] pub mod admin;",
    &["admin"],
    &["any(all(unix), all(not (unix)))"]
)]
#[case::multi_cfg_twins(
    "#[cfg(unix)] #[cfg(test)] mod admin; #[cfg(windows)] mod admin;",
    &["admin"],
    &["any(all(unix, test), all(windows))"]
)]
// An ungated twin loads the module in every build: nothing gates it.
#[case::ungated_twin("#[cfg(unix)] pub mod admin;\npub mod admin;", &["admin"], &[])]
fn module_declaration_cfg(
    #[case] mod_rs: &str,
    #[case] segments: &[&str],
    #[case] expected: &[&str],
) {
    let dir = tree(&[("mod.rs", mod_rs)]);
    assert_eq!(
        ModuleTable::new(dir.path()).cfg_predicates(&segs(segments)),
        expected
    );
}

/// The call path names a `#[path]` module by its declaration; a file no
/// declaration names keeps its own name.
#[rstest]
#[case::path_module(&["admin_impl"], &["admin"])]
#[case::own_name(&["users"], &["users"])]
#[case::undeclared(&["stray"], &["stray"])]
#[case::path_subdirectory(&["beside", "support"], &["support"])]
#[case::path_mod_rs_subdirectory(&["x", "admin"], &["nested"])]
#[case::dot_prefixed_path(&["dot", "item"], &["dotted"])]
#[case::empty_path_keeps_own_name(&["empty"], &["empty"])]
fn declared_module_names(#[case] segments: &[&str], #[case] expected: &[&str]) {
    let dir = tree(&[(
        "mod.rs",
        "#[path = \"admin_impl.rs\"] pub mod admin; pub mod users;\n\
         #[path = \"beside/support.rs\"] pub mod support;\n\
         #[path = \"x/admin/mod.rs\"] pub mod nested;\n\
         #[path = \"./dot/item.rs\"] pub mod dotted;\n\
         #[path = \"\"] pub mod empty;",
    )]);
    assert_eq!(
        ModuleTable::new(dir.path()).declared_segments(&segs(segments)),
        expected
    );
}

/// `#[cfg_attr(p, path = ..)]` loads the file its path names while `p`
/// holds, as `#[cfg(p)] #[path]` does (R71-MR1-L1). An undecided `p` also
/// keeps the file under the module's own name while `p` does not hold; a
/// statically false `p` drops the path.
#[rstest]
#[case::statically_true(
    "#[cfg_attr(all(), path = \"users_unix.rs\")] pub mod users;",
    &["users_unix"], &["users"], &[]
)]
#[case::statically_false(
    "#[cfg_attr(false, path = \"users_unix.rs\")] pub mod users;",
    &["users"], &["users"], &[]
)]
// A file a decided `cfg_attr` does not load in this build is the module under
// the `#[cfg(..)]` that would load it (never a module no `mod` declares).
#[case::statically_false_path_file(
    "#[cfg_attr(false, path = \"users_unix.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["false"]
)]
#[case::own_name_file_beside_a_true_arm(
    "#[cfg_attr(all(), path = \"users_all.rs\")] pub mod users;",
    &["users"], &["users"], &["not(all ())"]
)]
#[case::arm_after_a_true_one(
    "#[cfg_attr(all(), path = \"users_all.rs\")] #[cfg_attr(unix, path = \"users_unix.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["not(all ())", "unix"]
)]
#[case::undecided_path_file(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["unix"]
)]
#[case::undecided_own_name_file(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] pub mod users;",
    &["users"], &["users"], &["not(unix)"]
)]
#[case::cfg_attr_without_path(
    "#[cfg_attr(unix, allow(dead_code))] pub mod users;",
    &["users"], &["users"], &[]
)]
// R72-MR1-L1: every `cfg_attr(p, path)` of the `mod` is read, not only the
// first: the second arm's file is declared under the module's name too.
#[case::second_of_two_paths(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(not(unix), path = \"users_win.rs\")] pub mod users;",
    &["users_win"], &["users"], &["not(unix)", "not (unix)"]
)]
#[case::first_of_two_paths(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(not(unix), path = \"users_win.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["unix"]
)]
#[case::own_name_of_two_paths(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(not(unix), path = \"users_win.rs\")] pub mod users;",
    &["users"], &["users"], &["not(unix)", "not(not (unix))"]
)]
#[case::false_then_true(
    "#[cfg_attr(false, path = \"users_dead.rs\")] #[cfg_attr(unix, path = \"users_unix.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["unix"]
)]
// R73-MR1-L1: the true arm loads only once the undecided arm above does not
// hold, so its file is gated by that arm's negation; the undecided arm keeps
// its own gate (rustc takes the first `path` left, not the last true one).
#[case::true_after_undecided(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(all(), path = \"users_all.rs\")] pub mod users;",
    &["users_all"], &["users"], &["not(unix)"]
)]
#[case::undecided_before_true_keeps_its_gate(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(all(), path = \"users_all.rs\")] pub mod users;",
    &["users_unix"], &["users"], &["unix"]
)]
#[case::second_undecided_gated_by_negated_first(
    "#[cfg_attr(unix, path = \"users_unix.rs\")] #[cfg_attr(test, path = \"users_test.rs\")] pub mod users;",
    &["users_test"], &["users"], &["not(unix)", "test"]
)]
fn cfg_attr_path_module(
    #[case] mod_rs: &str,
    #[case] segments: &[&str],
    #[case] expected_names: &[&str],
    #[case] expected_cfgs: &[&str],
) {
    let dir = tree(&[("mod.rs", mod_rs)]);
    let table = ModuleTable::new(dir.path());
    assert_eq!(table.declared_segments(&segs(segments)), expected_names);
    assert_eq!(table.cfg_predicates(&segs(segments)), expected_cfgs);
}

#[test]
fn folder_with_dot_declared_in_sibling_file_with_full_name() {
    // `api.v2` is declared by `api.v2.rs`; `with_extension` would look
    // for `api.rs`.
    let dir = tree(&[
        ("api.v2.rs", "#[cfg(feature = \"admin\")] mod admin;"),
        ("api.rs", "mod admin;"),
        ("api.v2/.keep", ""),
    ]);
    let folder = dir.path().join("api.v2");
    assert_eq!(
        ModuleTable::new(&folder).cfg_predicates(&segs(&["admin"])),
        ["feature = \"admin\""]
    );
}

#[test]
fn nested_module_declared_in_sibling_file() {
    let dir = tree(&[
        ("routes/mod.rs", "pub mod admin;"),
        ("routes/admin.rs", "#[cfg(feature = \"x\")] pub mod users;"),
    ]);
    let routes = dir.path().join("routes");
    let table = ModuleTable::new(&routes);
    assert_eq!(
        table.cfg_predicates(&segs(&["admin", "users"])),
        ["feature = \"x\""]
    );
    assert_eq!(
        table.cfg_predicates(&segs(&["admin"])),
        Vec::<String>::new()
    );
}

/// A `#[path]` on a `mod` in `src/routes.rs` (not `routes/mod.rs`) is
/// relative to `src/`, the directory of that file: `routes/admin_impl.rs`
/// is the route file `src/routes/admin_impl.rs`, loaded as `routes::admin`.
#[test]
fn path_attribute_in_sibling_file_is_relative_to_its_directory() {
    let dir = tree(&[
        (
            "routes.rs",
            "#[cfg(feature = \"admin\")] #[path = \"routes/admin_impl.rs\"] mod admin;",
        ),
        ("routes/admin_impl.rs", ""),
    ]);
    let routes = dir.path().join("routes");
    let table = ModuleTable::new(&routes);
    let segments = segs(&["admin_impl"]);
    assert_eq!(table.declared_segments(&segments), ["admin"]);
    assert_eq!(table.cfg_predicates(&segments), ["feature = \"admin\""]);
}

/// `#[path]` components fold lexically: `routes/../routes/x.rs` from
/// `src/` is `src/routes/x.rs`.
#[test]
fn path_attribute_in_sibling_file_folds_parent_components() {
    let dir = tree(&[
        (
            "routes.rs",
            "#[cfg(unix)] #[path = \"routes/../routes/x.rs\"] mod m;",
        ),
        ("routes/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["x"]);
    assert_eq!(table.declared_segments(&segments), ["m"]);
    assert_eq!(table.cfg_predicates(&segments), ["unix"]);
}

/// `#[path = "x.rs"]` in `src/routes.rs` loads `src/x.rs`, outside the
/// route folder: it never gates the walked `routes/x.rs`.
#[test]
fn path_attribute_in_sibling_file_outside_folder_gates_nothing() {
    let dir = tree(&[
        ("routes.rs", "#[cfg(unix)] #[path = \"x.rs\"] mod m;"),
        ("routes/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["x"]);
    assert_eq!(table.declared_segments(&segments), ["x"]);
    assert_eq!(table.cfg_predicates(&segments), Vec::<String>::new());
}

/// `#[path = "legacy/users.rs"]` in `src/routes.rs` loads `src/legacy/users.rs`,
/// not `routes/legacy/users.rs`: the gated module never names the route file.
#[test]
fn path_attribute_in_sibling_file_is_not_relative_to_the_folder() {
    let dir = tree(&[
        (
            "routes.rs",
            "#[cfg(unix)] #[path = \"legacy/users.rs\"] mod users;",
        ),
        ("routes/legacy/users.rs", ""),
        ("legacy/users.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["legacy", "users"]);
    assert_eq!(table.declared_segments(&segments), ["legacy", "users"]);
    assert_eq!(table.cfg_predicates(&segments), Vec::<String>::new());
}

/// An inline `#[path = "routes"] mod h { mod x; }` in `src/routes.rs` (not
/// `routes/mod.rs`) names its directory from the file's own directory, as
/// rustc does: `x` loads `routes/x.rs` (round-41 R41-M1-L1).
#[test]
fn inline_path_block_in_sibling_file_resolves_beside_the_file() {
    let dir = tree(&[
        (
            "routes.rs",
            "#[cfg(unix)]\n#[path = \"routes\"]\nmod h {\n    mod x;\n}\n",
        ),
        ("routes/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["x"]);
    assert_eq!(table.declared_segments(&segments), ["h", "x"]);
    assert_eq!(table.cfg_predicates(&segments), ["unix"]);
}

/// An inline `#[path = ""] mod h { mod x; }` in `routes/mod.rs` names the
/// declarer's own directory (rustc: `dir.join("")`), so `x` loads
/// `routes/x.rs`, not `routes/h/x.rs` (round-80 L80-MR1-1).
#[test]
fn inline_empty_path_block_resolves_beside_the_declarer() {
    let dir = tree(&[
        (
            "routes/mod.rs",
            "#[cfg(unix)]\n#[path = \"\"]\nmod h {\n    mod x;\n}\n",
        ),
        ("routes/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["x"]);
    assert_eq!(table.declared_segments(&segments), ["h", "x"]);
    assert_eq!(table.cfg_predicates(&segments), ["unix"]);
}

/// A declarer's inner `#![cfg(..)]` gates every `mod` it declares: a
/// folder's `mod.rs` gating `users` gates `routes/users.rs`, the same as an
/// outer `#[cfg]` on the declaration (round-41 R41-MR0-M1).
#[test]
fn declarer_inner_cfg_gates_the_modules_it_declares() {
    let dir = tree(&[
        (
            "routes/mod.rs",
            "#![cfg(feature = \"admin\")]\npub mod users;\n",
        ),
        ("routes/users.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["users"]);
    assert_eq!(table.declared_segments(&segments), ["users"]);
    assert_eq!(table.cfg_predicates(&segments), ["feature = \"admin\""]);
}

/// `#[path = "helpers/x.rs"]` declared in `routes/admin.rs` loads
/// `routes/helpers/x.rs` (relative to the declaring file's directory), so
/// the route file is the module `routes::admin::x` and its gate applies.
#[test]
fn path_declared_in_a_directory_file_loads_a_file_beside_it() {
    let dir = tree(&[
        ("routes/mod.rs", "pub mod admin;"),
        (
            "routes/admin.rs",
            "#[cfg(feature = \"x\")] #[path = \"helpers/x.rs\"] pub mod x;",
        ),
        ("routes/helpers/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["helpers", "x"]);
    assert_eq!(table.declared_segments(&segments), ["admin", "x"]);
    assert_eq!(table.cfg_predicates(&segments), ["feature = \"x\""]);
}

/// The `<dir>/<dir>/..` shape: `routes/admin.rs` declares
/// `#[path = "admin/extra.rs"] mod extra;`, which is `routes/admin/extra.rs`.
#[test]
fn path_declared_in_a_directory_file_into_its_own_directory() {
    let dir = tree(&[
        ("routes/mod.rs", "pub mod admin;"),
        (
            "routes/admin.rs",
            "#[cfg(unix)] #[path = \"admin/extra.rs\"] pub mod extra;",
        ),
        ("routes/admin/extra.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["admin", "extra"]);
    assert_eq!(table.declared_segments(&segments), ["admin", "extra"]);
    assert_eq!(table.cfg_predicates(&segments), ["unix"]);
}

/// A `#[path]` loop (`routes/admin.rs` declares itself) ends at the file
/// already on the walk, and the first chain keeps its names.
#[test]
fn path_cycle_through_a_directory_file_terminates() {
    let dir = tree(&[
        ("routes/mod.rs", "pub mod admin;"),
        ("routes/admin.rs", "#[path = \"admin.rs\"] pub mod again;"),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["admin"]);
    assert_eq!(table.declared_segments(&segments), ["admin"]);
    assert_eq!(table.cfg_predicates(&segments), Vec::<String>::new());
}

/// A `#[path]` in `routes/admin/mod.rs` that reaches up to
/// `routes/helpers/x.rs` keeps the gate of the `admin` declaration above
/// it, and the route file is called as `routes::admin::x`.
#[test]
fn route_file_loaded_through_nested_path_keeps_its_module_chain() {
    let dir = tree(&[
        ("routes/mod.rs", "#[cfg(unix)] pub mod admin;"),
        (
            "routes/admin/mod.rs",
            "#[path = \"../helpers/x.rs\"] pub mod x;",
        ),
        ("routes/helpers/x.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    let segments = segs(&["helpers", "x"]);
    assert_eq!(table.declared_segments(&segments), ["admin", "x"]);
    assert_eq!(table.cfg_predicates(&segments), ["unix"]);
}

/// A declarer outside the folder (`routes.rs` loads `shared/api.rs`, which
/// gates `routes::admin`) decides the route file's predicates: the digest
/// changes with it, so a cached router built without the gate is not
/// reused (round-36 MR1-L1).
#[test]
fn digest_follows_a_declarer_outside_the_folder() {
    let tree_with = |cfg: &str| {
        let api = format!("{cfg} #[path = \"../routes/admin.rs\"] pub mod admin;");
        tree(&[
            ("routes.rs", "#[path = \"shared/api.rs\"] mod api;"),
            ("shared/api.rs", api.as_str()),
            ("routes/admin.rs", ""),
        ])
    };
    let digest = |dir: &tempfile::TempDir| ModuleTable::new(&dir.path().join("routes")).digest();
    let plain = tree_with("");
    let gated = tree_with("#[cfg(feature = \"admin\")]");
    assert_ne!(digest(&plain), digest(&gated));
    assert_eq!(
        digest(&gated),
        digest(&tree_with("#[cfg(feature = \"admin\")]"))
    );
}

/// Cfg-disjoint declarations that name one route file differently have no
/// single call path; the same name under both predicates has one
/// (round-36 MR1-L2).
#[test]
fn twins_naming_one_file_differently_conflict() {
    let dir = tree(&[
        (
            "routes/mod.rs",
            "#[cfg(unix)] #[path = \"users_impl.rs\"] pub mod users;\n#[cfg(not(unix))] pub mod users_impl;",
        ),
        ("routes/users_impl.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    assert_eq!(
        table.name_conflict(&segs(&["users_impl"])),
        Some(("users".to_string(), "users_impl".to_string()))
    );
    assert_eq!(table.name_conflict(&segs(&["nope"])), None);
    let same = tree(&[(
        "routes/mod.rs",
        "#[cfg(unix)] pub mod admin;\n#[cfg(not(unix))] pub mod admin;",
    )]);
    let table = ModuleTable::new(&same.path().join("routes"));
    assert_eq!(table.name_conflict(&segs(&["admin"])), None);
}

/// An ungated declaration loads the route file in every build, so a
/// differently named ungated twin (a route-free helper loaded twice) is no
/// conflict and the first ungated name is the call path, in either order
/// (round-37 MR0-M1).
#[rstest]
#[case::plain_first(
    "pub mod shared;
#[path = \"shared.rs\"] pub mod shared_alias;",
    "shared"
)]
#[case::path_first(
    "#[path = \"shared.rs\"] pub mod shared_alias;
pub mod shared;",
    "shared_alias"
)]
fn ungated_twins_are_not_a_conflict(#[case] mod_rs: &str, #[case] call_name: &str) {
    let dir = tree(&[("routes/mod.rs", mod_rs), ("routes/shared.rs", "")]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    assert_eq!(table.name_conflict(&segs(&["shared"])), None);
    assert_eq!(table.declared_segments(&segs(&["shared"])), [call_name]);
    assert_eq!(
        table.cfg_predicates(&segs(&["shared"])),
        Vec::<String>::new()
    );
}

/// A gated twin beside an ungated module: the ungated name is the call path
/// whichever is declared first, and the file is not gated by the twin
/// (round-37 MR1-M1).
#[rstest]
#[case::gated_twin_first(
    "#[cfg(test)] #[path = \"admin.rs\"] mod admin_twin;
pub mod admin;"
)]
#[case::gated_twin_last(
    "pub mod admin;
#[cfg(test)] #[path = \"admin.rs\"] mod admin_twin;"
)]
fn gated_twin_beside_ungated_module_keeps_the_ungated_name(#[case] mod_rs: &str) {
    let dir = tree(&[("routes/mod.rs", mod_rs), ("routes/admin.rs", "")]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    assert_eq!(table.name_conflict(&segs(&["admin"])), None);
    assert_eq!(table.declared_segments(&segs(&["admin"])), ["admin"]);
    assert_eq!(
        table.cfg_predicates(&segs(&["admin"])),
        Vec::<String>::new()
    );
}

/// Only genuinely gated differing names conflict: the twin under
/// `#[cfg(test)]` beside the same file under `#[cfg(not(test))]` (round-37
/// MR1-M1, the disjoint pair keeps erroring).
#[test]
fn gated_differing_names_without_an_ungated_chain_still_conflict() {
    let dir = tree(&[
        (
            "routes/mod.rs",
            "#[cfg(test)] #[path = \"admin.rs\"] pub mod admin_twin;
#[cfg(not(test))] pub mod admin;",
        ),
        ("routes/admin.rs", ""),
    ]);
    let table = ModuleTable::new(&dir.path().join("routes"));
    assert_eq!(
        table.name_conflict(&segs(&["admin"])),
        Some(("admin_twin".to_string(), "admin".to_string()))
    );
}

/// The collector refuses such a folder with an error naming both paths,
/// instead of routing one platform to a module that does not exist.
#[test]
fn twin_names_for_a_route_file_are_a_compile_error() {
    let dir = tree(&[
        (
            "routes/mod.rs",
            "#[cfg(unix)] #[path = \"users_impl.rs\"] pub mod users;\n#[cfg(not(unix))] pub mod users_impl;",
        ),
        (
            "routes/users_impl.rs",
            "#[route(get)] pub async fn list() {}\n",
        ),
    ]);
    let Err(error) = crate::collector::collect_metadata(&dir.path().join("routes"), "routes", &[])
    else {
        panic!("twin declarations naming one file differently must be rejected");
    };
    assert!(
        error.to_string().contains("`users` and `users_impl`"),
        "{error}"
    );
}

#[test]
fn fold_dots_folds_current_and_parent_dirs() {
    assert_eq!(
        fold_dots(Path::new("./src/routes/../api/x.rs")),
        Path::new("src/api/x.rs")
    );
}

/// `#[cfg_attr(p, cfg(q))]` on a `mod` declaration gates the module it
/// loads (round-32 macrorest-1).
#[rstest]
#[case::wrapped(
    "#[cfg_attr(feature = \"admin\", cfg(unix))] pub mod admin;",
    &["any(not(feature=\"admin\"),unix)"]
)]
#[case::statically_false("#[cfg_attr(any(), cfg(unix))] pub mod admin;", &[])]
fn cfg_attr_module_declaration_cfg(#[case] mod_rs: &str, #[case] expected: &[&str]) {
    let dir = tree(&[("mod.rs", mod_rs)]);
    let predicates: Vec<String> = ModuleTable::new(dir.path())
        .cfg_predicates(&segs(&["admin"]))
        .into_iter()
        .map(|predicate| predicate.replace(' ', ""))
        .collect();
    assert_eq!(predicates, expected);
}

/// The end-to-end view: a route file loaded through `routes/admin.rs`'s
/// `#[path]` is collected as the gated module `routes::admin::x`, not as
/// the unresolvable `routes::helpers::x`.
#[test]
fn collected_route_in_a_path_loaded_file_is_called_through_its_chain() {
    let dir = tree(&[
        ("routes/mod.rs", "pub mod admin;"),
        (
            "routes/admin.rs",
            "#[cfg(feature = \"x\")] #[path = \"helpers/x.rs\"] pub mod x;",
        ),
        ("routes/helpers/x.rs", "#[route(get)] pub async fn h() {}\n"),
    ]);
    let routes = dir.path().join("routes");
    let (metadata, _) = crate::collector::collect_metadata(&routes, "routes", &[]).unwrap();
    assert!(metadata.routes.is_empty());
    let gated: Vec<(&str, &str, &[String])> = metadata
        .cfg_routes
        .iter()
        .map(|route| {
            (
                route.module_path.as_str(),
                route.path.as_str(),
                route.cfg.as_slice(),
            )
        })
        .collect();
    assert_eq!(
        gated,
        [(
            "routes::admin::x",
            "/helpers/x",
            &["feature = \"x\"".to_string()][..]
        )]
    );
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
/// A junction, not a directory symlink: it needs no privilege (Developer Mode),
/// so the test runs on a local Windows build too.
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "mklink /J exited with {status}"
        )))
    }
}

/// A directory symlink back onto its own folder (`routes/loop_back ->
/// routes`, declared by `routes/mod.rs`) reaches the declaring file under a
/// longer lexical path at every level: the walk keys its cycle guard on the
/// canonical spelling, so the loop ends after the first chain.
#[test]
fn directory_symlink_loop_terminates() {
    let dir = tree(&[("routes/mod.rs", "pub mod loop_back;")]);
    let routes = dir.path().join("routes");
    // Creating links can need privileges (Windows: Developer Mode). Where they
    // are refused the walk goes unchecked, so CI fails rather than pass without
    // checking anything; a local run without the privilege skips the test.
    if let Err(error) = symlink_dir(&routes, &routes.join("loop_back")) {
        assert!(
            crate::env_access::var_os("CI").is_none(),
            "cannot create directory links in CI, the symlink loop went unchecked: {error}"
        );
        eprintln!("skipping directory symlink loop test: cannot create directory links: {error}");
        return;
    }
    file_cache::bump_epoch();
    let table = ModuleTable::new(&routes);
    assert_eq!(
        table.by_segments.keys().collect::<Vec<_>>(),
        vec![&segs(&["loop_back"])]
    );
}

/// The shared table is kept while the declarers are unchanged and rebuilt
/// once one changes (an edit in rust-analyzer's long-lived server).
#[test]
fn shared_table_is_kept_until_a_declarer_changes() {
    let dir = tree(&[("routes/mod.rs", "mod admin;\n"), ("routes/admin.rs", "")]);
    let folder = dir.path().join("routes");
    let first = ModuleTable::shared(&folder, &[]);
    file_cache::bump_epoch();
    let again = ModuleTable::shared(&folder, &[]);
    assert!(
        std::rc::Rc::ptr_eq(&first, &again),
        "unchanged declarers: kept"
    );
    assert_eq!(
        again.cfg_predicates(&segs(&["admin"])),
        Vec::<String>::new()
    );
    std::fs::write(folder.join("mod.rs"), "#[cfg(unix)]\nmod admin;\n").unwrap();
    file_cache::bump_epoch();
    let edited = ModuleTable::shared(&folder, &[]);
    assert_eq!(edited.cfg_predicates(&segs(&["admin"])), ["unix"]);
}
