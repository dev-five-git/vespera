//! Where the crate being compiled keeps its modules.
//!
//! `crate::` paths resolve from the crate root of the target being compiled,
//! which is not always `src/lib.rs`: an integration test's root is
//! `tests/<name>.rs` (so `tests/common/mod.rs` is `crate::common`), an
//! example's `examples/<name>.rs`, a bench's `benches/<name>.rs`, an extra
//! binary's `src/bin/<name>.rs`. The layout is derived from the macro
//! call-site file relative to `CARGO_MANIFEST_DIR` (never from an ancestor
//! directory that happens to be named `src`), with `CARGO_CRATE_NAME` /
//! `CARGO_BIN_NAME` picking the root of a multi-file target.

use std::path::{Path, PathBuf};

use super::file_cache;

/// The module directory of the crate root and its root file candidates.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CrateLayout {
    /// Directory the crate root's child modules live in (`src`, `tests`,
    /// `examples/tool`, ...).
    pub module_dir: PathBuf,
    /// Crate root file candidates, most likely first.
    pub roots: Vec<PathBuf>,
}

impl CrateLayout {
    /// Whether `file` belongs to the crate (a root or below the module
    /// directory).
    pub fn contains(&self, file: &Path) -> bool {
        self.roots.iter().any(|root| same_path(root, file))
            || relative_to(file, &self.module_dir).is_some()
    }

    /// The absolute module path (`["crate", ..]`) of the source `file`:
    /// a crate root is `crate`; a file the module tree loads through a
    /// `#[path = ".."]` declaration is the module declaring it
    /// ([`super::module_scope::declared_module_of`]); any other file is
    /// named by its path below [`Self::module_dir`] (`a/b.rs` / `a/b/mod.rs`
    /// -> `crate::a::b`). A file outside the module directory the tree does
    /// not load maps to `crate`.
    pub fn module_path_of(&self, file: &Path) -> Vec<String> {
        if self.roots.iter().any(|root| same_path(root, file)) {
            return vec!["crate".to_string()];
        }
        let disk = self.disk_module_path_of(file);
        super::module_scope::declared_module_of(self, file, &disk).unwrap_or(disk)
    }

    /// [`Self::module_path_of`] from the file's place on disk alone.
    fn disk_module_path_of(&self, file: &Path) -> Vec<String> {
        let mut segments = vec!["crate".to_string()];
        let Some(relative) = relative_to(file, &self.module_dir) else {
            return segments;
        };
        let names: Vec<&str> = relative.split('/').filter(|s| !s.is_empty()).collect();
        // The default crate roots and every `src/bin/` binary, when the
        // layout is the crate's `src`. A `bin/` directory of a test,
        // example or bench target is ordinary module code (`tests/bin/mod.rs`
        // is `crate::bin`), so the rule only applies to `src`.
        // Only a test, example or bench target directory (or one below it)
        // is excluded: the crate's `src` and a plain layout dir keep the rule.
        // The parent counts only for a target's sub-layout (`tests/multi-part`):
        // a library's `src` lives in the manifest directory, whose own name
        // (a crate checked out as `tests/`) says nothing about the target.
        let in_target = |dir: Option<&std::ffi::OsStr>| {
            dir.is_some_and(|name| matches!(name.to_str(), Some("tests" | "examples" | "benches")))
        };
        let library_src = self.module_dir.file_name() == Some(std::ffi::OsStr::new("src"));
        let root_rules = !in_target(self.module_dir.file_name())
            && (library_src || !in_target(self.module_dir.parent().and_then(Path::file_name)));
        // A `src/bin/` file is a binary's root only in the build of that binary
        // (`CARGO_BIN_NAME`): in a library it is a module when `mod bin;`
        // declares it, so its module path is `crate::bin::..` (R27-SM1-L3).
        let bin_target = crate_var("CARGO_BIN_NAME");
        let is_bin = |target: &str| bin_target.as_deref() == Some(target);
        let is_root = root_rules
            && match names.as_slice() {
                // `src/main.rs` is a root unless the library declares it as a
                // module (`pub mod main;`) and no binary is being built.
                [file] => {
                    *file == "lib.rs"
                        || (*file == "main.rs"
                            && (bin_target.is_some()
                                || !lib_declares_mod(&self.module_dir.join("lib.rs"), "main")))
                }
                [bin, file] => {
                    let path = Path::new(file);
                    *bin == "bin"
                        && path.extension().is_some_and(|ext| ext == "rs")
                        && path
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .is_some_and(is_bin)
                }
                [bin, dir, file] => *bin == "bin" && *file == "main.rs" && is_bin(dir),
                _ => false,
            };
        if is_root {
            return segments;
        }
        for name in names {
            match name.strip_suffix(".rs") {
                Some("mod") => {}
                Some(stem) => segments.push(stem.to_string()),
                None => segments.push(name.to_string()),
            }
        }
        segments
    }
}

