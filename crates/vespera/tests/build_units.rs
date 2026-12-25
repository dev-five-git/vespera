//! What `vespera_macro` and the application share is compiled once.
//!
//! Cargo builds a crate a second time for the proc macro when that half of the
//! dependency graph asks for other features of it than the application's half
//! does. `vespera_core`, which both halves hold, names the features axum turns
//! on, so a dev build of an application saves a second serde, `serde_json` and
//! `regex` (and what is built on them).

use std::process::Command;

/// The packages `cargo tree` names, one a line.
fn tree(arguments: &[&str]) -> String {
    let tree = Command::new(env!("CARGO"))
        .args(["tree", "--edges", "normal", "--prefix", "none"])
        .args(arguments)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    let errors = String::from_utf8_lossy(&tree.stderr);
    assert!(tree.status.success(), "{errors}");
    String::from_utf8_lossy(&tree.stdout).into_owned()
}

/// Nothing of an application is compiled before `vespera_macro` is, so a crate
/// below it delays every clean build. `serde` with its derive (a proc macro
/// that itself waits for `syn`) held it up for seconds: `vespera_core::record`
/// is there instead.
#[test]
fn the_macro_does_not_wait_for_the_serde_derive() {
    let below = tree(&["--package", "vespera_macro", "--all-features"]);
    assert!(below.contains("serde_core "), "{below}");
    for late in ["serde ", "serde_derive "] {
        assert!(
            !below.lines().any(|line| line.starts_with(late)),
            "`{late}` below the macro:\n{below}"
        );
    }
}

#[test]
fn the_macro_and_the_application_share_their_dependencies() {
    let twice = tree(&["--package", "vespera", "--duplicates", "--depth", "0"]);
    for shared in [
        "serde",
        "serde_core",
        "serde_json",
        "memchr",
        "regex",
        "vespera_core",
    ] {
        let compiled_twice = twice
            .lines()
            .any(|line| line.starts_with(&format!("{shared} ")));
        assert!(!compiled_twice, "two builds of `{shared}`:\n{twice}");
    }
}
