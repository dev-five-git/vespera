//! Cargo binary roots under `src/bin/` (and `src/main.rs` beside no library)
//! in the crate-wide alias scan (sidecar of `result_alias`; `use super::*`
//! semantics not needed).

use crate::gather::Gather as _;
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::collector::test_scope::TestScope;

use crate::cargo_bins::{is_built_bin_entry, manifest_bin_path, same_path};
use crate::schema_macro::file_cache;

/// The `.rs` files of the crate under `src_dir` that belong to the library or
/// the binary being built: [`file_cache::list_rs_files`] minus every other
/// binary root ([`is_other_binary_root`]). Every crate-wide lookup (the
/// definition scan, the module and glob checks) reads this one list, so a
/// binary's items never resolve a library path.
pub(super) fn own_source_files(src_dir: &Path) -> Vec<PathBuf> {
    file_cache::list_rs_files(src_dir)
        .iter()
        .filter(|path| !is_other_binary_root(path, src_dir))
        .cloned()
        .collect()
}

/// One of [`own_source_files`] as the crate-wide lookups read it: the module it
/// declares (`super::file_module`) and whether it joins the crate only in
/// `cfg(test)` builds (`TestScope::file_test_only`, such a file never defines
/// an alias or a struct a handler can name).
pub(super) struct SourceFile {
    pub(super) path: PathBuf,
    pub(super) module: Option<String>,
    pub(super) test_only: bool,
}

/// The [`SourceFile`]s of `src_dir`, memoised across invocations while every
/// file and listing they were read from is unchanged (`file_cache::Tracked`,
/// revalidated once per epoch and replayed into an enclosing tracked
/// computation on every hit) and keyed by the [`BuildIdentity`]: each module /
/// glob / nominal check walked every file and re-derived all three facts.
pub(super) fn lookup_files(src_dir: &Path) -> Rc<[SourceFile]> {
    type Memo = HashMap<(PathBuf, BuildIdentity), file_cache::Tracked<Rc<[SourceFile]>>>;
    thread_local! {
        static MEMO: RefCell<Memo> = RefCell::new(Memo::new());
    }
    let key = (src_dir.to_path_buf(), build_identity());
    let hit = MEMO.with(|memo| {
        memo.borrow_mut()
            .get_mut(&key)
            .and_then(file_cache::Tracked::get)
    });
    if let Some(hit) = hit {
        return hit;
    }
    let entry = file_cache::Tracked::compute(|| {
        let mut test_scope = TestScope::new(Some(src_dir));
        own_source_files(src_dir)
            .into_iter()
            .map(|path| SourceFile {
                module: super::file_module(&path, src_dir),
                test_only: test_scope.file_test_only(&path),
                path,
            })
            .collect()
    });
    let found = Rc::clone(entry.peek());
    MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        // One entry per (crate, build): a long-lived proc-macro server building
        // many crates or binaries starts the memo over instead of growing it
        // without bound. A dropped entry is recomputed on its next ask.
        if memo.len() >= MAX_LOOKUP_MEMO_ENTRIES {
            memo.clear();
        }
        memo.insert(key, entry);
    });
    found
}

/// How many (source directory, build identity) scans [`lookup_files`] keeps.
const MAX_LOOKUP_MEMO_ENTRIES: usize = 16;