/// The layout of the crate the current macro invocation compiles.
///
/// Memoised per macro invocation (one `schema_type!` asks ~100 times; each
/// computation reads the current directory and probes target roots): the
/// memo is keyed by the epoch and by every input of [`layout_for`].
pub fn crate_layout() -> Option<CrateLayout> {
    type Key = (u64, String, Option<PathBuf>, Option<String>, Option<String>);
    thread_local! {
        static MEMO: std::cell::RefCell<Option<(Key, CrateLayout)>> =
            const { std::cell::RefCell::new(None) };
    }
    let manifest_dir = file_cache::get_manifest_dir()?;
    let call_site = proc_macro2::Span::call_site().local_file();
    let key: Key = (
        file_cache::current_epoch(),
        manifest_dir,
        call_site,
        crate_var("CARGO_BIN_NAME"),
        crate_var("CARGO_CRATE_NAME"),
    );
    let hit = MEMO.with(|memo| {
        memo.borrow()
            .as_ref()
            .filter(|(memo_key, _)| *memo_key == key)
            .map(|(_, layout)| layout.clone())
    });
    if let Some(layout) = hit {
        return Some(layout);
    }
    let layout = layout_for(Path::new(&key.1), key.2.as_deref());
    MEMO.with(|memo| *memo.borrow_mut() = Some((key, layout.clone())));
    Some(layout)
}

/// The layout for a crate in `manifest_dir` whose macro call site is
/// `call_site` (`None`: the library / main binary layout).
///
/// Limit (R32-SM1-L3): a custom target root is only recognised from the
/// compiler's positional `.rs` input ([`compiler_root_layout`]). Outside a
/// rustc run (or when that input is not among the compiler arguments), a
/// custom `[[bin]]` / `[[test]]` / `[[example]]` file under `src/` is taken
/// as a module of the library `src/lib.rs`. The exception is a binary's
/// `src/bin/` file that its `[[bin]]` table names (R87-SMB1-L1), see
/// [`is_built_bin_entry`].
pub fn layout_for(manifest_dir: &Path, call_site: Option<&Path>) -> CrateLayout {
    let src = manifest_dir.join("src");
    let relative = call_site.and_then(|file| relative_to(file, manifest_dir));
    let parts: Vec<&str> = relative
        .as_deref()
        .map(|relative| relative.split('/').collect())
        .unwrap_or_default();
    let target = match parts.as_slice() {
        [kind @ ("tests" | "examples" | "benches"), entry, ..] => Some((
            manifest_dir.join(kind),
            crate_var("CARGO_CRATE_NAME"),
            *entry,
        )),
        // Only the binary being built (`CARGO_BIN_NAME`) roots its `src/bin/`
        // entry: a library's, or another binary's, is a module of the crate root
        // (R86-SMB1-L1).
        ["src", "bin", entry, ..]
            if call_site.is_some_and(|file| is_built_bin_entry(manifest_dir, file, entry)) =>
        {
            Some((src.join("bin"), crate_var("CARGO_BIN_NAME"), *entry))
        }
        _ => None,
    };
    // The root named after the target (`<dir>/<name>.rs`) comes first.
    if let Some((dir, target_name, _)) = &target
        && let Some(root) = named_target_root(dir, target_name.as_deref())
    {
        return rooted_at(dir, root);
    }
    // A custom `[[test]]` / `[[bench]]` / `[[example]]` / `[[bin]]` `path` outside
    // the default directories (R28-SM1-L1) is rooted at the file rustc compiles.
    // Under `src/` (R32-SM1-L3) the same holds unless that file is the library
    // or main root, which the library layout below already covers. A call site
    // under a target directory with no named root (a helper of a custom
    // `[[test]] name = "integration" path = "tests/main.rs"`, R41-SM1-1) is
    // rooted at the compiler's root too, not at the library.
    if let Some(call_site) = call_site
        && let Some(layout) = compiler_root_layout(call_site)
        && (relative_to(call_site, &src).is_none() || !is_default_src_root(&layout.roots, &src))
    {
        return layout;
    }
    // Only without rustc's root (outside a rustc run) is the call site's own
    // entry file taken as the root: a flat helper such as `tests/common.rs`
    // of a custom target is no root, and rustc's root comes first (R56-SMB1-L1).
    if let Some((dir, _, entry)) = &target
        && let Some(root) = entry_target_root(dir, entry)
    {
        return rooted_at(dir, root);
    }
    let (lib, main) = (src.join("lib.rs"), src.join("main.rs"));
    let roots = if crate::env_access::var("CARGO_BIN_NAME").is_ok() {
        vec![main, lib]
    } else if lib_declares_mod(&lib, "main") {
        vec![lib]
    } else {
        vec![lib, main]
    };
    CrateLayout {
        module_dir: src,
        roots,
    }
}

