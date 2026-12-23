//! The lookups that go through the module tree read a module once
//! (`module_scope::struct_index`), however many `schema_type!` calls ask.

use rstest::rstest;

use super::*;
use crate::schema_macro::file_cache::bump_epoch;
use crate::schema_macro::module_scope::index_builds;

/// A source the call site names through an import, one of an inline module,
/// one behind `#[path]` and one a module re-exports are each found through
/// the module tree. Cycle 2 round 10: every such call parsed the source file
/// again (300 DTOs of one 517 KB file: 300 parses, 52 s); now the module is
/// walked once, in the first expansion that asks, and a later expansion gets
/// the same definition.
#[rstest]
#[case::imported("A", "use crate::models::{A, B};", "pub mod models;")]
#[case::imported_by_a_glob("A", "use crate::models::*;", "pub mod models;")]
#[case::inline(
    "crate::inline::A",
    "",
    "pub mod inline { pub struct A { pub a: u8 } pub struct B { pub b: u8 } }"
)]
#[case::redirected("crate::placed::A", "", "#[path = \"models.rs\"] pub mod placed;")]
// The re-exporting module is walked; the one that defines the struct is a
// file of its own, read through that file.
#[case::re_exported(
    "crate::front::A",
    "",
    "pub mod models; pub mod front { pub use crate::models::{A, B}; }"
)]
fn a_source_module_is_walked_once(#[case] first: &str, #[case] imports: &str, #[case] root: &str) {
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let call_site = src.join("routes.rs");
    let files = [
        ("lib.rs", format!("{root}\npub mod routes;\n")),
        (
            "models.rs",
            "pub struct A { pub a: u8 }\npub struct B { pub b: u8 }\n".to_string(),
        ),
        ("routes.rs", format!("{imports}\n")),
    ];
    for (name, text) in files {
        std::fs::write(src.join(name), text).unwrap();
        // Outside the racy window: the fingerprint then vouches for the text.
        crate::trust::test_support::backdate(&src.join(name));
    }
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();

    let second = first.replace('A', "B");
    let before = index_builds();
    let mut definitions = Vec::new();
    for source in [first, &second, first, &second] {
        // Every `schema_type!` call is an expansion of its own.
        bump_epoch();
        let ty: syn::Type = syn::parse_str(source).unwrap();
        let (found, _) = find_struct_with_call_site(&ty, Some(&call_site), 2).unwrap();
        definitions.push(found.definition);
    }
    assert_eq!(index_builds() - before, 1, "{first}");
    assert!(definitions[0].contains("pub a : u8"), "{definitions:?}");
    assert!(definitions[1].contains("pub b : u8"), "{definitions:?}");
    // A hit hands out what the miss did.
    assert_eq!(definitions[0], definitions[2]);
    assert_eq!(definitions[1], definitions[3]);
}
