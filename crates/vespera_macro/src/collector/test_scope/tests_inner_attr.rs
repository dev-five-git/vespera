//! Unit tests for a file's own inner `#![cfg(..)]` in `collector::test_scope`
//! (round-55 macrorest R55-MR1-M1): the file's gate applies to every item in
//! it and to the `mod`s it declares, as an outer `#[cfg(..)]` would, so a
//! schema in a `#![cfg(test)]` file is documented under `cargo test` only.

use super::tests::crate_with;
use super::*;

/// A schema in a file whose own inner `#![cfg(test)]` gates it, declared by an
/// ungated `mod`: the file is test-only, so its schema is left out of the
/// document in every build that does not compile it.
#[test]
fn file_with_inner_test_cfg_is_test_only() {
    let krate = crate_with(&[
        ("lib.rs", "mod fixtures;\n"),
        (
            "fixtures.rs",
            "#![cfg(test)]\n#[derive(Schema)]\npub struct Fixture {\n    pub id: i32,\n}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("fixtures.rs")));
    let fixture = format!("{}::Fixture@3:11", src.join("fixtures.rs").display());
    assert!(stored::StoredTypes::of(scope).test_only(&fixture));
}

/// An item-level `#[cfg(test)]` schema in a file that is production as a whole:
/// the file gate does not answer, so the item lookup at the struct's position
/// decides (`Fixture` is test-only, `Kept` in the same file is not).
#[test]
fn test_only_item_in_a_production_file_is_test_only() {
    let krate = crate_with(&[
        ("lib.rs", "mod models;\n"),
        (
            "models.rs",
            "pub struct Kept {}\n#[cfg(test)]\n#[derive(Schema)]\npub struct Fixture {\n    pub id: i32,\n}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let models = src.join("models.rs").display().to_string();
    let mut scope = TestScope::new(Some(&src));
    assert!(!scope.file_test_only(&src.join("models.rs")));
    let (fixture, kept) = (
        format!("{models}::Fixture@4:11"),
        format!("{models}::Kept@1:11"),
    );
    let mut types = stored::StoredTypes::of(scope);
    assert!(types.test_only(&fixture));
    assert!(!types.test_only(&kept));
}

/// A file declared by a `mod.rs` whose inner `#![cfg(test)]` gates it: the
/// declaring `mod.rs` is test-only, so every `mod` it declares is too, and
/// the schema in that child file is test-only.
#[test]
fn file_declared_under_an_inner_test_cfg_mod_rs_is_test_only() {
    let krate = crate_with(&[
        ("lib.rs", "mod test_support;\n"),
        ("test_support/mod.rs", "#![cfg(test)]\npub mod models;\n"),
        ("test_support/models.rs", "pub struct Fixture {}\n"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("test_support/mod.rs")));
    assert!(scope.file_test_only(&src.join("test_support/models.rs")));
}

/// An inner `cfg` that a production build can hold (a feature, or `cfg_attr`
/// over one) gates nothing: the files stay production.
#[test]
fn file_with_inner_feature_cfg_stays_production() {
    let krate = crate_with(&[
        ("lib.rs", "mod gated;\nmod kept;\n"),
        (
            "gated.rs",
            "#![cfg(feature = \"admin\")]\npub struct Gated {}\n",
        ),
        (
            "kept.rs",
            "#![cfg_attr(feature = \"admin\", cfg(test))]\npub struct Kept {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(!scope.file_test_only(&src.join("gated.rs")));
    assert!(!scope.file_test_only(&src.join("kept.rs")));
}

/// A `#[path]` module whose file holds an inner `#![cfg(test)]` gates the
/// `mod`s that file declares (R93-MR1-M1): the `#[path]` walk must not keep
/// the child file production just because the declaration is ungated.
#[test]
fn path_module_file_with_inner_test_cfg_gates_its_children() {
    let krate = crate_with(&[
        ("lib.rs", "#[path = \"support.rs\"]\nmod support;\n"),
        ("support.rs", "#![cfg(test)]\npub mod child;\n"),
        ("child.rs", "pub struct Fixture {}\n"),
    ]);
    let src = krate.path().join("src");
    let mut scope = TestScope::new(Some(&src));
    assert!(scope.file_test_only(&src.join("support.rs")));
    assert!(scope.file_test_only(&src.join("child.rs")));
}
