//! Sidecar of `tests.rs`: `#[cfg]` / `#[cfg_attr]` gating of job twins,
//! modules and attributes (a statically false gate drops the job).

use rstest::rstest;

use super::tests::{crate_with, discover, rows, summary};

/// `#[cfg]` twins of one job in one module index the same function twice
/// under the same module path: that is not an ambiguity, and only the
/// ungated twin is scanned.
#[test]
fn cfg_twins_of_a_job_in_one_module_are_not_ambiguous() {
    let krate = crate_with(&[
        ("lib.rs", "mod late;\npub fn create_app() {}\n"),
        (
            "late.rs",
            "#[cfg(any())]\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n#[cron(\"2 * * * * *\")]\npub async fn tick() {}\n",
        ),
    ]);
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), None);
    assert_eq!(
        summary(&jobs),
        vec![(
            "late".to_owned(),
            "tick".to_owned(),
            "2 * * * * *".to_owned()
        )]
    );
}

/// A `#[cfg_attr(p, cfg(q))]` gates a module or fn like a plain `#[cfg]`: the
/// scan does not read it as a live job.
#[test]
fn cfg_attr_gated_module_and_function_are_not_scanned() {
    let krate = crate_with(&[
        (
            "lib.rs",
            "#[cfg_attr(all(), cfg(any()))]\nmod jobs;\nmod kept;\n",
        ),
        (
            "jobs.rs",
            r#"#[cron("1 * * * * *")] pub async fn tick() {}"#,
        ),
        (
            "kept.rs",
            r#"#[cfg_attr(all(), cfg(any()))] #[cron("2 * * * * *")] pub async fn gated() {}
            #[cron("3 * * * * *")] pub async fn live() {}"#,
        ),
    ]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        rows(&[("kept", "live", "3 * * * * *")])
    );
}

/// `#[cfg_attr(p, cron(..))]` is a job unless `p` is statically false (the
/// compiler drops the attribute then); an unknown `p` keeps it.
#[rstest]
#[case::statically_true("all()", true)]
#[case::unknown("unix", true)]
#[case::statically_false("any()", false)]
fn cfg_attr_cron_is_a_job_unless_its_predicate_is_statically_false(
    #[case] predicate: &str,
    #[case] is_job: bool,
) {
    let live =
        format!("#[cfg_attr({predicate}, cron(\"1 * * * * *\"))]\npub async fn tick() {{}}\n");
    let krate = crate_with(&[("lib.rs", "mod live;\n"), ("live.rs", live.as_str())]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    let expected = if is_job {
        rows(&[("live", "tick", "1 * * * * *")])
    } else {
        rows(&[])
    };
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        expected
    );
}

/// A `cfg_attr` the compiler could not parse is no `cron` attribute, but it
/// does not hide the plain `#[cron]` beside it.
#[test]
fn malformed_cfg_attr_beside_a_plain_cron_still_scans_the_job() {
    let krate = crate_with(&[(
        "lib.rs",
        "#[cfg_attr(unix)]\n#[cron(\"1 * * * * *\")]\npub async fn tick() {}\n",
    )]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        rows(&[("", "tick", "1 * * * * *")])
    );
}

/// Two `cfg_attr` twins of one fn, each a job under its own predicate (R82-MR5-L1):
/// rustc expands one of them per build, so each is registered, gated by its
/// predicate, whichever of them the scan reads first.
#[rstest]
#[case::unix_first(
    "#[cfg_attr(unix, cron(\"1 * * * * *\"))]\n#[cfg_attr(windows, cron(\"2 * * * * *\"))]\n"
)]
#[case::windows_first(
    "#[cfg_attr(windows, cron(\"2 * * * * *\"))]\n#[cfg_attr(unix, cron(\"1 * * * * *\"))]\n"
)]
fn cfg_attr_cron_twins_each_register_their_job(#[case] attrs: &str) {
    let live = format!("{attrs}pub async fn tick() {{}}\n");
    let krate = crate_with(&[("lib.rs", "mod live;\n"), ("live.rs", live.as_str())]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    let jobs = discover(&[], Some(&src), Some(&src.join("lib.rs")));
    let mut found: Vec<(String, Vec<String>)> = jobs
        .iter()
        .map(|job| (job.expression.clone(), job.cfg.clone()))
        .collect();
    found.sort();
    assert_eq!(
        found,
        vec![
            ("1 * * * * *".to_owned(), vec!["unix".to_owned()]),
            ("2 * * * * *".to_owned(), vec!["windows".to_owned()]),
        ]
    );
}

/// L6: an inner `#![cfg(..)]` at the top of a job's body is an attribute of
/// the fn (for `syn` and for rustc): a statically false one drops the job
/// like the same gate written outside, and a true one keeps it.
#[test]
fn an_inner_cfg_of_the_body_gates_the_job_like_an_outer_one() {
    let krate = crate_with(&[
        ("lib.rs", "mod inner;\nmod outer;\n"),
        (
            "inner.rs",
            "#[cron(\"1 * * * * *\")]\npub async fn dead() {\n    #![cfg(any())]\n}\n\
             #[cron(\"2 * * * * *\")]\npub async fn live() {\n    #![cfg(all())]\n    //! Runs.\n}\n",
        ),
        (
            "outer.rs",
            "#[cfg(any())]\n#[cron(\"1 * * * * *\")]\npub async fn dead() {}\n\
             #[cfg(all())]\n#[cron(\"2 * * * * *\")]\npub async fn live() {}\n",
        ),
    ]);
    crate::schema_macro::file_cache::bump_epoch();
    let src = krate.path().join("src");
    assert_eq!(
        summary(&discover(&[], Some(&src), Some(&src.join("lib.rs")))),
        rows(&[
            ("inner", "live", "2 * * * * *"),
            ("outer", "live", "2 * * * * *")
        ])
    );
}