/// The layout rooted at the crate root rustc compiles (its positional `.rs`
/// input), when that root's directory holds the call site: the same rule
/// `vespera_impl::cron_discovery` uses for `vespera!` call sites.
fn compiler_root_layout(call_site: &Path) -> Option<CrateLayout> {
    let root = crate::env_access::compiler_args()
        .iter()
        .map(PathBuf::from)
        .find(|arg| arg.extension().is_some_and(|ext| ext == "rs") && arg.is_file())?;
    let module_dir = root.parent()?.to_path_buf();
    relative_to(call_site, &module_dir)?;
    Some(CrateLayout {
        module_dir,
        roots: vec![root],
    })
}

/// Whether `roots` is the library's or main binary's root (`src/lib.rs`,
/// `src/main.rs`).
fn is_default_src_root(roots: &[PathBuf], src: &Path) -> bool {
    roots
        .iter()
        .any(|root| same_path(root, &src.join("lib.rs")) || same_path(root, &src.join("main.rs")))
}

/// Whether the library root `lib` declares a top-level `mod <name>;` the build
/// compiles (a `src/main.rs` declared that way is a module, not a root). An
/// inline `mod <name> { .. }` or a `#[path]` naming another file loads no
/// `src/<name>.rs` (R90-SMA1-L1).
fn lib_declares_mod(lib: &Path, name: &str) -> bool {
    // Read directly: only a `src/main.rs` lookup asks, and the file cache is
    // already borrowed while a module path is being computed.
    std::fs::read_to_string(lib)
        .ok()
        .and_then(|content| syn::parse_file(&content).ok())
        .is_some_and(|file| {
            file.items.iter().any(|item| {
                matches!(item, syn::Item::Mod(module)
                    if module.ident == name
                        && module.content.is_none()
                        && loads_own_file(&module.attrs, name)
                        && !super::cfg_eval::compiled_out(&module.attrs))
            })
        })
}

/// Whether a `mod <name>;` with these attributes loads `<name>.rs` beside the
/// library root: no `#[path]`, or a `#[path]` naming that same file.
fn loads_own_file(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("path"))
        .all(|attr| {
            matches!(&attr.meta, syn::Meta::NameValue(named)
                if matches!(&named.value, syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. })
                    if path.value().trim_start_matches("./") == format!("{name}.rs")))
        })
}

fn crate_var(name: &str) -> Option<String> {
    crate::env_access::var(name).ok()
}

/// Whether the `src/bin/` file `file` (`entry`: its `<name>.rs` or `<name>/`
/// directory name) is the binary being built (`CARGO_BIN_NAME`).
///
/// The `[[bin]]` table of that name in `Cargo.toml` decides when it sets a
/// `path` (R87-SMB1-L1: `[[bin]] name = "tool-cli" path = "src/bin/tool.rs"`
/// is the root even though the names differ, with no rustc root argument).
/// Without such a `path` the file stem must be the binary's name (cargo's
/// autodiscovery). Trade-off: the manifest is read line by line, without a
/// TOML parser, so an unusual spelling (multi-line strings, inline tables)
/// falls back to the stem rule.
fn is_built_bin_entry(manifest_dir: &Path, file: &Path, entry: &str) -> bool {
    let Some(bin) = crate_var("CARGO_BIN_NAME") else {
        return false;
    };
    let bin_dir = manifest_dir.join("src").join("bin");
    manifest_bin_path(manifest_dir, &bin).map_or_else(
        || entry.strip_suffix(".rs").unwrap_or(entry) == bin,
        |path| {
            // The declared file itself, or any file of the declared entry
            // (`src/bin/tool/main.rs` roots `src/bin/tool/helper.rs` too).
            let declared = manifest_dir.join(&path);
            same_path(&declared, file)
                || declared
                    .strip_prefix(&bin_dir)
                    .ok()
                    .and_then(|rest| rest.components().next())
                    .is_some_and(|first| same_path(&bin_dir.join(first), &bin_dir.join(entry)))
        },
    )
}

/// Whether `line` (trimmed, starting with `[`) is the `[[bin]]` array-of-tables
/// header. A trailing `# comment` is not part of it, and TOML allows spaces
/// inside the brackets (`[[ bin ]]`).
fn is_bin_table_header(line: &str) -> bool {
    let header = line.split('#').next().unwrap_or_default().trim();
    header
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .is_some_and(|name| name.trim() == "bin")
}

