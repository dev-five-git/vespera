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
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("cron-") && !name.starts_with("cron-marks-")
        })
        .expect("the summary cache is written");
    fs::write(&cache, "not json").unwrap();
    assert_eq!(expand(&krate, None), (vec![job("jobs", "tick")], 2));
    let text = fs::read_to_string(&cache).unwrap();
    fs::write(&cache, text.replacen("\"format\":2", "\"format\":0", 1)).unwrap();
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

/// PERF: the key covers what the walk reads off the command line (the `--cfg`
/// set, `--test`, the crate name, the `--extern` crate names), not the whole
/// argv: `cargo check` and `cargo build` of one crate differ in `--emit`,
/// `-C metadata` and the `--extern` file names (`.rmeta` / `.rlib`), and
/// alternating them no longer discards every summary.
#[test]
fn check_and_build_share_the_stored_summaries() {
    let krate = crate_with(&[("lib.rs", "mod jobs;"), ("jobs.rs", TICK)]);
    // The build directory of both: `<crate>/target/debug/deps` (an absolute
    // `--out-dir` names the target directory the cache file lives in).
    let deps = krate.path().join("target").join("debug").join("deps");
    let deps = deps.to_string_lossy();
    let check = &format!(
        "rustc\n--crate-name\napp\n--emit=dep-info,metadata\n-C\nmetadata=1111\n--out-dir\n{deps}\n--extern\nother={deps}/libother-aaaa.rmeta"
    );
    let build = &format!(
        "rustc\n--crate-name\napp\n--emit=dep-info,link\n-C\nmetadata=2222\n-C\nextra-filename=-2222\n--out-dir\n{deps}\n--extern\nother={deps}/libother-bbbb.rlib"
    );
    assert_eq!(expand(&krate, Some(check)), (vec![job("jobs", "tick")], 2));
    assert_eq!(expand(&krate, Some(build)).1, 0, "the same key");
    assert_eq!(expand(&krate, Some(check)).1, 0);
    // What the walk does read still separates the keys.
    let harness = format!("{check}\n--test");
    let renamed = check.replace("--crate-name\napp", "--crate-name\nother_app");
    let cfg = format!("{check}\n--cfg\ntokio_unstable");
    for args in [&harness, &renamed, &cfg] {
        assert_eq!(expand(&krate, Some(args)).1, 2, "{args}");
    }
}

/// M1: a summary read back is the file's only while the file is the one it
/// was computed from. A job rewritten with the same length and its mtime
/// restored (inside the racy window of the record, or — where the platform
/// has a change time — long after) is summarised again; a touched file is
/// verified by content and not parsed; `VESPERA_CACHE_VERIFY=content` reads
/// every file.
#[test]
fn a_same_length_rewrite_with_the_mtime_restored_is_summarised_again() {
    use crate::trust::test_support::{backdate, set_mtime};
    let krate = crate_with(&[("lib.rs", "mod jobs;"), ("jobs.rs", TICK)]);
    let jobs = krate.path().join("src").join("jobs.rs");
    let rewritten = TICK.replace("1 * * * * *", "5 * * * * *");
    let expect = |expr: &str| vec![("jobs".to_owned(), "tick".to_owned(), expr.to_owned())];
    crate::trust::test_support::make_racy(&jobs);
    assert_eq!(expand(&krate, None), (expect("1 * * * * *"), 2));

    // Inside the racy window: the stat reads as before, the content does not.
    let modified = fs::metadata(&jobs).unwrap().modified().unwrap();
    fs::write(&jobs, &rewritten).unwrap();
    set_mtime(&jobs, modified);
    assert_eq!(expand(&krate, None), (expect("5 * * * * *"), 1));

    // Aged files are trusted by their metadata: nothing is parsed, and a
    // touch (another mtime, the same content) parses nothing either.
    backdate(&jobs);
    backdate(&krate.path().join("src").join("lib.rs"));
    assert_eq!(expand(&krate, None).1, 0);
    let aged = fs::metadata(&jobs).unwrap().modified().unwrap();
    set_mtime(&jobs, aged - std::time::Duration::from_secs(60));
    assert_eq!(expand(&krate, None), (expect("5 * * * * *"), 0));

    // Outside the window, the mtime restored: seen through the change time.
    let touched = fs::metadata(&jobs).unwrap().modified().unwrap();
    fs::write(&jobs, TICK).unwrap();
    set_mtime(&jobs, touched);
    let (found, parsed) = expand(&krate, None);
    assert_eq!(found == expect("1 * * * * *"), cfg!(unix), "{found:?}");
    assert_eq!(parsed, u64::from(cfg!(unix)));
    // Opt-in content verification sees it on every platform.
    let content = || {
        let jobs = krate.path().join("src");
        std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                let _mode = crate::env_access::test_env::set_var("VESPERA_CACHE_VERIFY", "content");
                summary(&discover_cron_jobs(&[], Some(&jobs), Some(&jobs.join("lib.rs"))).unwrap())
            });
            run.join().unwrap()
        })
    };
    assert_eq!(content(), expect("1 * * * * *"));
    assert_eq!(content(), expect("1 * * * * *"), "and keeps verifying");
}
