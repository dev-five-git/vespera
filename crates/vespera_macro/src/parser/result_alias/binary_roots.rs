//! Cargo binary roots under `src/bin/` in the crate-wide alias scan (sidecar of
//! `result_alias`; `use super::*` semantics not needed).

use std::path::{Path, PathBuf};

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

/// A file that is a Cargo binary root is a crate of its own, not a module of
/// the library: it is one only when it is the binary being built
/// (`CARGO_BIN_NAME`) or the crate root declares `mod bin;`. Every file under
/// `src/bin/` belongs to the binary named by its first component after `bin`
/// (`bin/x.rs` -> `x`, `bin/tool/report.rs` -> `tool`). The package's own
/// `src/main.rs` is the binary named after the package: a root beside a
/// `src/lib.rs` (a second root would join the library's `crate::` lookup), and
/// without one a root only in a build of the package's own binary (R90-PARSER1-L1). `mod bin;` loads `src/bin.rs` or `src/bin/mod.rs`, never
/// `src/main.rs`, so it does not make `main.rs` part of the library.
///
/// Limit: Cargo does not hand a proc macro the path of the target being built,
/// only its name, and only the package name is compared with `main.rs`. A
/// `[[bin]] name = "server" path = "src/main.rs"` in package `api` is
/// therefore excluded from its own build (`CARGO_BIN_NAME` is not the package
/// name). Reading the `[[bin]]` tables of `Cargo.toml` would lift it; no
/// `Cargo.toml` parser is wired into this crate.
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
            || src_dir.join("lib.rs").is_file(),
            |bin| crate::env_access::var("CARGO_PKG_NAME").ok().as_deref() != Some(bin),
        ),
        ["bin", file] => {
            let target = Path::new(file).file_stem().and_then(|stem| stem.to_str());
            built.as_deref() != target && !root_declares_bin(src_dir)
        }
        ["bin", dir, ..] => built.as_deref() != Some(*dir) && !root_declares_bin(src_dir),
        _ => false,
    }
}

/// Whether `file` is the root of the binary being built (`CARGO_BIN_NAME`):
/// `src/bin/<name>.rs` or `src/bin/<name>/main.rs`. That file is the crate
/// root of the binary, so `crate::` names its items (see `file_module`).
pub(super) fn is_own_binary_root(file: &Path, src_dir: &Path) -> bool {
    let Some(built) = crate::env_access::var("CARGO_BIN_NAME").ok() else {
        return false;
    };
    match relative_parts(file, src_dir).as_slice() {
        ["bin", file] => {
            Path::new(file).file_stem().and_then(|stem| stem.to_str()) == Some(built.as_str())
        }
        ["bin", dir, "main.rs"] => *dir == built,
        _ => false,
    }
}

/// The components of `path` below `src_dir` (empty when it is not under it).
fn relative_parts<'a>(path: &'a Path, src_dir: &Path) -> Vec<&'a str> {
    path.strip_prefix(src_dir).map_or_else(
        |_| Vec::new(),
        |rest| rest.iter().filter_map(|part| part.to_str()).collect(),
    )
}

/// Whether the crate root (`lib.rs`, else `main.rs`) of `src_dir` declares a
/// top-level `mod bin;`.
fn root_declares_bin(src_dir: &Path) -> bool {
    ["lib.rs", "main.rs"]
        .iter()
        .map(|name| src_dir.join(name))
        .find(|root| root.is_file())
        .and_then(|root| file_cache::get_file_content(&root))
        .and_then(|content| syn::parse_file(&content).ok())
        .is_some_and(|file| {
            file.items
                .iter()
                .any(|item| matches!(item, syn::Item::Mod(module) if module.ident == "bin"))
        })
}