/// The `path` of the `[[bin]]` table named `bin` in `manifest_dir/Cargo.toml`,
/// `None` when there is no such table or it sets no `path`. Only `name` and
/// `path` keys of `[[bin]]` tables are read.
fn manifest_bin_path(manifest_dir: &Path, bin: &str) -> Option<String> {
    let manifest = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).ok()?;
    let mut bins: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut in_bin = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_bin = is_bin_table_header(line);
            if in_bin {
                bins.push((None, None));
            }
        } else if let Some((key, value)) = line.split_once('=')
            && in_bin
            && let Some(table) = bins.last_mut()
            && let Some(value) = toml_string(value)
        {
            match key.trim() {
                "name" => table.0 = Some(value),
                "path" => table.1 = Some(value),
                _ => {}
            }
        }
    }
    bins.into_iter()
        .find(|(name, _)| name.as_deref() == Some(bin))?
        .1
}

/// The string a TOML value spells (`"x"` or `'x'`), `None` for any other
/// value (a number, an array); a trailing comment is ignored.
fn toml_string(value: &str) -> Option<String> {
    let value = value.trim();
    let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let rest = &value[1..];
    Some(rest[..rest.find(quote)?].to_string())
}

/// The root file of the target in `dir` (`tests/`, `src/bin/`, ...) named
/// after the target (`<name>.rs` / `<name>/main.rs`, also with `_` spelled
/// `-`).
fn named_target_root(dir: &Path, target_name: Option<&str>) -> Option<PathBuf> {
    let names = target_name
        .into_iter()
        .flat_map(|name| [name.to_string(), name.replace('_', "-")]);
    root_file_named(dir, names)
}

/// The root file named after the call site's `entry` (`<stem>.rs` /
/// `<stem>/main.rs` in `dir`), the last resort of [`layout_for`].
fn entry_target_root(dir: &Path, entry: &str) -> Option<PathBuf> {
    root_file_named(
        dir,
        std::iter::once(entry.strip_suffix(".rs").unwrap_or(entry).to_string()),
    )
}

fn root_file_named(dir: &Path, names: impl Iterator<Item = String>) -> Option<PathBuf> {
    names
        .flat_map(|name| {
            [
                dir.join(format!("{name}.rs")),
                dir.join(name).join("main.rs"),
            ]
        })
        .find(|candidate| candidate.is_file())
}

/// The layout of a custom target whose root file is `root`, modules in the
/// root's directory.
fn rooted_at(dir: &Path, root: PathBuf) -> CrateLayout {
    let module_dir = root.parent().unwrap_or(dir).to_path_buf();
    CrateLayout {
        module_dir,
        roots: vec![root],
    }
}

/// `file` below `dir` as a `/`-separated relative path (both sides made
/// absolute against the current directory — rustc's, which the
/// cwd-relative span paths are relative to — and compared like
/// [`crate::file_utils::normalize_path_key`]). The segments keep the
/// file's own spelling: the key is lowercased on Windows, which turned
/// `src/models/UserDto.rs` into `crate::models::userdto` there only.
fn relative_to(file: &Path, dir: &Path) -> Option<String> {
    let key = path_key(file);
    let relative = key.strip_prefix(&path_key(dir))?.strip_prefix('/')?;
    let count = relative.split('/').count();
    // The file's components with `.` / `..` folded, like the key.
    let mut names: Vec<String> = Vec::new();
    for component in file.components() {
        match component {
            std::path::Component::Normal(name) => names.push(name.to_string_lossy().into_owned()),
            std::path::Component::ParentDir => {
                names.pop();
            }
            _ => {}
        }
    }
    let skip = names.len().checked_sub(count)?;
    Some(names[skip..].join("/"))
}

