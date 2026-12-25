//! The `use` state of every module the walked tree declares, by module path, so
//! a glob `use <path>::*;` takes the state of the module it names (R50 follow-up
//! to R50-MR5-M1 / R50-MR5-L1).
//!
//! The module walk is top-down and threads a module's state to its children,
//! so a glob naming a module declared elsewhere (`use crate::prelude::*;`,
//! `use self::inner::*;`, `use super::super::*;`) cannot see that module's state
//! from the walk alone. [`ModuleTree::from_root`] therefore walks the tree
//! twice: the first pass records every reachable module's own imports here,
//! and the second pass emits the jobs with every glob resolved against the
//! complete index.
//!
//! Rustc's glob rule decides which of a module's `use` items a glob brings in:
//! only the names visible to the importing module. A module's private `use`
//! (no `pub`) is visible to the module itself and its descendants, so a glob
//! from inside the named module takes the full state ([`ImportView::All`]),
//! while a glob from anywhere else takes only its visible `use` items
//! ([`ImportView::Public`], see `imports::is_exported`). The same rule applies to
//! the named module's own globs when they are followed transitively.
//!
//! A glob that names a module the tree does not declare brings nothing (the
//! fallback: this crate's glob counts as vespera's). A module declared more than
//! once (`#[cfg]` twins, a file included by two `#[path]`s) has no single state,
//! so a glob that names it is conservatively foreign. A glob cycle
//! (`mod a { use crate::b::*; }` with `mod b { use crate::a::*; }`) takes
//! nothing from the module already being resolved.

use crate::gather::Gather as _;
use std::collections::HashMap;

use super::imports::{Effective, ModuleImports};
use super::join_module;

/// The walked modules, keyed by module path (`""` = crate root).
#[derive(Default)]
pub(super) struct ModuleIndex {
    modules: HashMap<String, Slot>,
}

/// What the walk recorded for one module path.
enum Slot {
    /// The one declaration of the path, with its own imports.
    One(Box<ModuleImports>),
    /// Several declarations of the path (see the module doc).
    Many,
}

/// Which of a named module's `use` items a glob sees (see the module doc).
#[derive(Clone, Copy)]
enum ImportView {
    /// Every `use` item: the glob's importer is inside the named module.
    All,
    /// Only the `use` items visible outside the named module.
    Public,
}

impl ImportView {
    /// The view a glob of `target` written in `owner` takes: the full one when
    /// `owner` is `target` or one of its descendants (it sees private items).
    fn of_glob(owner: &str, target: &str) -> Self {
        let inside =
            target.is_empty() || owner == target || owner.starts_with(&format!("{target}::"));
        if inside { Self::All } else { Self::Public }
    }
}

impl ModuleIndex {
    /// Records one live declaration of `module` with its own `imports`.
    pub(super) fn record(&mut self, module: &str, imports: &ModuleImports) {
        let slot = if self.modules.contains_key(module) {
            Slot::Many
        } else {
            Slot::One(Box::new(imports.clone()))
        };
        self.modules.insert(module.to_owned(), slot);
    }

    /// The module a glob `use <segments>::*;` written in `module` names, when
    /// the walked tree declares it. `crate` starts at the root, `self` at
    /// `module`, `super` climbs from `module` (one level per segment), and any
    /// other first segment is a child module of `module`.
    pub(super) fn glob_target(&self, module: &str, segments: &[String]) -> Option<String> {
        let (base, rest) = match segments.first()?.as_str() {
            "crate" => (String::new(), &segments[1..]),
            "self" => (module.to_owned(), &segments[1..]),
            "super" => {
                let climbs = segments
                    .iter()
                    .take_while(|segment| segment.as_str() == "super")
                    .count();
                let mut base = module.to_owned();
                for _ in 0..climbs {
                    base = parent_module(&base)?;
                }
                (base, &segments[climbs..])
            }
            _ => (module.to_owned(), segments),
        };
        let target = rest
            .iter()
            .fold(base, |base, segment| join_module(&base, segment));
        self.modules.contains_key(&target).then_some(target)
    }

