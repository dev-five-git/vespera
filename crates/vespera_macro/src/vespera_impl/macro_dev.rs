//! Which macro a build record was written by, beside its version.
//!
//! `CARGO_PKG_VERSION` changes once a release. A macro built from sources that
//! can change (this repository, a `path` or a git dependency on it) is told by
//! those sources as well: its own and those of `vespera_core`, whose types it
//! serializes, found through the macro crate's compile-time
//! `CARGO_MANIFEST_DIR`. A *packaged* macro (crates.io, vendored: it carries
//! the `Cargo.toml.orig` that `cargo package` adds) is immutable per version:
//! one `stat`, and both values are `0`.
//!
//! - [`fingerprint`] is made of the metadata of the sources. Every record's key
//!   holds it, so every expansion asks for it.
//! - [`content_hash`] is made of their bytes. A cache header keeps it and
//!   compares it when the fingerprint differs: a checkout or a CI cache restore
//!   resets every mtime, and unchanged sources must stay a hit.
//!
//! What only a test build of the two crates compiles is no source of the macro
//! ([`is_for_tests`]). Neither value depends on the order the files are found
//! in, so nothing is sorted: comparing the paths cost more than the walk.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::file_utils::metadata_fingerprint;
use crate::trust::{HASH_SEED, hash_bytes, hash_word};

/// One source file of the macro.
struct Source {
    /// Its path below the source directories, `/` between the names: a checkout
    /// elsewhere has the same one.
    name: String,
    path: PathBuf,
    /// Of its mtime and length. The change time is left out on purpose: an
    /// identical restore (a CI cache of a git checkout) changes it.
    fingerprint: u64,
}

/// Whether what is named so holds test modules only, or the snapshots they
/// compare with (what the workspace manifest keeps out of the packages). Every
/// `mod` item of such a file is `#[cfg(test)]`, so no edit of it changes what
/// the macro does.
fn is_for_tests(name: &str) -> bool {
    let stem = name.strip_suffix(".rs").unwrap_or(name);
    stem == "tests"
        || stem == "snapshots"
        || stem.starts_with("tests_")
        || stem.ends_with("_tests")
        || stem.contains("_tests_")
}

/// Add the source files below `dir` to `sources`, their names after `prefix`.
/// `links` are the targets of the linked directories `dir` is reached through.
fn collect(dir: &Path, prefix: &str, links: &mut Vec<PathBuf>, sources: &mut Vec<Source>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_for_tests(&name) {
            continue;
        }
        let path = entry.path();
        // The metadata of a link says nothing about the file it leads to.
        let linked = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        let meta = if linked {
            std::fs::metadata(&path)
        } else {
            entry.metadata()
        };
        let Ok(meta) = meta else { continue };
        let name = format!("{prefix}{name}");
        if meta.is_dir() {
            // Only a link can lead back to a directory being walked.
            let target = linked.then(|| std::fs::canonicalize(&path).unwrap_or_default());
            if target.as_ref().is_some_and(|target| links.contains(target)) {
                continue;
            }
            links.extend(target);
            collect(&path, &format!("{name}/"), links, sources);
            if linked {
                links.pop();
            }
        } else if name.ends_with(".rs") {
            sources.push(Source {
                name,
                fingerprint: metadata_fingerprint(&meta),
                path,
            });
        }
    }
}

/// The sources of the macro crate at `macro_dir`; none for a packaged one.
fn sources_of(macro_dir: &Path) -> Vec<Source> {
    let mut sources = Vec::new();
    if !macro_dir.join("Cargo.toml.orig").exists() {
        let links = &mut Vec::new();
        collect(&macro_dir.join("src"), "macro/", links, &mut sources);
        let core = macro_dir.join("..").join("vespera_core").join("src");
        collect(&core, "core/", links, &mut sources);
    }
    sources
}

/// One value for `sources`, each with what `value` says of it: a sum, whatever
/// their order. `0` for none, and for none only.
fn digest(sources: &[Source], value: impl Fn(&Source) -> u64) -> u64 {
    let one = |source: &Source| {
        let name = hash_bytes(HASH_SEED, source.name.as_bytes());
        hash_word(name, value(source))
    };
    let sum = sources
        .iter()
        .fold(0, |sum: u64, source| sum.wrapping_add(one(source)));
    sum.max(u64::from(!sources.is_empty()))
}

