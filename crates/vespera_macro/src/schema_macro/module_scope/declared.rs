//! The module a file is loaded as, read from the module tree: the reverse
//! of [`super::module_items`], which honours `#[path = ".."]` and inline
//! `mod`s, so the two directions agree on where a `#[path]`-loaded file
//! sits (its place on disk named another module, or the crate root for a
//! file outside the module directory).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::{Cursor, descend, descend_all, file_cache, ident_name, open_file};
use crate::schema_macro::crate_layout::{CrateLayout, path_key};

/// The module `file` is declared as in `layout`'s module tree when the
/// module its place on disk names (`disk`, `["crate", ..]`) does not load
/// it: `#[path = "generated/models.rs"] mod models;` in `src/lib.rs` makes
/// `src/generated/models.rs` `crate::models` (not `crate::generated::models`).
/// `None` keeps `disk`: the tree loads the file there, or no module of the
/// tree loads it (no crate root on disk, a file the crate does not use).
///
/// Memoised across macro invocations while every file the walk opened (or
/// probed and found missing) is unchanged (`file_cache::Tracked`, re-checked
/// once per invocation): every `schema_type!`, `schema!` and `vespera!` asks
/// for its call-site file's module, and the walk parses the crate root and
/// each module file down to it.
pub fn declared_module_of(
    layout: &CrateLayout,
    file: &Path,
    disk: &[String],
) -> Option<Vec<String>> {
    type Key = (CrateLayout, String, Vec<String>);
    type Memo = HashMap<Key, file_cache::Tracked<Option<Vec<String>>>>;
    thread_local! {
        static MEMO: RefCell<Memo> = RefCell::new(HashMap::new());
    }
    // A missing file is declared nowhere (the fingerprint lookup is the
    // epoch-cached `fs::metadata`, recorded as an input of an enclosing
    // tracked computation). A directory has a fingerprint too, but no module
    // file of the tree is a directory, so the walk finds nothing for it.
    file_cache::get_file_fingerprint(file)?;
    let key: Key = (layout.clone(), path_key(file), disk.to_vec());
    let hit = MEMO.with(|memo| {
        memo.borrow_mut()
            .get_mut(&key)
            .and_then(file_cache::Tracked::get)
    });
    if let Some(hit) = hit {
        return hit;
    }
    let entry = file_cache::Tracked::compute(|| find(layout, &key.1, disk));
    let found = entry.peek().clone();
    MEMO.with(|memo| memo.borrow_mut().insert(key, entry));
    found
}

#[cfg(test)]
thread_local! {
    /// How many times [`find`] walked the tree (memo misses).
    static FINDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`declared_module_of`] for the file whose path key is `target`.
fn find(layout: &CrateLayout, target: &str, disk: &[String]) -> Option<Vec<String>> {
    #[cfg(test)]
    FINDS.with(|finds| finds.set(finds.get() + 1));
    let roots = || layout.roots.iter().filter_map(|root| open_file(root, true));
    // The common case: the disk path is the declared one (no full walk).
    let loads = |cursor: Cursor| {
        descend_all(cursor, disk.get(1..).unwrap_or_default())
            .is_some_and(|found| found.inline.is_empty() && path_key(&found.file) == target)
    };
    if roots().any(loads) {
        return None;
    }
    let mut visited: HashSet<String> = layout.roots.iter().map(|root| path_key(root)).collect();
    roots().find_map(|root| walk(&root, &["crate".to_string()], target, &mut visited))
}

/// The module below `cursor` (the module `module`) whose file is `target`,
/// every module file opened once (`visited`: a `#[path]` cycle ends).
fn walk(
    cursor: &Cursor,
    module: &[String],
    target: &str,
    visited: &mut HashSet<String>,
) -> Option<Vec<String>> {
    let children: Vec<String> = cursor
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(child) => Some(ident_name(&child.ident)),
            _ => None,
        })
        .collect();
    for name in children {
        let Some(child) = descend(cursor.clone(), &name) else {
            continue;
        };
        let mut child_module = module.to_vec();
        child_module.push(name);
        // A module file of its own (an inline `mod` keeps walking its file).
        if child.inline.is_empty() {
            let key = path_key(&child.file);
            if key == target {
                return Some(child_module);
            }
            if !visited.insert(key) {
                continue;
            }
        }
        if let Some(found) = walk(&child, &child_module, target, visited) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{FINDS, file_cache};
    use crate::schema_macro::crate_layout::layout_for;

    fn finds() -> usize {
        FINDS.with(std::cell::Cell::get)
    }

    /// The memo outlives the invocation that walked the tree: a later
    /// invocation reuses it while the module files are unchanged, and an edit
    /// of the parent module's `#[path]` declaration invalidates it.
    #[test]
    fn memo_survives_invocations_until_a_parent_declaration_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |path: &str, content: &str| {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod models;",
        );
        write("src/generated/models.rs", "");
        let file = dir.path().join("src/generated/models.rs");
        let module_of = |file: &Path| {
            file_cache::bump_epoch();
            layout_for(dir.path(), None).module_path_of(file).join("::")
        };

        let before = finds();
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(module_of(&file), "crate::models");
        assert_eq!(finds() - before, 1, "an unchanged tree is walked once");

        // The parent renames the module (its length changes, so its
        // fingerprint does).
        write(
            "src/lib.rs",
            "#[path = \"generated/models.rs\"] pub mod entities;",
        );
        assert_eq!(module_of(&file), "crate::entities");
        assert_eq!(finds() - before, 2, "the edited declaration is re-read");

        // Dropping the `#[path]` leaves the file to its place on disk.
        write("src/lib.rs", "pub mod generated;");
        assert_eq!(module_of(&file), "crate::generated::models");
    }
}
