//! Cycle 2 round 11: an attribute macro on a module around the source, and
//! the scan held against the parse over generated rules.

use rstest::rstest;

use super::tests::item;
use super::*;
use crate::schema_macro::file_cache::bump_epoch;

/// An attribute macro on a `mod` receives every item of the module before
/// any derive in it runs, so the text of a struct in it does not show what
/// its derive will write: the rule is copied, as before the functions
/// existed (`#[rewrite] mod models { .. }` with the DTO expanded first named
/// a function the derive never wrote, E0599). A derive that already ran
/// recorded what it wrote, wherever it stands.
#[rstest]
#[case::plain("pub mod models { SRC }", "crate::models", true)]
#[case::on_the_module("#[rewrite] pub mod models { SRC }", "crate::models", false)]
#[case::further_up(
    "#[tools::rewrite] pub mod outer { pub mod models { SRC } }",
    "crate::outer::models",
    false
)]
#[case::built_in(
    "#[cfg(all())] #[allow(dead_code)] pub mod outer { #[macro_use] pub mod models { SRC } }",
    "crate::outer::models",
    true
)]
fn a_struct_under_an_attribute_macro_on_its_module(
    #[case] root: &str,
    #[case] module: &str,
    #[case] expected: bool,
) {
    let text = "#[derive(vespera::Schema)] pub struct S { #[garde(custom(check))] pub n: usize }";
    let dir = tempfile::TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), root.replace("SRC", text)).unwrap();
    let _guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    bump_epoch();
    let module: Vec<String> = module.split("::").map(String::from).collect();
    let mut read = item(text);
    let marked = mark_rule_fns(&mut read, text, &[], &module, &|_| Take::Named);
    assert_eq!(marked, expected, "{root}");
    let recorded = ["__vespera_garde_n_0".to_string()];
    let mut stored = item(text);
    assert!(mark_rule_fns(&mut stored, text, &recorded, &module, &|_| {
        Take::Named
    }));
}
