//! Garbage collection of abandoned `vespera!` invocation tags.
//!
//! Every build file of a `vespera!` call is named by its invocation tag
//! (`<crate tag>-<16 hex>`, see `super::invocation`): the route cache
//! `routes-<tag>.cache` and the content-addressed sidecars
//! `openapi_pretty-<tag>-<hash>.json` / `vespera_spec-<tag>-<hash>.json` /
//! `vespera_gzip-<tag>-<hash>.bin` with
//! their `.selected` markers. Editing the macro's literal arguments gives the
//! call a new tag, and `prune_superseded` only ever prunes within one stem, so
//! the old tag's files stayed in `target/vespera` for good.
//!
//! Each crate tag keeps a small registry, `tags-<crate tag>.registry`, of the
//! invocation tags it expanded and the day (UTC days since the epoch) each was
//! last seen. An expansion rewrites it only when its own tag's day changes —
//! at most once a day — and then deletes the files of every tag of the
//! registry unseen for [`KEEP_DAYS`] days. Mtimes cannot say this: a live
//! cache is never rewritten on a hit.
//!
//! Safety: only tags this registry recorded are deleted, and only files whose
//! names are exactly that tag's (no other crate's or variant's files, nothing
//! the registry did not see created). The registry is per crate tag, which
//! includes the build variant (library, test harness, binary, profile,
//! features, rust-analyzer), and cargo's build-directory lock keeps two builds
//! of one variant from running at once; another `vespera!` of the same crate
//! expanded later in the same rustc process has a fresh day of its own unless
//! the whole crate went unbuilt for the grace period, and then it regenerates
//! its files before anything reads them. The registry is no `include_str!`
//! input, so rewriting it never makes cargo rebuild.

use crate::gather::Gather as _;
use std::fmt::Write as _;
use std::path::Path;

/// Days an invocation tag may go unseen before its files are deleted.
const KEEP_DAYS: u64 = 30;

/// Today as UTC days since the Unix epoch.
fn today() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400
}

/// Record that `tag` (of crate tag `crate_tag`) was expanded today, and delete
/// the files of the registry's tags unseen for [`KEEP_DAYS`] days.
/// Best-effort: a failure only leaves files behind.
pub(super) fn note_tag(vespera_dir: &Path, crate_tag: &str, tag: &str) {
    note_tag_on(vespera_dir, crate_tag, tag, today());
}

fn note_tag_on(vespera_dir: &Path, crate_tag: &str, tag: &str, today: u64) {
    let registry = vespera_dir.join(format!("tags-{crate_tag}.registry"));
    let text = std::fs::read_to_string(&registry).unwrap_or_default();
    let mut entries: Vec<(String, u64)> = text
        .lines()
        .filter_map(|line| {
            let (name, day) = line.split_once(' ')?;
            Some((name.to_owned(), day.parse().ok()?))
        })
        .filter(|(name, _)| is_tag_of(name, crate_tag))
        .into_list();
    if entries
        .iter()
        .any(|(name, day)| name == tag && *day == today)
    {
        return;
    }
    entries.retain(|(name, _)| name != tag);
    let (stale, mut kept): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(_, day)| today.saturating_sub(*day) > KEEP_DAYS);
    kept.push((tag.to_owned(), today));
    kept.sort();
    let text = kept.iter().fold(String::new(), |mut text, (name, day)| {
        let _ = writeln!(text, "{name} {day}");
        text
    });
    if std::fs::create_dir_all(vespera_dir).is_err()
        || super::sidecar_write::write_atomic(&registry, &text).is_err()
    {
        return;
    }
    if !stale.is_empty() {
        delete_tag_files(vespera_dir, &stale);
    }
}

