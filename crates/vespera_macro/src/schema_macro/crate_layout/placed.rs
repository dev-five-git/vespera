//! The module each source file of a crate stands for, kept per file.
//!
//! Working one out folds a dozen spelled-out paths and compares them
//! ([`path_key`](super::path_key)), then walks the module tree
//! ([`declared_module_of`](super::super::module_scope::declared_module_of)). The
//! document of a 500-route crate asked 5169 times for the modules of its ten
//! route files: 3 % of everything rustc did up to the end of the expansion.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::CrateLayout;
use crate::schema_macro::file_cache::{PerLayout, Tracked};

/// A module as absolute segments (`["crate", "models"]`), shared.
type Module = Rc<[String]>;

thread_local! {
    /// File -> its module ([`CrateLayout::module_path_of`]).
    static MODULES: RefCell<PerLayout<PathBuf, Module>> = const { RefCell::new(PerLayout::new()) };
    /// File -> its module, `None` for a file outside the crate
    /// ([`CrateLayout::own_module_of`]).
    static MEMBERS: RefCell<PerLayout<PathBuf, Option<Module>>> =
        const { RefCell::new(PerLayout::new()) };
    /// File -> its module as far as its path tells ([`CrateLayout::disk_module_of`]).
    static ON_DISK: RefCell<PerLayout<PathBuf, Module>> = const { RefCell::new(PerLayout::new()) };
}

impl CrateLayout {
    /// The absolute module path (`["crate", ..]`) of the source `file`:
    /// a crate root is `crate`; a file the module tree loads through a
    /// `#[path = ".."]` declaration is the module declaring it
    /// ([`declared_module_of`](super::super::module_scope::declared_module_of));
    /// any other file is named by its path below `module_dir` (`a/b.rs` /
    /// `a/b/mod.rs` -> `crate::a::b`). A file outside the module directory the
    /// tree does not load maps to `crate`.
    ///
    /// Kept while the files the answer was read from are unchanged
    /// (`file_cache::Tracked`, confirmed once per invocation).
    pub fn module_path_of(&self, file: &Path) -> Vec<String> {
        self.module_of(file).to_vec()
    }

    /// [`Self::module_path_of`] as this thread keeps it.
    fn module_of(&self, file: &Path) -> Module {
        let kept = MODULES.with(|modules| modules.borrow_mut().get(Some(self), file));
        kept.unwrap_or_else(|| {
            let entry = Tracked::compute(|| Module::from(self.find_module_of(file)));
            let module = Rc::clone(entry.peek());
            MODULES.with(|modules| {
                let mut modules = modules.borrow_mut();
                modules.insert(Some(self), file.to_path_buf(), entry);
            });
            module
        })
    }

    /// [`Self::module_path_of`] for a file of the crate; `None` for one
    /// outside it ([`Self::contains`]), whose place in the module tree is not
    /// looked for.
    pub fn own_module_of(&self, file: &Path) -> Option<Module> {
        let kept = MEMBERS.with(|members| members.borrow_mut().get(Some(self), file));
        kept.unwrap_or_else(|| {
            let entry = Tracked::compute(|| self.contains(file).then(|| self.module_of(file)));
            let module = entry.peek().clone();
            MEMBERS.with(|members| {
                let mut members = members.borrow_mut();
                members.insert(Some(self), file.to_path_buf(), entry);
            });
            module
        })
    }

    /// [`Self::module_path_of`] for a file this crate compiles, wherever it lies.
    /// `None` for one outside the module directory no declaration is found for.
    pub fn loaded_module_of(&self, file: &Path) -> Option<Module> {
        let own = self.own_module_of(file);
        own.or_else(|| Some(self.module_of(file)).filter(|module| module.len() > 1))
    }

    /// The module `file` is by its path below `module_dir` alone. No file is read
    /// for it, so a `#[path]` is not seen.
    pub fn disk_module_of(&self, file: &Path) -> Module {
        let kept = ON_DISK.with(|modules| modules.borrow_mut().get(Some(self), file));
        kept.unwrap_or_else(|| {
            let entry = Tracked::compute(|| Module::from(self.disk_module_path_of(file)));
            let module = Rc::clone(entry.peek());
            ON_DISK.with(|modules| {
                let mut modules = modules.borrow_mut();
                modules.insert(Some(self), file.to_path_buf(), entry);
            });
            module
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout_for;
    use super::*;
    use crate::schema_macro::file_cache::{bump_epoch, metadata_call_count, tracked};

    /// The module of a file is worked out once per layout while the files it
    /// was read from are unchanged, each ask reports them, and an edit of one
    /// is a new answer in the next invocation.
    #[test]
    fn a_file_is_placed_once_until_a_file_on_the_way_changes() {
        let dir = tempfile::TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("lib.rs"), "mod models;").unwrap();
        std::fs::write(src.join("models.rs"), "").unwrap();
        crate::trust::test_support::backdate(&src.join("lib.rs"));
        crate::trust::test_support::backdate(&src.join("models.rs"));
        let file = src.join("models.rs");
        bump_epoch();
        let layout = layout_for(dir.path(), None);
        let first = layout.module_of(&file);
        assert_eq!(first.join("::"), "crate::models");
        for _ in 0..2 {
            assert!(Rc::ptr_eq(&first, &layout.module_of(&file)));
            assert!(Rc::ptr_eq(&first, &layout.own_module_of(&file).unwrap()));
            let ask = || layout.own_module_of(&file).unwrap().len();
            let (_, deps) = tracked(ask);
            let inputs = deps.describe();
            assert!(inputs.iter().any(|input| input.contains("lib.rs")));
            bump_epoch();
        }
        // Another layout of the same files answers for itself.
        let other = CrateLayout::new(src.join("models"), vec![file.clone()]);
        assert_eq!(other.module_path_of(&file), ["crate"]);
        assert!(Rc::ptr_eq(&first, &layout.module_of(&file)));

        let moved = "#[path = \"models.rs\"] mod entities;";
        std::fs::write(src.join("lib.rs"), moved).unwrap();
        bump_epoch();
        assert_eq!(layout.module_path_of(&file), ["crate", "entities"]);
        assert_eq!(layout.own_module_of(&file).unwrap().len(), 2);
    }

    /// A file of another crate has no module here, and nothing is read to
    /// tell.
    #[test]
    fn a_file_outside_the_crate_is_not_looked_for() {
        let dir = tempfile::TempDir::new().unwrap();
        let layout = CrateLayout::new(dir.path().join("src"), Vec::new());
        let stats = metadata_call_count();
        let outside = dir.path().join("../other/src/lib.rs");
        assert_eq!(layout.own_module_of(&outside), None);
        assert_eq!(layout.own_module_of(&outside), None);
        assert_eq!(metadata_call_count(), stats);
        assert_eq!(layout.module_path_of(&outside), ["crate"]);
    }
}
