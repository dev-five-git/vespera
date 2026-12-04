//! Sidecar of `tests.rs`: a `#[path]` on an inline module nested in another
//! inline module resolves under the outer module's directory.

use super::tests::{crate_with, discover, rows, summary};

/// `#[path = "inner"] mod n { #[path = "deeper"] mod k { mod leaf; } }` in a
/// non-mod-rs file: `n` names `src/inner`, so `k` names `src/inner/deeper`
/// (the outer module's directory), not a directory under `src/nested/`.
#[test]
fn inline_path_nested_in_an_inline_module_resolves_under_its_directory() {
    let krate = crate_with(&[
        ("lib.rs", "mod nested;"),
        (
            "nested.rs",
            r#"#[path = "inner"] mod n { #[path = "deeper"] mod k { mod leaf; } }"#,
        ),
        (
            "inner/deeper/leaf.rs",
            r#"#[cron("2 * * * * *")] pub async fn leaf() {}"#,
        ),
        (
            "nested/inner/deeper/leaf.rs",
            r#"#[cron("3 * * * * *")] pub async fn wrong() {}"#,
        ),
    ]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        rows(&[("nested::n::k::leaf", "leaf", "2 * * * * *")])
    );
}

/// `#[path = "missing/../shared"] mod jobs { mod tick; }` at file level: the
/// inline module's children resolve under `src/shared`. The `..` is folded
/// lexically, so the intermediate `missing` directory need not exist (a POSIX
/// lookup walks the components in order and fails at `missing`).
#[test]
fn inline_path_with_parent_dir_resolves_its_children_under_the_folded_base() {
    let krate = crate_with(&[
        (
            "lib.rs",
            r#"#[path = "missing/../shared"] mod jobs { mod tick; }"#,
        ),
        (
            "shared/tick.rs",
            r#"#[cron("4 * * * * *")] pub async fn tick_job() {}"#,
        ),
    ]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        rows(&[("jobs::tick", "tick_job", "4 * * * * *")])
    );
}
