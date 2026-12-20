//! The on-disk summary cache (`persist`): a later rustc process reuses the
//! summaries of unchanged files, and every change the walk depends on is seen.
//! Each expansion runs on a fresh thread, so the in-process content cache of
//! an earlier one cannot mask a stale summary read back from disk.

use std::fs;

use super::tests::{crate_with, summary};
use super::*;

/// One expansion of `krate` in a fresh "process" (thread): its jobs and how
/// many files it parsed. `args` replaces the compiler's arguments.
fn expand(krate: &tempfile::TempDir, args: Option<&str>) -> (Vec<(String, String, String)>, u64) {
    let src = krate.path().join("src");
    let args = args.map(str::to_owned);
    std::thread::spawn(move || {
        let _args = args.map(|args| {
            crate::env_access::test_env::set_var(crate::env_access::COMPILER_ARGS_KEY, args)
        });
        let _ = super::super::profile::take_summary();
        let jobs = discover_cron_jobs(&[], Some(&src), Some(&src.join("lib.rs"))).unwrap();
        let counters = super::super::profile::take_summary();
        let parses = counters
            .split(' ')
            .find_map(|counter| counter.strip_prefix("cron_parse="))
            .and_then(|count| count.parse().ok())
            .unwrap();
        (summary(&jobs), parses)
    })
    .join()
    .unwrap()
}

fn job(module: &str, name: &str) -> (String, String, String) {
    (module.to_owned(), name.to_owned(), "1 * * * * *".to_owned())
}

fn write(krate: &tempfile::TempDir, relative: &str, content: &str) {
    fs::write(krate.path().join("src").join(relative), content).unwrap();
}

const TICK: &str = r#"#[vespera::cron("1 * * * * *")] pub async fn tick() {}"#;

#[test]
fn unchanged_files_are_not_parsed_again() {
    let krate = crate_with(&[
        ("lib.rs", "mod jobs; mod other;"),
        ("jobs.rs", TICK),
        ("other.rs", "use a::b;"),
    ]);
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 3));
    // A later process reads every summary back.
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 0));
    // Only the edited file is parsed again.
    write(&krate, "other.rs", "use a::b; use c::d;");
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 1));
    assert_eq!(expand(&krate, None).1, 0);
}

/// A module file created where the walk once found none, a deleted one, a
/// `#[path]` retarget, a job moved to another module and a job added to a file
/// that had none: the walk is live, so each is seen at once.
#[test]
fn every_tree_change_is_seen() {
    let krate = crate_with(&[("lib.rs", "mod a; mod b;"), ("b.rs", TICK)]);
    assert_eq!(expand(&krate, None).0, [job("b", "tick")]);
    // `a.rs` was probed missing; now it exists.
    write(
        &krate,
        "a.rs",
        r#"#[vespera::cron("1 * * * * *")] pub async fn alpha() {}"#,
    );
    assert_eq!(
        expand(&krate, None).0,
        [job("a", "alpha"), job("b", "tick")]
    );
    // `b.rs` is deleted.
    fs::remove_file(krate.path().join("src").join("b.rs")).unwrap();
    assert_eq!(expand(&krate, None).0, [job("a", "alpha")]);
    // `#[path]` retargets `a` to another file, then to a third one.
    write(
        &krate,
        "x.rs",
        r#"#[vespera::cron("1 * * * * *")] pub async fn x_job() {}"#,
    );
    write(
        &krate,
        "y.rs",
        r#"#[vespera::cron("1 * * * * *")] pub async fn y_job_two() {}"#,
    );
    write(&krate, "lib.rs", r#"#[path = "x.rs"] mod a;"#);
    assert_eq!(expand(&krate, None).0, [job("a", "x_job")]);
    write(&krate, "lib.rs", r#"#[path = "y.rs"] mod a; "#);
    assert_eq!(expand(&krate, None).0, [job("a", "y_job_two")]);
    // The job moves from `y.rs` (module `a`) to a new module `c`.
    write(
        &krate,
        "c.rs",
        r#"#[vespera::cron("1 * * * * *")] pub async fn y_job_two() {}"#,
    );
    write(&krate, "y.rs", "");
    write(&krate, "lib.rs", r#"#[path = "y.rs"] mod a; mod c;"#);
    assert_eq!(expand(&krate, None).0, [job("c", "y_job_two")]);
    // A job is added to `y.rs`, which held none.
    write(&krate, "y.rs", TICK);
    assert_eq!(
        expand(&krate, None).0,
        [job("a", "tick"), job("c", "y_job_two")]
    );
}

/// The summaries depend on the compiler's arguments (`--cfg feature` decides a
/// statically dead module): another argument set never reads them back.
#[test]
fn another_argument_set_ignores_the_stored_summaries() {
    let krate = crate_with(&[
        ("lib.rs", r#"#[cfg(not(feature = "off"))] mod jobs;"#),
        ("jobs.rs", TICK),
    ]);
    let featured = "rustc\n--crate-name\napp\n--cfg\nfeature=\"off\"";
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 2));
    assert_eq!(expand(&krate, Some(featured)), (vec![], 2));
    // The feature set names its own cache file (`current_crate_tag`), so the
    // first argument set's summaries are still there, and still right.
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 0));
    // Another `--extern` set shares the file name but not the key.
    let externs = "rustc\n--crate-name\napp\n--extern\nother=/deps/libother.rlib";
    assert_eq!(
        expand(&krate, Some(externs)),
        (vec![job("jobs", "tick")], 2)
    );
    assert_eq!(expand(&krate, Some(externs)).1, 0);
}

/// An unreadable or foreign cache file is ignored, and a file without
/// metadata (gone) is summarised without being recorded.
#[test]
fn bad_cache_files_and_missing_files() {
    let krate = crate_with(&[("lib.rs", "mod jobs;"), ("jobs.rs", TICK)]);
    assert_eq!(expand(&krate, None).1, 2);
    let vespera_dir = super::super::path_utils::find_target_dir(krate.path()).join("vespera");
    let cache = fs::read_dir(&vespera_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("cron-"))
        })
        .expect("the summary cache is written");
    fs::write(&cache, "not json").unwrap();
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 2));
    let text = fs::read_to_string(&cache).unwrap();
    fs::write(&cache, text.replacen("\"format\":1", "\"format\":0", 1)).unwrap();
    assert_eq!(expand(&krate, None).1, 2);

    let src = krate.path().join("src");
    persist::begin(&src);
    let missing = src.join("missing.rs");
    assert!(persist::summary(&missing, &canonical_display(&missing)).is_none());
    persist::finish();
    // Without a session nothing is stored, and ending none is a no-op.
    assert!(persist::summary(&src.join("jobs.rs"), "jobs").is_some());
    persist::finish();
}