/// A file that is a Cargo binary root is a crate of its own, not a module of
/// the library: it is one only when it is the binary being built
/// (`CARGO_BIN_NAME`) or the crate root declares `mod bin;`.
///
/// The built binary's root is the file its `[[bin]]` table declares (`path`
/// in `Cargo.toml`, read by [`crate::cargo_bins`], also when the table's name
/// differs from the file stem: R91-PARSER1-M1). Without such a table the
/// file-name convention applies: every file under `src/bin/` belongs to the
/// binary named by its first component after `bin` (`bin/x.rs` -> `x`,
/// `bin/tool/report.rs` -> `tool`), and the package's own `src/main.rs` is the
/// binary named after the package. That `main.rs` is a root beside a
/// `src/lib.rs` (a second root would join the library's `crate::` lookup), and
/// without one a root only in a build of the package's own binary (R90-PARSER1-L1).
/// `mod bin;` loads `src/bin.rs` or `src/bin/mod.rs`, never `src/main.rs`, so
/// it does not make `main.rs` part of the library.
///
/// The other way round: in a binary build (`CARGO_BIN_NAME` set) `src/lib.rs`
/// is the library crate's root, not a file of the binary, so it is excluded
/// (R89-P1-L1). A library build keeps it.
pub(super) fn is_other_binary_root(path: &Path, src_dir: &Path) -> bool {
    let names = relative_parts(path, src_dir);
    let built = crate::env_access::var("CARGO_BIN_NAME").ok();
    match names.as_slice() {
        ["lib.rs"] => built.is_some(),
        // Beside a library the package's main.rs is a root of its own; in a
        // binary build it is another binary's root unless it is the one built.
        ["main.rs"] => built.as_deref().map_or_else(
            || file_cache::is_file(&src_dir.join("lib.rs")),
            |bin| !is_built_main(src_dir, path, bin),
        ),
        ["bin", file] => !is_built_entry(src_dir, path, file) && !root_declares_bin(src_dir),
        ["bin", dir, ..] => !is_built_entry(src_dir, path, dir) && !root_declares_bin(src_dir),
        _ => false,
    }
}

/// Whether `file` is the root of the binary being built (`CARGO_BIN_NAME`):
/// the file its `[[bin]]` table declares, else `src/bin/<name>.rs` or
/// `src/bin/<name>/main.rs`. That file is the crate root of the binary, so
/// `crate::` names its items (see `file_module`).
pub(super) fn is_own_binary_root(file: &Path, src_dir: &Path) -> bool {
    let Some(built) = crate::env_access::var("CARGO_BIN_NAME").ok() else {
        return false;
    };
    declared_path(src_dir, &built).map_or_else(
        || is_convention_bin_root(file, src_dir, &built),
        |declared| same_path(&declared, file),
    )
}

/// The file-name convention of [`is_own_binary_root`] for a binary without a
/// `[[bin]]` `path`: `src/bin/<built>.rs` or `src/bin/<built>/main.rs`.
fn is_convention_bin_root(file: &Path, src_dir: &Path, built: &str) -> bool {
    match relative_parts(file, src_dir).as_slice() {
        ["bin", file] => Path::new(file).file_stem().and_then(|stem| stem.to_str()) == Some(built),
        ["bin", dir, "main.rs"] => *dir == built,
        _ => false,
    }
}

/// Whether the `src/bin/` entry `entry` (the name of `file` or of its
/// directory) is the binary being built, by its `[[bin]]` table or else by the
/// file-name convention (see [`crate::cargo_bins::is_built_bin_entry`]).
fn is_built_entry(src_dir: &Path, file: &Path, entry: &str) -> bool {
    src_dir
        .parent()
        .is_some_and(|manifest| is_built_bin_entry(manifest, file, entry))
}

/// Whether `main` (`src/main.rs`) is the binary being built `bin`: the file its
/// `[[bin]]` table declares, else the package's own binary (`CARGO_PKG_NAME`).
fn is_built_main(src_dir: &Path, main: &Path, bin: &str) -> bool {
    declared_path(src_dir, bin).map_or_else(
        || crate::env_access::var("CARGO_PKG_NAME").ok().as_deref() == Some(bin),
        |declared| same_path(&declared, main),
    )
}

/// The file the `[[bin]]` table named `bin` declares, below the manifest
/// directory of `src_dir` (`<manifest>/src`); `None` without such a table.
fn declared_path(src_dir: &Path, bin: &str) -> Option<PathBuf> {
    src_dir
        .parent()
        .and_then(|manifest| manifest_bin_path(manifest, bin).map(|path| manifest.join(path)))
}

