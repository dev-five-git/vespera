//! The crate root rustc compiles declares modules as `src/lib.rs` does: a
//! custom `[lib] path`, or a binary with modules of its own.

use rstest::rstest;

use super::tests::crate_with;
use super::*;
use crate::env_access::{COMPILER_ARGS_KEY, test_env};
use crate::schema_macro::crate_layout::test_call_site;

/// A `#[cfg(test)] mod fixtures;` of such a root makes the file test-only: its
/// types were documented by `cargo test` and not by `cargo build`.
#[rstest]
#[case::custom_lib("src/api.rs")]
#[case::a_binary_with_modules("src/bin/server/main.rs")]
fn the_root_being_compiled_gates_its_modules(#[case] root: &str) {
    let dir = Path::new(root).parent().unwrap();
    let file = |name: &str| dir.join(name).to_string_lossy().replace('\\', "/");
    let within = |file: &str| file.trim_start_matches("src/").to_owned();
    let krate = crate_with(&[
        ("lib.rs", "pub mod other;\n"),
        (
            &within(root),
            "#[cfg(test)]\nmod fixtures;\nmod models;\n#[cfg(test)]\n#[path = \"beside.rs\"]\nmod hidden;\n",
        ),
        (&within(&file("fixtures.rs")), "pub struct Fixture;\n"),
        (&within(&file("beside.rs")), "pub struct Hidden;\n"),
        (&within(&file("models.rs")), "pub struct User;\n"),
    ]);
    let root = krate.path().join(root);
    let args = format!("rustc\n--crate-name\nserver\n{}", root.display());
    let _manifest = test_env::set_var("CARGO_MANIFEST_DIR", krate.path());
    let _args = test_env::set_var(COMPILER_ARGS_KEY, args);
    let _call_site = test_call_site::set(root);
    file_cache::bump_epoch();
    let mut scope = TestScope::current();
    let mut test_only = |name: &str| scope.file_test_only(&krate.path().join(file(name)));
    assert!(test_only("fixtures.rs"));
    assert!(test_only("beside.rs"));
    assert!(!test_only("models.rs"));
}
