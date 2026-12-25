//! Re-rooting a module scope's imports and glob imports through the module's
//! other imports, so every stored path starts at the crate root, a path root
//! or an external crate (the `use` tree is normalized one import at a time).

use crate::gather::Gather as _;
use std::collections::HashMap;

use super::{ModuleScope, is_path_root};

/// The path an import named `first` stands for, when `first` is itself an
/// import of the module (not a path root, and not an import of its own name).
/// A name imported more than once stands for its last import (a documented
/// limit: the head of a chain names one path).
fn import_base<'a>(
    imports: &'a HashMap<String, Vec<Vec<String>>>,
    first: &str,
) -> Option<&'a Vec<String>> {
    imports
        .get(first)
        .and_then(|paths| paths.last())
        .filter(|base| base.first().map(String::as_str) != Some(first))
}

/// `path`, one import of `key`, with its head replaced by the import it names,
/// when the head is another import of the module (`None` otherwise).
fn rerooted(
    imports: &HashMap<String, Vec<Vec<String>>>,
    key: &str,
    path: &[String],
) -> Option<Vec<String>> {
    let base = path
        .first()
        .filter(|first| first.as_str() != key && !is_path_root(first))
        .and_then(|first| import_base(imports, first))?;
    Some(base.iter().chain(&path[1..]).cloned().into_list())
}

impl ModuleScope {
    /// `use super::enums; use enums::Status;`: an import whose first segment
    /// names another import of this module goes through that import's path
    /// (repeated for chains; a self-referencing or cyclic chain stops). The
    /// globs are re-rooted once the imports are final.
    pub(super) fn reroot_chained_imports(&mut self) {
        for _ in 0..=self.imports.len() {
            let mut changed = false;
            // Sorted: a cyclic chain resolves to a value that depends on the
            // order its keys are rerooted in, and `HashMap` order is random.
            let mut keys: Vec<String> = self.imports.keys().cloned().into_list();
            keys.sort_unstable();
            for key in keys {
                // Every import of the name is rerooted: a head that is itself
                // an import (not the name, not a root, not an import of its
                // own name) is replaced by its path.
                let paths = &self.imports[&key];
                let updated: Vec<Vec<String>> = paths
                    .iter()
                    .map(|path| rerooted(&self.imports, &key, path).unwrap_or_else(|| path.clone()))
                    .into_list();
                if updated != *paths {
                    self.imports.insert(key, updated);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        self.reroot_globs();
    }

    /// `use super::enums; use enums::*;` and `use sea_orm as orm;
    /// use orm::prelude::*;` (R51-SM3-02): a glob whose head is an import
    /// goes through that import's path, as `use enums::Status;` does, so its
    /// base is the crate path it names (or the external crate `sea_orm`).
    fn reroot_globs(&mut self) {
        let rerooted: Vec<Vec<String>> = self
            .globs
            .iter()
            .map(|glob| {
                glob.first()
                    .filter(|first| !is_path_root(first))
                    .and_then(|first| import_base(&self.imports, first))
                    .map_or_else(
                        || glob.clone(),
                        |base| base.iter().chain(&glob[1..]).cloned().into_list(),
                    )
            })
            .into_list();
        self.globs = rerooted;
    }
}
