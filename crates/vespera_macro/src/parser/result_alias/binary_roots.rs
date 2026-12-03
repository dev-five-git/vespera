//! Cargo binary roots under `src/bin/` in the crate-wide alias scan (sidecar of
//! `result_alias`; `use super::*` semantics not needed).

use std::path::Path;

use crate::schema_macro::file_cache;

/// A file under `src/bin/` is the root of a binary target, a crate of its own,
/// not a module of this library: it is one only when it is the binary being
/// built (`CARGO_BIN_NAME`) or the crate root declares `mod bin;`.
pub(super) fn is_other_binary_root(path: &Path, src_dir: &Path) -> bool {
    let names: Vec<&str> = path.strip_prefix(src_dir).map_or_else(
        |_| Vec::new(),
        |rest| rest.iter().filter_map(|part| part.to_str()).collect(),
    );
    let target = match names.as_slice() {
        ["bin", file] => Path::new(file).file_stem().and_then(|stem| stem.to_str()),
        ["bin", dir, "main.rs"] => Some(*dir),
        _ => return false,
    };
    let built = crate::env_access::var("CARGO_BIN_NAME").ok();
    built.as_deref() != target && !root_declares_bin(src_dir)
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