fn same_path(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

pub(super) fn path_key(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    crate::file_utils::normalize_path_key(&path.to_string_lossy(), &cwd)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;

    const FILES: &[&str] = &[
        "src/lib.rs",
        "src/main.rs",
        "src/bin/tool.rs",
        "src/bin/multi/main.rs",
        "src/bin/multi/helper.rs",
        "tests/api.rs",
        "tests/common/mod.rs",
        "tests/bin/mod.rs",
        "tests/multi_part/main.rs",
        "tests/multi_part/util.rs",
        "examples/demo.rs",
        "benches/speed.rs",
    ];

    fn temp_crate() -> TempDir {
        let dir = TempDir::new().unwrap();
        for file in FILES {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        dir
    }

    /// `(call site, CARGO_CRATE_NAME, CARGO_BIN_NAME)` -> module dir, root,
    /// and the call-site file's module path.
    #[rstest]
    #[case::library("src/lib.rs", None, None, "src", "src/lib.rs", "crate")]
    #[case::library_module("src/a/b.rs", None, None, "src", "src/lib.rs", "crate::a::b")]
    #[case::nested_module("src/a/b/c/d.rs", None, None, "src", "src/lib.rs", "crate::a::b::c::d")]
    #[case::main_binary("src/x.rs", None, Some("app"), "src", "src/main.rs", "crate::x")]
    #[case::integration_test("tests/api.rs", Some("api"), None, "tests", "tests/api.rs", "crate")]
    #[case::test_helper(
        "tests/common/mod.rs",
        Some("api"),
        None,
        "tests",
        "tests/api.rs",
        "crate::common"
    )]
    // A `bin/` directory under `tests/` is a helper module, not a binary root.
    #[case::test_bin_helper(
        "tests/bin/mod.rs",
        Some("api"),
        None,
        "tests",
        "tests/api.rs",
        "crate::bin"
    )]
    #[case::multi_file_test(
        "tests/multi_part/util.rs",
        Some("multi_part"),
        None,
        "tests/multi-part",
        "tests/multi-part/main.rs",
        "crate::util"
    )]
    #[case::test_without_crate_name("tests/api.rs", None, None, "tests", "tests/api.rs", "crate")]
    #[case::example(
        "examples/demo.rs",
        Some("demo"),
        None,
        "examples",
        "examples/demo.rs",
        "crate"
    )]
    #[case::bench(
        "benches/speed.rs",
        Some("speed"),
        None,
        "benches",
        "benches/speed.rs",
        "crate"
    )]
    #[case::bin_file(
        "src/bin/tool.rs",
        None,
        Some("tool"),
        "src/bin",
        "src/bin/tool.rs",
        "crate"
    )]
    // R86-SMB1-L1: a `src/bin/` file of another binary is a module of this
    // binary's root (`mod bin;` in `src/main.rs`), not a root of this build.
    #[case::other_bin_module(
        "src/bin/tool.rs",
        None,
        Some("app"),
        "src",
        "src/main.rs",
        "crate::bin::tool"
    )]
    // A library's `src/bin/` file is its module (`mod bin;`), not a binary root
    // (R27-SM1-L3): no `CARGO_BIN_NAME` is set while the library compiles.
    #[case::library_bin_module(
        "src/bin/tool.rs",
        None,
        None,
        "src",
        "src/lib.rs",
        "crate::bin::tool"
    )]
    #[case::bin_dir(
        "src/bin/multi/helper.rs",
        None,
        Some("multi"),
        "src/bin/multi",
        "src/bin/multi/main.rs",
        "crate::helper"
    )]
    // No root on disk for the entry: the library layout.
    #[case::unknown_test("tests/gone.rs", Some("gone"), None, "src", "src/lib.rs", "crate")]
    fn layouts(
        #[case] call_site: &str,
        #[case] crate_name: Option<&str>,
        #[case] bin_name: Option<&str>,
        #[case] module_dir: &str,
        #[case] root: &str,
        #[case] module: &str,
    ) {
        let dir = temp_crate();
        // `multi_part` is spelled with a dash on disk.
        std::fs::rename(
            dir.path().join("tests/multi_part"),
            dir.path().join("tests/multi-part"),
        )
        .unwrap();
        let call_site = call_site.replace("multi_part", "multi-part");
        let set = |name: &str, value: Option<&str>| {
            value.map_or_else(
                || crate::env_access::test_env::remove_var(name),
                |value| crate::env_access::test_env::set_var(name, value),
            )
        };
        let _crate = set("CARGO_CRATE_NAME", crate_name);
        let _bin = set("CARGO_BIN_NAME", bin_name);
        let file = dir.path().join(&call_site);
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join(module_dir)),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join(root)),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), module);
    }

    /// An ancestor directory named `src` (`/home/me/src/app/tests/..`) does
    /// not root the crate: only the manifest directory does.
    #[test]
    fn ancestor_src_directory_is_ignored() {
        let outer = TempDir::new().unwrap();
        let manifest = outer.path().join("src").join("app");
        std::fs::create_dir_all(manifest.join("tests")).unwrap();
        std::fs::write(manifest.join("tests/api.rs"), "").unwrap();
        let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "api");
        let file = manifest.join("tests/api.rs");
        let layout = layout_for(&manifest, Some(&file));
        assert_eq!(layout.module_path_of(&file), ["crate"]);
        // A file outside the module directory maps to the crate root.
        assert_eq!(layout.module_path_of(&outer.path().join("x.rs")), ["crate"]);
        // No call site: the library layout.
        assert!(same_path(
            &layout_for(&manifest, None).module_dir,
            &manifest.join("src")
        ));
    }

    /// A crate checked out in a directory named like a target (`tests/`) keeps
    /// its binary roots: the manifest's own name decides nothing (R24-SM1-L1).
    /// The root is the binary's own build (`CARGO_BIN_NAME`, R27-SM1-L3).
    #[test]
    fn crate_named_like_a_target_keeps_its_bin_roots() {
        let outer = TempDir::new().unwrap();
        let manifest = outer.path().join("tests");
        std::fs::create_dir_all(manifest.join("src/bin")).unwrap();
        std::fs::write(manifest.join("src/lib.rs"), "").unwrap();
        let other = manifest.join("src/bin/other.rs");
        std::fs::write(&other, "").unwrap();
        let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "other");
        let layout = layout_for(&manifest, None);
        assert_eq!(layout.module_path_of(&other), ["crate"]);
    }

    /// R28-SM1-L1: a custom `[[test]] path = "suite/main.rs"` (outside every
    /// default target directory) is rooted at the file rustc compiles, so its
    /// `crate::` modules resolve from `suite/`, not from the library `src/`.
    /// A call site outside that root's directory keeps the library layout.
    #[rstest]
    #[case::module_of_custom_root("suite/models/user.rs", "suite", "suite/main.rs")]
    #[case::outside_custom_root("tools/cli.rs", "src", "src/lib.rs")]
    fn custom_target_root_outside_default_dirs(
        #[case] call_site: &str,
        #[case] module_dir: &str,
        #[case] root: &str,
    ) {
        let dir = temp_crate();
        std::fs::create_dir_all(dir.path().join("suite/models")).unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(dir.path().join("suite/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("suite/models/user.rs"), "").unwrap();
        std::fs::write(dir.path().join("tools/cli.rs"), "").unwrap();
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            format!("rustc\n{}", dir.path().join("suite/main.rs").display()),
        );
        let file = dir.path().join(call_site);
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join(module_dir)),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join(root)),
            "{layout:?}"
        );
    }

    /// The module path of a custom root's child module (`crate::models::user`).
    #[test]
    fn custom_target_root_child_module_path() {
        let dir = temp_crate();
        std::fs::create_dir_all(dir.path().join("suite/models")).unwrap();
        std::fs::write(dir.path().join("suite/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("suite/models/user.rs"), "").unwrap();
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            format!("rustc\n{}", dir.path().join("suite/main.rs").display()),
        );
        let file = dir.path().join("suite/models/user.rs");
        let layout = layout_for(dir.path(), Some(&file));
        assert_eq!(
            layout.module_path_of(&file).join("::"),
            "crate::models::user"
        );
        assert_eq!(
            layout
                .module_path_of(&dir.path().join("suite/main.rs"))
                .join("::"),
            "crate"
        );
    }

    /// R32-SM1-L3: a custom `[[bin]] path = "src/tools/cli.rs"` under `src/` is
    /// rooted at that file (its `crate::` modules are `src/tools/..`), while
    /// the library's own modules keep the library layout.
    #[rstest]
    #[case::module_of_custom_root_under_src(
        "src/tools/models/user.rs",
        "src/tools",
        "src/tools/cli.rs",
        "crate::models::user"
    )]
    #[case::library_module_beside_it(
        "src/models/user.rs",
        "src",
        "src/lib.rs",
        "crate::models::user"
    )]
    fn custom_target_root_under_src(
        #[case] call_site: &str,
        #[case] module_dir: &str,
        #[case] root: &str,
        #[case] module: &str,
    ) {
        let dir = temp_crate();
        std::fs::create_dir_all(dir.path().join("src/tools/models")).unwrap();
        std::fs::write(dir.path().join("src/tools/cli.rs"), "").unwrap();
        std::fs::write(dir.path().join("src/tools/models/user.rs"), "").unwrap();
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            format!("rustc\n{}", dir.path().join("src/tools/cli.rs").display()),
        );
        let file = dir.path().join(call_site);
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join(module_dir)),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join(root)),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), module);
    }

    /// R41-SM1-1: a helper under a custom `[[test]] name = "integration"
    /// path = "tests/main.rs"` has no `tests/integration.rs` / `tests/common.rs`
    /// root in its target directory. It is rooted at the file rustc compiles
    /// (`tests/main.rs`), so `crate::` resolves from `tests/`, not from `src/`,
    /// and the helper's module path is `crate::common`.
    #[test]
    fn custom_test_root_helper_module() {
        let dir = temp_crate();
        std::fs::write(dir.path().join("tests/main.rs"), "").unwrap();
        let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "integration");
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            format!("rustc\n{}", dir.path().join("tests/main.rs").display()),
        );
        let file = dir.path().join("tests/common/mod.rs");
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join("tests")),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join("tests/main.rs")),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), "crate::common");
    }

    /// R56-SMB1-L1: a flat helper `tests/common.rs` of the same custom target
    /// is no root. The named root `tests/integration.rs` is missing and rustc
    /// compiles `tests/main.rs`, so the helper is `crate::common` of that root
    /// (it used to become the root itself, the entry-stem probe ran first).
    #[test]
    fn custom_test_root_flat_helper_is_not_a_root() {
        let dir = temp_crate();
        std::fs::write(dir.path().join("tests/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("tests/common.rs"), "").unwrap();
        let _crate = crate::env_access::test_env::set_var("CARGO_CRATE_NAME", "integration");
        let _args = crate::env_access::test_env::set_var(
            crate::env_access::COMPILER_ARGS_KEY,
            format!("rustc\n{}", dir.path().join("tests/main.rs").display()),
        );
        let file = dir.path().join("tests/common.rs");
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join("tests")),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join("tests/main.rs")),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), "crate::common");
    }

    /// R87-SMB1-L1: a `src/bin/` file the manifest's `[[bin]]` names is the
    /// binary's root, also when its name differs from the file stem and no
    /// rustc root argument is present (rust-analyzer's proc-macro server). A
    /// file another `[[bin]]` names, or an unnamed one, is a module of the
    /// library / main root.
    #[rstest]
    #[case::renamed_bin_is_root(
        "[[bin]]\nname = \"tool-cli\"\npath = \"src/bin/tool.rs\"\n",
        "tool-cli",
        "src/bin/tool.rs",
        "src/bin",
        "src/bin/tool.rs",
        "crate"
    )]
    #[case::other_bin_named_by_manifest(
        "[package]\nname = \"x\"\n[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n\
         [[bin]]\nname = 'tool-cli'\npath = 'src/bin/tool.rs' # the cli\n\
         edition = \"2021\"\nrequired-features = [\"cli\"]\n[dependencies]\nname = \"zzz\"\n",
        "app",
        "src/bin/tool.rs",
        "src",
        "src/main.rs",
        "crate::bin::tool"
    )]
    #[case::bin_without_path_is_stem(
        "[[bin]]\nname = \"tool\"\n",
        "tool",
        "src/bin/tool.rs",
        "src/bin",
        "src/bin/tool.rs",
        "crate"
    )]
    #[case::unterminated_name_is_ignored(
        "[[bin]]\nname = \"tool-cli\n",
        "tool-cli",
        "src/bin/tool.rs",
        "src",
        "src/main.rs",
        "crate::bin::tool"
    )]
    // R88-SMB1-L1: a trailing comment or inner spaces do not change the
    // `[[bin]]` table header (both are valid TOML).
    #[case::bin_header_with_comment(
        "[[bin]] # cli\nname = \"tool-cli\"\npath = \"src/bin/tool.rs\"\n",
        "tool-cli",
        "src/bin/tool.rs",
        "src/bin",
        "src/bin/tool.rs",
        "crate"
    )]
    #[case::bin_header_with_inner_spaces(
        "[[ bin ]]\nname = \"tool-cli\"\npath = \"src/bin/tool.rs\"\n",
        "tool-cli",
        "src/bin/tool.rs",
        "src/bin",
        "src/bin/tool.rs",
        "crate"
    )]
    fn manifest_named_bin_entries(
        #[case] manifest: &str,
        #[case] bin: &str,
        #[case] call_site: &str,
        #[case] module_dir: &str,
        #[case] root: &str,
        #[case] module: &str,
    ) {
        let dir = temp_crate();
        std::fs::write(dir.path().join("Cargo.toml"), manifest).unwrap();
        let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", bin);
        let file = dir.path().join(call_site);
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join(module_dir)),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join(root)),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), module);
    }

    /// R88-SMB1-L2: a multi-file renamed binary (`path = "src/bin/tool/main.rs"`)
    /// roots every file of its directory, not only the call site named by the
    /// manifest. Outside rustc, its helper is `crate::helper` of that root.
    #[test]
    fn multi_file_renamed_bin_helper() {
        let dir = TempDir::new().unwrap();
        let files = [
            (
                "Cargo.toml",
                "[[bin]]\nname = \"tool-cli\"\npath = \"src/bin/tool/main.rs\"\n",
            ),
            ("src/bin/tool/main.rs", ""),
            ("src/bin/tool/helper.rs", ""),
        ];
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "tool-cli");
        let file = dir.path().join("src/bin/tool/helper.rs");
        let layout = layout_for(dir.path(), Some(&file));
        assert!(
            same_path(&layout.module_dir, &dir.path().join("src/bin/tool")),
            "{layout:?}"
        );
        assert!(
            same_path(&layout.roots[0], &dir.path().join("src/bin/tool/main.rs")),
            "{layout:?}"
        );
        assert_eq!(layout.module_path_of(&file).join("::"), "crate::helper");
    }

    /// A cwd-relative call-site path (what rustc reports for workspace
    /// members) resolves like the absolute one.
    #[test]
    fn relative_call_site() {
        let cwd = std::env::current_dir().unwrap();
        let layout = layout_for(&cwd, Some(Path::new("src/a.rs")));
        assert_eq!(layout.module_path_of(Path::new("src/a.rs")), ["crate", "a"]);
        assert_eq!(
            layout.module_path_of(Path::new("src/x/../b.rs")),
            ["crate", "b"]
        );
    }

    /// M3 (round 16): a file loaded through `#[path]` is the module that
    /// declares it, as the forward lookup reads it (its place on disk gave
    /// `crate::generated::models`, and `crate` outside `src`).
    #[rstest]
    #[case::path_attr("src/generated/models.rs", "crate::models")]
    #[case::outside_src("gen/other.rs", "crate::other")]
    #[case::inline_parent("src/inner/deep.rs", "crate::inner::deep")]
    #[case::plain("src/plain.rs", "crate::plain")]
    #[case::below_path_module("src/generated/child.rs", "crate::models::child")]
    #[case::undeclared("src/stray.rs", "crate::stray")]
    #[case::missing("src/gone.rs", "crate::gone")]
    fn path_attr_modules(#[case] file: &str, #[case] module: &str) {
        let dir = TempDir::new().unwrap();
        let files = [
            (
                "src/lib.rs",
                "#[path = \"generated/models.rs\"] pub mod models; \
                 #[path = \"../gen/other.rs\"] pub mod other; pub mod plain; \
                 mod inner { #[path = \"deep.rs\"] pub mod deep; } mod absent;",
            ),
            ("src/generated/models.rs", "pub mod child;"),
            ("src/generated/child.rs", ""),
            ("gen/other.rs", ""),
            ("src/inner/deep.rs", ""),
            // A `#[path]` cycle back to itself ends.
            ("src/plain.rs", "#[path = \"plain.rs\"] mod again;"),
            ("src/stray.rs", ""),
        ];
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        super::file_cache::bump_epoch();
        let layout = layout_for(dir.path(), None);
        let path = dir.path().join(file);
        assert_eq!(layout.module_path_of(&path).join("::"), module);
        // Memoised within the epoch.
        assert_eq!(layout.module_path_of(&path).join("::"), module);
    }

    /// L3 (round 13): module segments keep the file's spelling; the
    /// comparison key is lowercased on Windows (`mod UserDto;` used to give
    /// `crate::models::userdto` there).
    #[test]
    fn module_segments_keep_their_case() {
        let dir = TempDir::new().unwrap();
        let layout = layout_for(dir.path(), None);
        let file = dir.path().join("src").join("models").join("UserDto.rs");
        assert_eq!(layout.module_path_of(&file), ["crate", "models", "UserDto"]);
    }

    /// R89-SMB1-L1: a library that declares `pub mod main;` makes `src/main.rs`
    /// the module `crate::main`, not a second crate root; without that
    /// declaration (or with it compiled out) the file stays a root.
    #[rstest]
    #[case::declared("pub mod main;", "crate::main")]
    #[case::undeclared("pub mod other;", "crate")]
    #[case::compiled_out("#[cfg(any())] pub mod main;", "crate")]
    #[case::inline_body("pub mod main { pub struct X; }", "crate")]
    #[case::other_path("#[path = \"other.rs\"] pub mod main;", "crate")]
    #[case::own_path("#[path = \"main.rs\"] pub mod main;", "crate::main")]
    fn library_declared_main_module(#[case] lib: &str, #[case] module: &str) {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), lib).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("src/other.rs"), "").unwrap();
        let _bin = crate::env_access::test_env::remove_var("CARGO_BIN_NAME");
        super::file_cache::bump_epoch();
        let layout = layout_for(dir.path(), None);
        let main = dir.path().join("src/main.rs");
        assert_eq!(
            layout.module_path_of(&main).join("::"),
            module,
            "{layout:?}"
        );
        assert_eq!(
            layout.roots.iter().any(|root| same_path(root, &main)),
            module == "crate",
            "{layout:?}"
        );
    }
}
