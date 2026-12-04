//! Unit tests for the inline `#[path]` modules of `collector::test_scope`: an
//! inline `#[path = "d"] mod h { .. }` loads its children from `d/`, as rustc
//! does, not from `h/`.

use super::tests::crate_with;
use super::*;

/// A test-gated child of an inline `#[path = "fixtures"]` module is loaded
/// from `fixtures/x.rs`, so that file is test-only. `helpers/x.rs`, the
/// directory the module's name suggests, is compiled by no build.
#[test]
fn test_gated_child_of_an_inline_path_module_is_test_only() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[path = \"fixtures\"]\nmod helpers {\n    #[cfg(test)]\n    mod x;\n}\n",
        ),
        ("fixtures/x.rs", "pub struct Fixture {}"),
        ("helpers/x.rs", "pub struct Kept {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("fixtures/x.rs")));
    assert!(!scope.file_test_only(&src.join("helpers/x.rs")));
}

/// An ungated child of an inline `#[path]` module is loaded in every build,
/// so its file stays production.
#[test]
fn ungated_child_of_an_inline_path_module_is_production() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[path = \"fixtures\"]\nmod helpers {\n    mod x;\n}\n",
        ),
        ("fixtures/x.rs", "pub struct Kept {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(!scope.file_test_only(&src.join("fixtures/x.rs")));
}

/// A test-gated inline `#[path]` module gates the children it loads, even the
/// ungated ones.
#[test]
fn ungated_child_of_a_gated_inline_path_module_is_test_only() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[cfg(test)]\n#[path = \"fixtures\"]\nmod helpers {\n    mod x;\n}\n",
        ),
        ("fixtures/x.rs", "pub struct Fixture {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("fixtures/x.rs")));
}

/// An inline `#[path]` module nested in another inline module loads its
/// children under the enclosing block's directory: `outer/fixtures/x.rs`, not
/// `outer/helpers/x.rs`.
#[test]
fn gated_inline_path_module_nests_under_its_enclosing_block() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "mod outer {\n    #[cfg(test)]\n    #[path = \"fixtures\"]\n    mod helpers {\n        mod x;\n    }\n}\n",
        ),
        ("outer/fixtures/x.rs", "pub struct Fixture {}"),
        ("outer/helpers/x.rs", "pub struct Kept {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("outer/fixtures/x.rs")));
    assert!(!scope.file_test_only(&src.join("outer/helpers/x.rs")));
}

/// rustc resolves an inline `#[path = "d"] mod h { .. }` of a non-mod-rs file
/// (`routes.rs`) against that file's own directory, so its gated child loads
/// `d/x.rs`, not `routes/d/x.rs` (checked against rustc, round-41 R41-M1-L1).
#[test]
fn test_gated_child_of_an_inline_path_module_in_a_non_mod_rs_file_is_beside_the_file() {
    let krate = crate_with(&[
        ("lib.rs", "mod routes;\n"),
        (
            "routes.rs",
            "#[path = \"d\"]\nmod h {\n    #[cfg(test)]\n    mod x;\n}\n",
        ),
        ("d/x.rs", "pub struct Fixture {}"),
        ("routes/d/x.rs", "pub struct Kept {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("d/x.rs")));
    assert!(!scope.file_test_only(&src.join("routes/d/x.rs")));
}

/// An undecided `cfg_attr(p, path = "a")` on an inline module loads its
/// gated child from `a/x.rs` while `p` holds, and from `h/x.rs` otherwise, so
/// both files are test-only (R81-MR1-L2: each variant's block is walked, not
/// only the module's own name).
#[test]
fn test_gated_child_of_an_undecided_inline_path_module_is_test_only_in_every_arm() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[cfg_attr(p, path = \"a\")]\nmod h {\n    #[cfg(test)]\n    mod x;\n}\n",
        ),
        ("a/x.rs", "pub struct Arm {}"),
        ("h/x.rs", "pub struct Own {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("a/x.rs")));
    assert!(scope.file_test_only(&src.join("h/x.rs")));
}

/// An ungated child of an undecided `cfg_attr(p, path = "a")` inline module
/// stays production in both arms: `a/x.rs` (while `p` holds) is loaded in
/// every build that loads it, so it must not be marked test-only.
#[test]
fn ungated_child_of_an_undecided_inline_path_module_is_production_in_every_arm() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[cfg_attr(p, path = \"a\")]\nmod h {\n    mod x;\n}\n",
        ),
        ("a/x.rs", "pub struct Arm {}"),
        ("h/x.rs", "pub struct Own {}"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(!scope.file_test_only(&src.join("a/x.rs")));
    assert!(!scope.file_test_only(&src.join("h/x.rs")));
}