/// The digest of the sources' bytes. An unreadable file counts as `0`.
fn content_of(sources: &[Source]) -> u64 {
    digest(sources, |source| {
        crate::trust::file_content_hash(&source.path).unwrap_or_default()
    })
}

/// The sources of the running macro and the digest of their metadata, taken
/// once per process: an edit does not change the library that is loaded.
fn running() -> &'static (Vec<Source>, u64) {
    static RUNNING: OnceLock<(Vec<Source>, u64)> = OnceLock::new();
    RUNNING.get_or_init(|| {
        let sources = sources_of(Path::new(env!("CARGO_MANIFEST_DIR")));
        let fingerprint = digest(&sources, |source| source.fingerprint);
        (sources, fingerprint)
    })
}

/// The metadata fingerprint of the running macro's sources (see the module
/// docs).
pub(super) fn fingerprint() -> u64 {
    running().1
}

/// The content hash of the running macro's sources (see the module docs), asked
/// for when a header is written or its fingerprint differs.
///
/// It reads every source file (megabytes), so it is recorded beside the build
/// caches under the fingerprint it was taken for ([`recorded`]): of all rustc
/// processes that find these sources, one reads them.
pub(super) fn content_hash() -> u64 {
    static MEMO: OnceLock<u64> = OnceLock::new();
    *MEMO.get_or_init(|| {
        let (sources, fingerprint) = running();
        let record = super::cache::merge_spec_dir().map(|dir| dir.join("macro-dev.hash"));
        recorded(record.as_deref(), *fingerprint, || content_of(sources))
    })
}