/// The components of `path` below `src_dir` (empty when it is not under it).
fn relative_parts<'a>(path: &'a Path, src_dir: &Path) -> Vec<&'a str> {
    path.strip_prefix(src_dir).map_or_else(
        |_| Vec::new(),
        |rest| rest.iter().filter_map(|part| part.to_str()).into_list(),
    )
}

/// Whether the crate root (`lib.rs`, else `main.rs`) of `src_dir` declares a
/// top-level `mod bin;`. Asked once per source file of the scan, so the root
/// is parsed once per content version (`file_cache::derived`), not per file.
fn root_declares_bin(src_dir: &Path) -> bool {
    struct DeclaresBin(bool);
    ["lib.rs", "main.rs"]
        .iter()
        .map(|name| src_dir.join(name))
        .find(|root| file_cache::is_file(root))
        .and_then(|root| {
            file_cache::derived(&root, |content| {
                DeclaresBin(syn::parse_file(content).is_ok_and(|file| {
                    file.items
                        .iter()
                        .any(|item| matches!(item, syn::Item::Mod(module) if module.ident == "bin"))
                }))
            })
        })
        .is_some_and(|declares| declares.0)
}

/// The build identity the crate-wide scan depends on (`CARGO_BIN_NAME` picks
/// the binary's roots, `CARGO_PKG_NAME` its own `main.rs`): the scan memo is
/// keyed by it, so one process serving two builds never mixes their roots.
pub(super) type BuildIdentity = (Option<String>, Option<String>);

/// The current [`BuildIdentity`] (read through [`crate::env_access`]).
pub(super) fn build_identity() -> BuildIdentity {
    (
        crate::env_access::var("CARGO_BIN_NAME").ok(),
        crate::env_access::var("CARGO_PKG_NAME").ok(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The crate root's `mod bin;` is read from its parsed content, and asking
    /// again for the unchanged root parses nothing (`derived` keeps the answer).
    #[test]
    fn root_declares_bin_parses_the_root_once_per_content() {
        let temp = tempfile::TempDir::new().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "pub mod routes;\nmod bin;\n").unwrap();
        file_cache::bump_epoch();
        assert!(root_declares_bin(&src));
        let computes = file_cache::derived_computes();
        assert!(root_declares_bin(&src));
        assert_eq!(file_cache::derived_computes(), computes);
        std::fs::write(src.join("lib.rs"), "pub mod routes;\n").unwrap();
        file_cache::bump_epoch();
        assert!(!root_declares_bin(&src));
    }

    /// Past [`MAX_LOOKUP_MEMO_ENTRIES`] builds the memo starts over: every
    /// build still reads its own list, and a build whose entry was dropped is
    /// recomputed to the same answer.
    #[test]
    fn lookup_memo_starts_over_past_its_cap() {
        let temp = tempfile::TempDir::new().unwrap();
        let src = temp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("routes.rs"), "pub fn list() {}\n").unwrap();
        let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "memo_cap");
        let names_of = |files: &[SourceFile]| {
            files
                .iter()
                .map(|file| {
                    file.path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
        };
        // One build more than the memo holds: the last insert starts it over.
        for round in 0..=MAX_LOOKUP_MEMO_ENTRIES {
            let _bin = crate::env_access::test_env::set_var(
                "CARGO_BIN_NAME",
                format!("memo_cap_bin{round}"),
            );
            file_cache::bump_epoch();
            assert_eq!(
                names_of(&lookup_files(&src)),
                ["routes.rs"],
                "round {round}"
            );
        }
        // The first build's entry was dropped with the rest: asking again
        // recomputes it, and the answer is unchanged.
        let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "memo_cap_bin0");
        file_cache::bump_epoch();
        assert_eq!(names_of(&lookup_files(&src)), ["routes.rs"]);
    }
}