    /// Whether the attribute path `segments`, written in `owner`, is vespera's
    /// `cron` through a crate-local module: `[macros, cron]` for `mod macros {
    /// pub use vespera::cron; }` names the macro when that module's effective
    /// `cron` is an explicit vespera import (`binds_vespera_cron`) and not
    /// another crate's. `[macros, job]` names it too when that module binds
    /// `job` as an alias of vespera's `cron` (`pub use vespera::cron as job;`,
    /// R95-MR5-M1). A module the tree does not declare, or one declared
    /// more than once, claims nothing; so does the module itself (`self::cron`,
    /// whose state the caller holds), and a longer path never does.
    pub(super) fn claims_module_cron(&self, owner: &str, segments: &[String]) -> bool {
        let [module, name] = segments else {
            return false;
        };
        self.glob_target(owner, std::slice::from_ref(module))
            .is_some_and(|target| {
                let view = ImportView::of_glob(owner, &target);
                let state = self.effective(&target, view, &mut Vec::new());
                let binds_cron =
                    name == "cron" && !state.foreign && state.imports.binds_vespera_cron();
                target != owner && (binds_cron || state.imports.is_cron_alias(name))
            })
    }

    /// The states the globs `path_globs` of `module` bring in, the ones the
    /// tree resolves (see [`ModuleIndex::glob_target`]).
    pub(super) fn resolve_globs(&self, module: &str, path_globs: &[Vec<String>]) -> Vec<Effective> {
        self.globs(module, path_globs, &mut vec![module.to_owned()])
    }

    /// The states of the globs `path_globs` written in `owner`, each taken with
    /// the view rustc's glob rule gives it.
    fn globs(
        &self,
        owner: &str,
        path_globs: &[Vec<String>],
        stack: &mut Vec<String>,
    ) -> Vec<Effective> {
        path_globs
            .iter()
            .filter_map(|segments| self.glob_target(owner, segments))
            .map(|target| {
                let view = ImportView::of_glob(owner, &target);
                self.effective(&target, view, stack)
            })
            .into_list()
    }

    /// The effective `use` state of the module at `module`, seen through
    /// `view`: its own imports (the `view`'s items) with its parent's and the
    /// root's state inherited (a child sees its ancestors fully), and its globs
    /// resolved. `stack` holds the modules whose state is being computed; one
    /// already on it takes nothing (a glob cycle). A path the tree does not
    /// declare takes nothing either.
    fn effective(&self, module: &str, view: ImportView, stack: &mut Vec<String>) -> Effective {
        // Several declarations are conservatively foreign; an undeclared path
        // (never reached: a glob names only declared modules) takes nothing.
        let Some(Slot::One(imports)) = self.modules.get(module) else {
            return Effective {
                foreign: matches!(self.modules.get(module), Some(Slot::Many)),
                ..Effective::default()
            };
        };
        if stack.iter().any(|open| open == module) {
            return Effective::default();
        }
        let own = match view {
            ImportView::All => &imports.all,
            ImportView::Public => &imports.public,
        };
        stack.push(module.to_owned());
        let root = if module.is_empty() {
            Effective::default()
        } else {
            self.effective("", ImportView::All, stack)
        };
        let parent = parent_module(module).map_or_else(Effective::default, |parent| {
            if parent.is_empty() {
                root.clone()
            } else {
                self.effective(&parent, ImportView::All, stack)
            }
        });
        let globs = self.globs(module, own.path_globs(), stack);
        let inherited = own.inheriting(parent.inherited(), root.inherited(), &globs);
        let foreign = inherited.foreign(parent.foreign, root.foreign);
        stack.pop();
        Effective {
            foreign,
            imports: inherited,
        }
    }
}

/// The module one level above `module` (`None` for the root).
fn parent_module(module: &str) -> Option<String> {
    if module.is_empty() {
        None
    } else {
        Some(
            module
                .rsplit_once("::")
                .map_or_else(String::new, |(parent, _)| parent.to_owned()),
        )
    }
}
