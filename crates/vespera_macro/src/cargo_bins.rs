//! The `[[bin]]` tables of the package's `Cargo.toml`, read by the two places
//! that decide which file is the binary being built: the crate layout
//! (`schema_macro::crate_layout`) and the result-alias scan of the crate's own
//! files (`parser::result_alias::binary_roots`). Also the path comparison both
//! use.

use std::path::Path;

use crate::file_utils::normalize_path_key;
use crate::schema_macro::file_cache;

/// Whether `left` and `right` name the same file (see [`path_key`]).
pub fn same_path(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

/// The comparison key of `path`: absolute against the current directory,
/// folded like [`normalize_path_key`].
pub fn path_key(path: &Path) -> String {
    file_cache::profile::bump(file_cache::profile::Counter::CurrentDir);
    let cwd = std::env::current_dir().unwrap_or_default();
    normalize_path_key(&path.to_string_lossy(), &cwd)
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
pub fn is_built_bin_entry(manifest_dir: &Path, file: &Path, entry: &str) -> bool {
    let Some(bin) = crate::env_access::var("CARGO_BIN_NAME").ok() else {
        return false;
    };
    let bin_dir = manifest_dir.join("src").join("bin");
    manifest_bin_path(manifest_dir, &bin).map_or_else(
        || bin_entry_stem(entry) == bin,
        |path| {
            // The declared file itself, or any file of the declared entry
            // (`src/bin/tool/main.rs` roots `src/bin/tool/helper.rs` too). The
            // declared root's first component under `src/bin/` names that entry
            // by its stem: `tool.rs` (R93-PARSER1-M1) is the `tool` entry.
            let declared = manifest_dir.join(&path);
            same_path(&declared, file)
                || declared
                    .strip_prefix(&bin_dir)
                    .ok()
                    .and_then(|rest| rest.iter().next())
                    .and_then(|first| first.to_str())
                    .is_some_and(|first| bin_entry_stem(first) == entry)
        },
    )
}

/// The name of a `src/bin/` entry without its `.rs` extension (a directory
/// name is returned as is).
fn bin_entry_stem(name: &str) -> &str {
    name.strip_suffix(".rs").unwrap_or(name)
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
pub fn manifest_bin_path(manifest_dir: &Path, bin: &str) -> Option<String> {
    // Through the file cache: the manifest is a dependency of every crate-wide
    // scan (`parser::result_alias`), so a `[[bin]] path` edit alone invalidates
    // the memoised scan in a long-lived proc-macro server (R93-PARSER1-L1).
    let manifest = file_cache::get_file_content(&manifest_dir.join("Cargo.toml"))?;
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