/// The content hash `compute` gives for the sources whose fingerprint is
/// `fingerprint`: the one `record` (`<fingerprint> <hash>`, hex) holds for that
/// fingerprint, else computed and recorded there (best-effort). A packaged
/// macro (`fingerprint` 0) has neither. The record says nothing the
/// fingerprint does not already vouch for: a header of the same fingerprint is
/// fresh without its content being asked.
fn recorded(record: Option<&Path>, fingerprint: u64, compute: impl FnOnce() -> u64) -> u64 {
    if fingerprint == 0 {
        return compute();
    }
    let parse = |text: &str| {
        let (recorded, hash) = text.trim().split_once(' ')?;
        (u64::from_str_radix(recorded, 16).ok()? == fingerprint)
            .then(|| u64::from_str_radix(hash, 16).ok())
            .flatten()
    };
    let recorded = record
        .and_then(|record| std::fs::read_to_string(record).ok())
        .and_then(|text| parse(&text));
    recorded.unwrap_or_else(|| {
        let hash = compute();
        if let Some(record) = record {
            let _ = record.parent().map(std::fs::create_dir_all);
            let _ = super::sidecar_write::replace_record(
                record,
                format!("{fingerprint:016x} {hash:016x}\n"),
            );
        }
        hash
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::trust::test_support::backdate;

    /// The fingerprint and the content hash of the macro crate at `macro_dir`.
    fn both(macro_dir: &Path) -> (u64, u64) {
        let sources = sources_of(macro_dir);
        (
            digest(&sources, |source| source.fingerprint),
            content_of(&sources),
        )
    }

    /// A macro crate with one source file, and `vespera_core` beside it.
    fn crates() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::TempDir::new().unwrap();
        for file in ["vespera_macro/src/lib.rs", "vespera_core/src/openapi.rs"] {
            write(&temp.path().join(file), "pub fn first() {}");
        }
        let macro_dir = temp.path().join("vespera_macro");
        (temp, macro_dir)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        backdate(path);
    }

    /// Every edit of a source of either crate, a new file and one that moved
    /// move both values.
    #[rstest::rstest]
    #[case::macro_source("vespera_macro/src/lib.rs", "pub fn other() { }")]
    #[case::core_source("vespera_core/src/openapi.rs", "pub fn other() { }")]
    #[case::nested("vespera_macro/src/parser/test_scope.rs", "")]
    #[case::not_the_other_crates("vespera_core/src/lib.rs", "pub fn first() {}")]
    fn every_source_counts(#[case] file: &str, #[case] text: &str) {
        let (temp, macro_dir) = crates();
        let before = both(&macro_dir);
        write(&temp.path().join(file), text);
        let after = both(&macro_dir);
        assert_ne!(before.0, after.0);
        assert_ne!(before.1, after.1);
    }

    /// Two files that trade their contents, and one under another name.
    #[test]
    fn a_content_belongs_to_its_name() {
        let (temp, macro_dir) = crates();
        let src = temp.path().join("vespera_macro/src");
        write(&src.join("a.rs"), "one");
        write(&src.join("b.rs"), "two");
        let before = both(&macro_dir).1;
        write(&src.join("a.rs"), "two");
        write(&src.join("b.rs"), "one");
        let swapped = both(&macro_dir).1;
        assert_ne!(before, swapped);
        fs::rename(src.join("b.rs"), src.join("c.rs")).unwrap();
        assert_ne!(both(&macro_dir).1, swapped);
    }

    /// Test modules, snapshots and other files are no source of the macro.
    #[test]
    fn what_only_a_test_build_compiles_is_left_out() {
        let (temp, macro_dir) = crates();
        let before = both(&macro_dir);
        let src = temp.path().join("vespera_macro/src");
        for file in [
            "tests.rs",
            "a/tests_more.rs",
            "a/input_tests.rs",
            "a/tests/deep.rs",
            "snapshots/a.rs",
            "AGENTS.md",
        ] {
            write(&src.join(file), "changed");
        }
        assert_eq!(both(&macro_dir), before);
    }

    /// What [`is_for_tests`] leaves out is compiled by a test build only: no
    /// module of a file it keeps declares one without `#[cfg(test)]`, and none
    /// includes one. Read as lines, one attribute each, the way rustfmt sets
    /// them.
    #[test]
    fn a_left_out_file_is_behind_cfg_test() {
        let mut declared = 0;
        for source in &running().0 {
            let text = fs::read_to_string(&source.path).unwrap();
            let lines: Vec<&str> = text.lines().map(str::trim).collect();
            for (index, line) in lines.iter().enumerate() {
                let Some((before, name)) = line.strip_suffix(';').and_then(|l| l.rsplit_once(' '))
                else {
                    continue;
                };
                if !(before == "mod" || before.starts_with("pub") && before.ends_with(" mod")) {
                    continue;
                }
                let attributes: Vec<&str> = lines[..index]
                    .iter()
                    .rev()
                    .take_while(|line| line.starts_with('#') || line.starts_with("//"))
                    .copied()
                    .collect();
                let left_out = attributes
                    .iter()
                    .filter_map(|line| line.strip_prefix("#[path = \"")?.strip_suffix("\"]"))
                    .flat_map(|path| path.split('/'))
                    .chain([name])
                    .any(is_for_tests);
                if left_out {
                    declared += 1;
                    let gated = attributes.iter().any(|line| {
                        line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test,")
                    });
                    assert!(gated, "{}: {line}", source.name);
                }
            }
        }
        assert!(declared > 100, "{declared} test modules found");
    }

    /// The content hash follows the bytes, not the mtime, and is the same in
    /// another place.
    #[test]
    fn the_content_hash_follows_the_bytes_alone() {
        let (temp, macro_dir) = crates();
        let before = both(&macro_dir);
        let file = temp.path().join("vespera_macro/src/lib.rs");
        crate::trust::test_support::make_racy(&file);
        let touched = both(&macro_dir);
        assert_ne!(touched.0, before.0);
        assert_eq!(touched.1, before.1);
        let (_elsewhere, macro_dir) = crates();
        assert_eq!(both(&macro_dir).1, before.1);
    }

    /// An edit that restores the mtime (`cp -p`, a checkout that keeps
    /// timestamps) shows by its length; the same bytes under the same mtime are
    /// the same source.
    #[test]
    fn a_restored_mtime_hides_no_other_length() {
        let (temp, macro_dir) = crates();
        let file = temp.path().join("vespera_macro/src/lib.rs");
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        let before = both(&macro_dir);
        for (text, same) in [
            ("pub fn first() {} // more", false),
            ("pub fn first() {}", true),
        ] {
            fs::write(&file, text).unwrap();
            crate::trust::test_support::set_mtime(&file, modified);
            assert_eq!(both(&macro_dir).0 == before.0, same, "{text}");
        }
    }

    /// A packaged macro has neither value, and neither has one whose sources
    /// are not where they were compiled.
    #[test]
    fn a_packaged_macro_has_no_sources() {
        let (_temp, macro_dir) = crates();
        assert!(!sources_of(&macro_dir).is_empty());
        fs::write(macro_dir.join("Cargo.toml.orig"), "[package]\n").unwrap();
        assert_eq!(both(&macro_dir), (0, 0));
        let nowhere = tempfile::TempDir::new().unwrap();
        assert_eq!(both(&nowhere.path().join("vespera_macro")), (0, 0));
    }

    /// Both crates of this repository are found, and the values of the process
    /// are those of its own sources, whichever way they were obtained.
    #[test]
    fn the_running_macro_is_its_own_sources() {
        for crate_prefix in ["macro/lib.rs", "core/lib.rs"] {
            assert!(running().0.iter().any(|source| source.name == crate_prefix));
        }
        let expected = both(Path::new(env!("CARGO_MANIFEST_DIR")));
        assert_eq!((fingerprint(), content_hash()), expected);
    }

    /// A linked file counts as the file it leads to, a dangling link not at
    /// all, and a link back into its own directory ends the walk.
    #[cfg(unix)]
    #[test]
    fn links_are_followed_once() {
        use std::os::unix::fs::symlink;
        let (temp, macro_dir) = crates();
        let src = temp.path().join("vespera_macro/src");
        let elsewhere = temp.path().join("elsewhere");
        write(&elsewhere.join("linked.rs"), "one");
        symlink(elsewhere.join("linked.rs"), src.join("linked.rs")).unwrap();
        symlink(temp.path().join("gone.rs"), src.join("dangling.rs")).unwrap();
        symlink(&elsewhere, src.join("folder")).unwrap();
        symlink(&src, src.join("again")).unwrap();
        let names = |sources: Vec<Source>| {
            let mut names: Vec<String> = sources.into_iter().map(|source| source.name).collect();
            names.sort_unstable();
            names
        };
        assert_eq!(
            names(sources_of(&macro_dir)),
            [
                "core/openapi.rs",
                "macro/again/folder/linked.rs",
                "macro/again/lib.rs",
                "macro/again/linked.rs",
                "macro/folder/linked.rs",
                "macro/lib.rs",
                "macro/linked.rs",
            ]
        );
        let before = both(&macro_dir);
        write(&elsewhere.join("linked.rs"), "other");
        let after = both(&macro_dir);
        assert_ne!(before.0, after.0);
        assert_ne!(before.1, after.1);
    }

    /// The hash is computed once per metadata fingerprint and read back after
    /// that; another fingerprint (edited sources, a checkout) computes its own,
    /// a packaged macro and a missing or unreadable record compute without one.
    #[test]
    fn the_content_hash_is_recorded_per_fingerprint() {
        let temp = tempfile::TempDir::new().unwrap();
        let record = temp.path().join("vespera").join("macro-dev.hash");
        let ask =
            |fingerprint: u64, computed: u64| recorded(Some(&record), fingerprint, || computed);

        assert_eq!(ask(7, 41), 41, "computed, then recorded");
        assert_eq!(fs::read_to_string(&record).unwrap().trim().len(), 33);
        assert_eq!(recorded(Some(&record), 7, || panic!("recorded")), 41);

        assert_eq!(ask(8, 42), 42, "another fingerprint is another content");
        assert_eq!(ask(7, 43), 43, "one fingerprint is recorded at a time");

        // A packaged macro has no fingerprint: nothing is read or recorded.
        let before = fs::read_to_string(&record).unwrap();
        assert_eq!(ask(0, 0), 0);
        assert_eq!(fs::read_to_string(&record).unwrap(), before);

        for corrupt in [
            "",
            "not a record",
            "0000000000000007 zz",
            "zz 0000000000000001",
        ] {
            fs::write(&record, corrupt).unwrap();
            assert_eq!(ask(7, 5), 5, "{corrupt:?}");
            assert_eq!(ask(7, 6), 5, "rewritten");
        }
        assert_eq!(recorded(None, 7, || 9), 9, "no build directory");
    }
}