/// Whether `name` is an invocation tag of `crate_tag`: `<crate tag>-<16 hex>`.
fn is_tag_of(name: &str, crate_tag: &str) -> bool {
    name.strip_prefix(crate_tag)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Delete every build file of the `stale` tags (one directory scan).
fn delete_tag_files(vespera_dir: &Path, stale: &[(String, u64)]) {
    let Ok(entries) = std::fs::read_dir(vespera_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if stale.iter().any(|(tag, _)| is_file_of(&name, tag)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether `name` is one of `tag`'s build files (or an interrupted write's
/// temp file of one).
fn is_file_of(name: &str, tag: &str) -> bool {
    let name = name
        .strip_prefix('.')
        .and_then(|rest| rest.rsplit_once(".tmp").map(|(file, _)| file))
        .and_then(|file| file.rsplit_once('.').map(|(file, _)| file))
        .unwrap_or(name);
    if name == format!("routes-{tag}.cache") || name == format!("routes-{tag}.verdicts") {
        return true;
    }
    ["openapi_pretty", "vespera_spec", "vespera_gzip"]
        .iter()
        .any(|kind| {
            name.strip_prefix(kind)
                .and_then(|rest| rest.strip_prefix('-'))
                .and_then(|rest| rest.strip_prefix(tag))
                .is_some_and(|rest| {
                    rest == ".selected"
                        || rest
                            .strip_prefix('-')
                            .and_then(super::sidecar_write::strip_sidecar_extension)
                            .is_some_and(|hash| {
                                hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                })
        })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const OLD: &str = "app-00000000000000aa";
    const NEW: &str = "app-00000000000000bb";

    fn files_of(tag: &str) -> Vec<String> {
        vec![
            format!("routes-{tag}.cache"),
            format!("routes-{tag}.verdicts"),
            format!("openapi_pretty-{tag}.selected"),
            format!("openapi_pretty-{tag}-0123456789abcdef.json"),
            format!("vespera_spec-{tag}.selected"),
            format!("vespera_spec-{tag}-0123456789abcdef.json"),
            format!("vespera_gzip-{tag}.selected"),
            format!("vespera_gzip-{tag}-0123456789abcdef.bin"),
            format!(".vespera_gzip-{tag}-0123456789abcdef.bin.12-3.tmp"),
            format!(".vespera_spec-{tag}-0123456789abcdef.json.12-3.tmp"),
            format!(".openapi_pretty-{tag}.selected.12-3.tmp"),
            // The exclusive temp name of today (`<pid>-<16 hex token>-<n>`), left by
            // a build that died between the write and the rename.
            format!(".routes-{tag}.cache.4242-0123456789abcdef-7.tmp"),
            format!(".routes-{tag}.verdicts.4242-0123456789abcdef-8.tmp"),
        ]
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_tag_unseen_for_the_grace_period_is_deleted_and_nothing_else() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        // Files of other crates / variants / kinds, never recorded here.
        let foreign = [
            "routes-app-x-00000000000000aa.cache",
            "routes-app.test-00000000000000aa.cache",
            "openapi_pretty-app-00000000000000aa-short.json",
            "export-routes-app-App-00000000000000aa.cache",
            "cron-app.cache",
            "routes-app-00000000000000cc.cache",
        ];
        for name in files_of(OLD)
            .iter()
            .chain(&files_of(NEW))
            .map(String::as_str)
            .chain(foreign)
        {
            fs::write(dir.join(name), "").unwrap();
        }
        note_tag_on(dir, "app", OLD, 100);
        // Seen again the same day: the registry is not rewritten.
        let registry = dir.join("tags-app.registry");
        fs::write(
            &registry,
            format!("{OLD} 100\nnot a line\nother-0000000000000000 1\n"),
        )
        .unwrap();
        note_tag_on(dir, "app", OLD, 100);
        assert!(
            fs::read_to_string(&registry)
                .unwrap()
                .contains("not a line")
        );
        // Within the grace period nothing is deleted.
        note_tag_on(dir, "app", NEW, 100 + KEEP_DAYS);
        assert!(dir.join(format!("routes-{OLD}.cache")).exists());
        // Past it, every file of the old tag goes; the rest stays.
        note_tag_on(dir, "app", NEW, 101 + KEEP_DAYS);
        let mut expected: Vec<String> = files_of(NEW)
            .into_iter()
            .chain(foreign.iter().map(|name| (*name).to_owned()))
            .chain(["tags-app.registry".to_owned()])
            .collect();
        expected.sort();
        assert_eq!(names(dir), expected);
        assert_eq!(
            fs::read_to_string(&registry).unwrap(),
            format!("{NEW} {}\n", 101 + KEEP_DAYS)
        );
    }

    #[test]
    fn unwritable_registry_or_directory_deletes_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let blocker = temp.path().join("blocker");
        fs::write(&blocker, "").unwrap();
        note_tag(&blocker.join("vespera"), "app", OLD);
        let dir = temp.path().join("vespera");
        fs::create_dir_all(dir.join("tags-app.registry")).unwrap();
        fs::write(dir.join(format!("routes-{OLD}.cache")), "").unwrap();
        note_tag_on(&dir, "app", NEW, 1000);
        assert!(dir.join(format!("routes-{OLD}.cache")).exists());
        delete_tag_files(&temp.path().join("absent"), &[(OLD.to_owned(), 0)]);
        assert!(!is_tag_of("app-short", "app"));
        assert!(!is_file_of(".x.tmp", OLD));
    }
}
