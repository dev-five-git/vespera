//! Unit tests for the `#[path]` variants of a `mod` (R71-MR1-L1): a
//! `cfg_attr(p, path = "..")` names its file while `p` holds, and an undecided
//! `p` also keeps the module's own name.

use rstest::rstest;

use super::path_variants::{definite_path, path_variants};
use super::tests::crate_with;
use super::*;

/// `(path, test_only)` of each variant, for compact expectations.
fn summary(source: &str) -> Vec<(Option<String>, bool)> {
    let file: syn::File = syn::parse_str(source).expect("source parses");
    let Some(syn::Item::Mod(module)) = file.items.first() else {
        panic!("a mod item");
    };
    path_variants(&module.attrs)
        .into_iter()
        .map(|variant| (variant.path, variant.test_only))
        .collect()
}

#[rstest]
#[case::direct_path("#[path = \"x.rs\"] mod m;", &[(Some("x.rs"), false)])]
#[case::direct_non_literal_path("#[path = concat!(\"a\", \".rs\")] mod m;", &[(None, false)])]
#[case::no_path("mod m;", &[(None, false)])]
#[case::statically_true("#[cfg_attr(all(), path = \"x.rs\")] mod m;", &[(Some("x.rs"), false)])]
#[case::statically_false("#[cfg_attr(false, path = \"x.rs\")] mod m;", &[(None, false)])]
// R72-MR1-L1: every `cfg_attr(p, path)` of the `mod` counts, in source order.
#[case::two_undecided_paths(
    "#[cfg_attr(unix, path = \"a.rs\")] #[cfg_attr(not(unix), path = \"b.rs\")] mod m;",
    &[(Some("a.rs"), false), (Some("b.rs"), false), (None, false)]
)]
#[case::two_paths_one_test_only(
    "#[cfg_attr(test, path = \"a.rs\")] #[cfg_attr(not(test), path = \"b.rs\")] mod m;",
    &[(Some("a.rs"), true), (Some("b.rs"), false), (None, false)]
)]
#[case::false_then_undecided(
    "#[cfg_attr(false, path = \"a.rs\")] #[cfg_attr(unix, path = \"b.rs\")] mod m;",
    &[(Some("b.rs"), false), (None, false)]
)]
// R73-MR1-L1: the true arm only loads while the undecided arm above does not
// hold, so both arms are variants and the own-name file is gone.
#[case::undecided_then_true(
    "#[cfg_attr(unix, path = \"a.rs\")] #[cfg_attr(all(), path = \"b.rs\")] mod m;",
    &[(Some("a.rs"), false), (Some("b.rs"), false)]
)]
#[case::test_after_undecided(
    "#[cfg_attr(unix, path = \"a.rs\")] #[cfg_attr(test, path = \"b.rs\")] mod m;",
    &[(Some("a.rs"), false), (Some("b.rs"), true), (None, false)]
)]
#[case::bare_cfg_attr_is_not_a_path("#[cfg_attr] mod m;", &[(None, false)])]
#[case::undecided_non_test(
    "#[cfg_attr(unix, path = \"x.rs\")] mod m;",
    &[(Some("x.rs"), false), (None, false)]
)]
#[case::undecided_test(
    "#[cfg_attr(test, path = \"x.rs\")] mod m;",
    &[(Some("x.rs"), true), (None, false)]
)]
#[case::cfg_attr_without_path("#[cfg_attr(unix, allow(dead_code))] mod m;", &[(None, false)])]
#[case::other_attribute_before_path("#[allow(dead_code)] #[cfg_attr(unix, path = \"x.rs\")] mod m;", &[(Some("x.rs"), false), (None, false)])]
fn path_variants_by_predicate(#[case] source: &str, #[case] expected: &[(Option<&str>, bool)]) {
    let expected: Vec<(Option<String>, bool)> = expected
        .iter()
        .map(|(path, test_only)| (path.map(str::to_string), *test_only))
        .collect();
    assert_eq!(summary(source), expected);
}

#[rstest]
#[case::definite("#[cfg_attr(all(), path = \"x.rs\")] mod m;", Some("x.rs"))]
#[case::undecided("#[cfg_attr(unix, path = \"x.rs\")] mod m;", None)]
// R73-MR1-L1: an undecided arm before a true one leaves two variants.
#[case::undecided_then_true_not_definite(
    "#[cfg_attr(unix, path = \"a.rs\")] #[cfg_attr(all(), path = \"b.rs\")] mod m;",
    None
)]
#[case::own_name("mod m;", None)]
fn definite_path_needs_one_variant(#[case] source: &str, #[case] expected: Option<&str>) {
    let file: syn::File = syn::parse_str(source).expect("source parses");
    let Some(syn::Item::Mod(module)) = file.items.first() else {
        panic!("a mod item");
    };
    assert_eq!(definite_path(&module.attrs).as_deref(), expected);
}

/// An undecided test-only `cfg_attr` path makes its file test-only in the
/// crate walk, while the own-name file stays a production declaration; an
/// undecided non-test `p` keeps both files open.
#[rstest]
#[case::test_only_path(
    "#[cfg_attr(test, path = \"fixtures.rs\")] mod support;",
    "fixtures.rs",
    true
)]
#[case::non_test_path(
    "#[cfg_attr(unix, path = \"fixtures.rs\")] mod support;",
    "fixtures.rs",
    false
)]
fn undecided_path_declaration_is_gated_by_its_predicate(
    #[case] lib: &str,
    #[case] path_file: &str,
    #[case] expected_gated: bool,
) {
    let dir = crate_with(&[("lib.rs", lib), (path_file, "pub fn f() {}")]);
    let walk = path_tree::crate_walk(&dir.path().join("src"), None);
    let decl = walk
        .path_decls
        .iter()
        .find(|decl| matches!(&decl.target, path_tree::TreeRoot::File(file) if file.ends_with(path_file)))
        .expect("the path variant is listed");
    assert_eq!(decl.gated, expected_gated);
}

/// A file loaded from two directories (R82-MR1-L1): `src/a/b.rs` is reached by
/// name from `src/a/mod.rs` (its `mod x;` child is `src/a/b/x.rs`) and through
/// `#[path = "a/b.rs"]` from lib.rs (its child is `src/a/x.rs`). Only the second
/// walk reaches `src/a/x.rs`, whose `#[path]` declaration must be listed in
/// either pop order: the walk that comes first must not hide the other.
#[rstest]
// The walk stack pops the last declaration first, so each case names the walk
// that runs first: the `#[path]` walk, or the by-name walk through `mod a;`.
#[case::path_walk_first("mod a;\n#[path = \"a/b.rs\"]\nmod c;\n")]
#[case::by_name_walk_first("#[path = \"a/b.rs\"]\nmod c;\nmod a;\n")]
fn file_loaded_from_two_directories_keeps_both_children(#[case] lib: &str) {
    let dir = crate_with(&[
        ("lib.rs", lib),
        ("a/mod.rs", "pub mod b;\n"),
        ("a/b.rs", "mod x;\n"),
        ("a/x.rs", "#[path = \"hidden.rs\"]\nmod p;\n"),
        ("a/hidden.rs", "pub fn f() {}\n"),
    ]);
    let decls = &path_tree::crate_walk(&dir.path().join("src"), None).path_decls;
    assert!(
        decls.iter().any(|decl| decl.declarer.ends_with("a/x.rs")),
        "the #[path] declaration of a/x.rs is missed: {:?}",
        decls.iter().map(|decl| &decl.declarer).collect::<Vec<_>>()
    );
}
