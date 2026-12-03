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
    let decls = path_tree::path_declarations(&dir.path().join("src"));
    let decl = decls
        .iter()
        .find(|decl| matches!(&decl.target, path_tree::TreeRoot::File(file) if file.ends_with(path_file)))
        .expect("the path variant is listed");
    assert_eq!(decl.gated, expected_gated);
}
