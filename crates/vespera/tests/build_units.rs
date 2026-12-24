//! What `vespera_macro` and the application share is compiled once.
//!
//! Cargo builds a crate a second time for the proc macro when that half of the
//! dependency graph asks for other features of it than the application's half
//! does. `vespera_core`, which both halves hold, names the features axum turns
//! on, so a dev build of an application saves a second serde, `serde_json` and
//! `regex` (and what is built on them).

use std::process::Command;

#[test]
fn the_macro_and_the_application_share_their_dependencies() {
    let tree = Command::new(env!("CARGO"))
        .args(["tree", "--package", "vespera", "--edges", "normal"])
        .args(["--duplicates", "--depth", "0", "--prefix", "none"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    let errors = String::from_utf8_lossy(&tree.stderr);
    assert!(tree.status.success(), "{errors}");
    let twice = String::from_utf8_lossy(&tree.stdout);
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
