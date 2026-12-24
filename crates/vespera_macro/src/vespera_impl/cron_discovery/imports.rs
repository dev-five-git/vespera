//! The `use` items of one module of the cron scan: which path a `#[cron]`
//! attribute names there (a bare `cron`, a local alias of vespera's `cron`, or
//! another crate's), and which aliases a `use super::*` / `use crate::*` glob
//! brings down from the enclosing module ([`CronImports::inheriting`]).
//!
//! A `use` item compiled out by a statically false `#[cfg]` binds nothing and
//! is skipped (R48-MR5-L1). One whose gate is undecided may or may not be
//! compiled: a foreign `cron` under such a gate decides only when no vespera
//! `cron` import is in effect.
//!
//! Known limit (R49-M5-L1, documented, behaviour kept): the decision is a
//! single bool per module, while an undecided gate makes it depend on the
//! predicate. Three shapes are decided as if the gate held in every build:
//! `#[cfg(p)] use other::cron; use vespera::*;` (foreign in every build, though
//! the glob's vespera `cron` is in effect when `p` is off), `#[cfg(p)] use
//! vespera::cron; use other::*;` (vespera in every build, though the foreign
//! glob's `cron` is in effect when `p` is off), and two undecided `cron`
//! imports of both crates (vespera wins in every build). A job so decided
//! carries no predicate of the deciding import into `CronMetadata::cfg`, so a
//! scan-only job can be dropped or registered in a build where the other
//! import is the effective one. Carrying the predicate needs a predicate-valued
//! verdict per module; left to the owner.
//!
//! What counts as another crate's path is decided by the compiler's `--extern`
//! list (R50-MR5-M1): a first segment is foreign only when the compiler was
//! given it as an extern crate other than vespera. With no `--extern` list at
//! all, any first segment this module does not declare and that is not
//! `vespera` / `crate` / `self` / `super` is foreign (`names_foreign_crate`).
//! A local module (`use macros::cron;`) is this crate's, and a glob of a path
//! of this crate (`use crate::prelude::*;`, `use super::super::*;`,
//! `use self::x::*;`, a local `use prelude::*;`) takes the state of the module it
//! names, resolved through the walked tree (`module_index`) and falling back to
//! this crate's own when the tree does not declare it.
//!
//! Known limit (R95-MR5-M1, documented, behaviour kept): a plain named import of
//! a crate-local module's alias of vespera's `cron` (`mod macros { pub use
//! vespera::cron as job; } use macros::job; #[job(..)]`) is not followed: the
//! bare `#[job]` is not claimed, while the spelled `#[macros::job(..)]` is. The
//! named import is dropped by `collect` (only path globs are resolved through
//! the walked tree); following it needs a named-import resolution step beside
//! `path_globs`, left to the owner.

use crate::gather::Gather as _;
use std::collections::HashMap;

use syn::ext::IdentExt as _;

use crate::schema_macro::cfg_eval::{compiled_out, undecided_cfg};
use crate::vespera_impl::merge_lookup::extern_crates;

/// The `use` items of one module that decide what a bare `#[cron]` in it
/// names (see [`CronImports::foreign`]), and the local names vespera's `cron`
/// and the vespera crate are bound to in it.
#[derive(Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub(super) struct CronImports {
    /// `use other::cron;`, `use other::{cron};`, `use other::job as cron;`
    /// with no undecided `#[cfg]` on the item.
    explicit_foreign: bool,
    /// The same foreign `cron` import under an undecided `#[cfg]`
    /// (`#[cfg(feature = "x")] use other::cron;`): it makes the bare form
    /// foreign only when no vespera `cron` import is in effect.
    conditional_foreign: bool,
    /// `use vespera::cron;` (or `crate` / `self` / `super` rooted).
    explicit_vespera: bool,
    /// `use other::*;`.
    foreign_glob: bool,
    /// `use super::cron;` / `use crate::cron;`: the bare `cron` this module
    /// names is the parent's (`Some(false)`) or the crate root's (`Some(true)`),
    /// whatever its foreign state is there.
    inherited_cron: Option<bool>,
    /// Set by [`CronImports::inheriting`] when `inherited_cron` names a parent
    /// or root whose bare `cron` is not another crate's: then this module's
    /// `cron` is vespera's by re-export (`mod macros { pub use super::cron; }`,
    /// R95-MR5-L1), which [`CronImports::binds_vespera_cron`] reports.
    inherits_vespera_cron: bool,
    /// Single names a `use super::X;` / `use crate::X as Y;` (or a grouped form)
    /// imports from the parent or the crate root (never `cron` itself, see
    /// [`CronImports::inherited_cron`]). They are resolved against that module's
    /// aliases in [`CronImports::inheriting`].
    inherited_names: Vec<InheritedName>,
    /// `use <path>::*;` for a path rooted in this crate (`crate::`, `self::`,
    /// `super::` or a local module name): the segments of `<path>`. They are
    /// resolved against the walked module tree (see `module_index`), and the
    /// named module's state (aliases, foreign flag, explicit imports, its own
    /// globs) reaches this one. A path the tree does not declare brings nothing.
    path_globs: Vec<Vec<String>>,
    /// Every name a `use` item of this module binds (`use other::job;`,
    /// `use vespera::cron as job;`): it shadows an inherited alias of the same
    /// name, since an explicit import beats a glob.
    bound: Vec<String>,
    /// Local names of `vespera::cron` (`use vespera::cron as job;`), this
    /// module's own and those inherited through its globs.
    cron_aliases: Vec<String>,
    /// Local names of the vespera crate (`use vespera as v;`), own and inherited.
    crate_aliases: Vec<String>,
    /// `use <root>::cron as job;` (see [`CronRename`]). It names vespera's
    /// `cron` unless `<root>` is another crate's, and a deeper vespera path is
    /// not the macro; the vespera-or-alias test needs the module's aliases, so
    /// it waits for [`CronImports::inheriting`] (R51-MR5-L1, R53-MR5-L1).
    cron_renames: Vec<CronRename>,
    /// `use <root>::{self as v};` at depth one, as `(root, v)`: the vespera
    /// crate under another name when `<root>` is vespera or one of its aliases,
    /// decided in [`CronImports::inheriting`] like `cron_renames` (R53-MR5-L2).
    /// A `self` rename of a foreign alias names that alias's crate too.
    crate_renames: Vec<(String, String)>,
    /// `use <src> as <local>;` with no path root, as `(src, local)`: `local`
    /// names whatever `src` names, so an alias of the vespera crate or of
    /// another crate reaches `local` through it (`use vespera as v; use v as w;`,
    /// R65-MR5-L1). Resolved in [`CronImports::inheriting`].
    module_renames: Vec<(String, String)>,
    /// Local names bound to another crate or a module of one (`use other as v;`,
    /// `use other::{self as v};`, `use other::sub as v;`), own and inherited.
    /// `use v::cron as job;` through one names that crate's `cron`, so the
    /// rename is not vespera's (R54-MR5-L1).
    foreign_crate_aliases: Vec<String>,
}

vespera_core::record!(CronImports {
    explicit_foreign: "explicit_foreign" required,
    conditional_foreign: "conditional_foreign" required,
    explicit_vespera: "explicit_vespera" required,
    foreign_glob: "foreign_glob" required,
    inherited_cron: "inherited_cron" always,
    inherits_vespera_cron: "inherits_vespera_cron" required,
    inherited_names: "inherited_names" required,
    path_globs: "path_globs" required,
    bound: "bound" required,
    cron_aliases: "cron_aliases" required,
    crate_aliases: "crate_aliases" required,
    cron_renames: "cron_renames" required,
    crate_renames: "crate_renames" required,
    module_renames: "module_renames" required,
    foreign_crate_aliases: "foreign_crate_aliases" required,
});

/// One `use <root>::cron as <local>;` import.
#[derive(Clone)]
struct CronRename {
    /// `<root>`, the first segment of the path (empty without one).
    root: String,
    /// `<local>`, the name the macro is bound to.
    local: String,
    /// Whether the path has more than one segment above `cron`
    /// (`vespera::inner::cron`, `crate::macros::cron`).
    deep: bool,
    /// Whether `<root>` is another crate's as [`names_foreign_crate`] sees it
    /// in this module (an inherited alias of vespera looks foreign here too).
    foreign: bool,
    /// Whether the import sits under an undecided `#[cfg]` (only an explicit
    /// `cron` local name uses it, see [`CronImports::note_explicit_cron_path`]).
    conditional: bool,
}

vespera_core::record!(CronRename {
    root: "root" required,
    local: "local" required,
    deep: "deep" required,
    foreign: "foreign" required,
    conditional: "conditional" required,
});

/// What the first segment of a `use` path is looked up in: the compiler's
/// `--extern` crates (`externs`), and, when the compiler gave none (see
/// [`names_foreign_crate`]), the names this module declares or aliases
/// `vespera` as (`declared`).
struct NameScope {
    externs: HashMap<String, String>,
    declared: Vec<String>,
}

impl NameScope {
    /// The scope of the `use` items of `items` (one module's items).
    fn of(items: &[syn::Item]) -> Self {
        let mut declared: Vec<String> = items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Mod(module) => Some(module.ident.unraw().to_string()),
                syn::Item::Use(item) => match &item.tree {
                    syn::UseTree::Rename(rename) if rename.ident.unraw() == "vespera" => {
                        Some(rename.rename.unraw().to_string())
                    }
                    _ => None,
                },
                _ => None,
            })
            .into_list();
        // `use v as w;` of a name already declared as vespera's alias (or a
        // module) declares `w` too, so `use w::cron;` is not another crate's
        // with no `--extern` list (R65-MR5-L1). Resolved to a fixed point.
        loop {
            let before = declared.len();
            for item in items {
                if let syn::Item::Use(item) = item
                    && let syn::UseTree::Rename(rename) = &item.tree
                    && declared.contains(&rename.ident.unraw().to_string())
                {
                    push_unique(&mut declared, &rename.rename.unraw().to_string());
                }
            }
            if declared.len() == before {
                break;
            }
        }
        Self {
            externs: extern_crates(),
            declared,
        }
    }
}

/// One single-name `use super::X as Y;` / `use crate::X;` import.
#[derive(Clone)]
struct InheritedName {
    /// `X`, the name in the parent or the crate root.
    source: String,
    /// `Y` (`X` without a rename), the name this module binds.
    local: String,
    /// Whether it comes from the crate root (`crate::`) rather than the parent.
    from_root: bool,
    /// Whether the import sits under an undecided `#[cfg]` (see
    /// [`CronImports::conditional_foreign`]); only a `cron` local name uses it.
    conditional: bool,
}

vespera_core::record!(InheritedName {
    source: "source" required,
    local: "local" required,
    from_root: "from_root" required,
    conditional: "conditional" required,
});

/// Records a single-name import of the parent's (or, with `parent_or_root`
/// `Some(true)`, the crate root's) `source` bound as `local`.
fn inherit_name(
    out: &mut CronImports,
    source: &str,
    local: &str,
    parent_or_root: Option<bool>,
    conditional: bool,
) {
    out.inherited_names.push(InheritedName {
        source: source.to_owned(),
        local: local.to_owned(),
        from_root: parent_or_root == Some(true),
        conditional,
    });
}

/// A module's effective `use` state, as a glob or an explicit import of a child
/// module inherits it: whether its bare `cron` is another crate's (see
/// [`CronImports::foreign`]) and the imports in effect.
#[derive(Clone, Copy)]
pub(super) struct Inherited<'a> {
    pub(super) foreign: bool,
    pub(super) imports: &'a CronImports,
}

/// The effective `use` state of a module the walked tree declares, owned, so a
/// glob can take it from the module it names (see `module_index`).
#[derive(Clone, Default)]
pub(super) struct Effective {
    pub(super) foreign: bool,
    pub(super) imports: CronImports,
}

impl Effective {
    pub(super) fn inherited(&self) -> Inherited<'_> {
        Inherited {
            foreign: self.foreign,
            imports: &self.imports,
        }
    }
}

impl CronImports {
    /// The `use <path>::*;` globs of this module that name a path of this crate
    /// (see the field).
    pub(super) fn path_globs(&self) -> &[Vec<String>] {
        &self.path_globs
    }

    /// Records an explicit `cron` import with a path root (`use <root>::cron;`,
    /// `use <root>::job as cron;`). It is stored as a rename whose local name is
    /// `cron`, and [`CronImports::inheriting`] decides it for every root by the
    /// root's alias state, whatever the `--extern` list says: a root that is an
    /// alias of the vespera crate (`use vespera::{self as v}; use v::cron;`, or
    /// inherited through `use super::v;`) is vespera's even though no `--extern`
    /// list shows it (R65-MR5-L1, R66-MR5-L1). A root-less import binds nothing.
    fn note_explicit_cron_path(
        &mut self,
        root: Option<&syn::Ident>,
        depth: usize,
        foreign: bool,
        conditional: bool,
    ) {
        if let Some(root) = root {
            self.cron_renames.push(CronRename {
                root: root.unraw().to_string(),
                local: "cron".to_owned(),
                deep: depth > 1,
                foreign,
                conditional,
            });
        }
    }

    /// Whether a bare `#[cron]` in this module is another crate's attribute.
    /// An explicit `cron` import shadows a glob, so it decides: vespera's when
    /// it is rooted at `vespera`, `crate`, `self` or `super`, whatever the
    /// globs bring in. Without one, a `cron` a glob brings in decides (a foreign
    /// extern glob, or a glob of a walked module whose bare `cron` is foreign,
    /// folded into `foreign_glob` by [`CronImports::inheriting`]). A
    /// `use super::cron;` / `use crate::cron;` decides by the parent's or the
    /// root's state (`parent`, `root`).
    pub(super) fn foreign(&self, parent: bool, root: bool) -> bool {
        if self.explicit_foreign {
            return true;
        }
        if self.explicit_vespera {
            return false;
        }
        if self.conditional_foreign {
            return true;
        }
        match self.inherited_cron {
            Some(true) => root,
            Some(false) => parent,
            None => self.foreign_glob,
        }
    }

    /// The imports in effect in this module: its own, plus what each of its
    /// path globs (`globs`, resolved by `module_index`) brings in, except a name
    /// this module's own `use` items bind. A glob's foreign state is folded into
    /// `foreign_glob`; its aliases join the inherited ones. A module without
    /// globs sees only its own.
    pub(super) fn inheriting(
        &self,
        parent: Inherited<'_>,
        root: Inherited<'_>,
        globs: &[Effective],
    ) -> Self {
        let mut effective = self.clone();
        effective.inherits_vespera_cron = self
            .inherited_cron
            .is_some_and(|from_root| !(if from_root { root } else { parent }).foreign);
        for glob in globs {
            effective.foreign_glob |= glob.foreign;
            extend_unbound(
                &mut effective.cron_aliases,
                &glob.imports.cron_aliases,
                &self.bound,
            );
            extend_unbound(
                &mut effective.crate_aliases,
                &glob.imports.crate_aliases,
                &self.bound,
            );
            extend_unbound(
                &mut effective.foreign_crate_aliases,
                &glob.imports.foreign_crate_aliases,
                &self.bound,
            );
        }
        // An explicit single-name import is not shadowed by a glob: `use
        // super::job;` binds the parent's `job` alias of vespera's `cron`
        // (round-45 R45-MR5-M1), and `use super::cron as job;` binds the
        // parent's bare `cron` under that name when it is vespera's.
        for name in &self.inherited_names {
            let source = if name.from_root { root } else { parent };
            if name.source == "cron" {
                if !source.foreign && name.local != "cron" {
                    push_unique(&mut effective.cron_aliases, &name.local);
                }
            } else if name.local == "cron" {
                // `use super::job as cron;` is an explicit `cron` import of
                // the parent's `job`: vespera's when that is a vespera alias,
                // else not (another crate's, or no cron macro at all). An
                // undecided gate makes it foreign only when nothing else decides
                // (the same rule as the `rename.local == "cron"` arm of `inheriting`).
                if source.imports.cron_aliases.contains(&name.source) {
                    effective.explicit_vespera = true;
                } else if name.conditional {
                    effective.conditional_foreign = true;
                } else {
                    effective.explicit_foreign = true;
                }
            } else {
                if source.imports.cron_aliases.contains(&name.source) {
                    push_unique(&mut effective.cron_aliases, &name.local);
                }
                if source.imports.crate_aliases.contains(&name.source) {
                    push_unique(&mut effective.crate_aliases, &name.local);
                }
                if source.imports.foreign_crate_aliases.contains(&name.source) {
                    push_unique(&mut effective.foreign_crate_aliases, &name.local);
                }
            }
        }
        // `use v::{self as w};` binds the crate under `w` once `v` is the vespera
        // crate or an alias of it, and `use v as w;` binds `w` to whatever `v`
        // names (a foreign alias stays foreign). Aliases chain through each other
        // whatever the source order (rustc accepts `use v::{self as w};` before
        // the `use vespera::{self as v};` it needs), so resolve them to a fixed
        // point before the cron renames read them (R60-MR5-L1, R65-MR5-L1).
        loop {
            let before = effective.crate_aliases.len() + effective.foreign_crate_aliases.len();
            for (root, local) in &self.crate_renames {
                if root == "vespera" || effective.crate_aliases.contains(root) {
                    push_unique(&mut effective.crate_aliases, local);
                }
                if effective.foreign_crate_aliases.contains(root) {
                    push_unique(&mut effective.foreign_crate_aliases, local);
                }
            }
            for (source, local) in &self.module_renames {
                if source == "vespera" || effective.crate_aliases.contains(source) {
                    push_unique(&mut effective.crate_aliases, local);
                }
                if effective.foreign_crate_aliases.contains(source) {
                    push_unique(&mut effective.foreign_crate_aliases, local);
                }
            }
            if effective.crate_aliases.len() + effective.foreign_crate_aliases.len() == before {
                break;
            }
        }
        // `use v::cron as job;` binds vespera's `cron` when `v` is the vespera
        // crate or an alias of it (own or inherited), but not a deeper path
        // through one (`vespera::inner::cron`); any other root binds it unless it
        // is another crate's.
        for rename in &self.cron_renames {
            let vespera_path =
                rename.root == "vespera" || effective.crate_aliases.contains(&rename.root);
            // A vespera path is never foreign, whatever `--extern` or the no-extern
            // heuristic says about its root (R66-MR5-L1).
            let foreign_root = !vespera_path
                && (rename.foreign || effective.foreign_crate_aliases.contains(&rename.root));
            if rename.local == "cron" {
                // `use v::cron;` / `use v::job as cron;` is an explicit `cron`
                // import (it shadows the globs), vespera's or another crate's by
                // the same root test. A foreign one under an undecided gate only
                // makes the bare form foreign when nothing else decides it.
                if !foreign_root {
                    effective.explicit_vespera = true;
                } else if rename.conditional {
                    effective.conditional_foreign = true;
                } else {
                    effective.explicit_foreign = true;
                }
                continue;
            }
            let is_cron = if vespera_path {
                !rename.deep
            } else {
                !foreign_root
            };
            if is_cron {
                push_unique(&mut effective.cron_aliases, &rename.local);
            }
        }
        effective
    }

    /// Whether this module binds its own bare `cron` to vespera's macro through
    /// an explicit import (`use vespera::cron;`, `pub use vespera::cron;`, or a
    /// re-export of the parent's or root's vespera `cron`, `pub use super::cron;`),
    /// rather than only under another name (`use vespera::cron as job;`). A
    /// `#[module::cron]` through a crate-local module needs this (see
    /// `ModuleIndex::claims_module_cron`).
    pub(super) fn binds_vespera_cron(&self) -> bool {
        self.explicit_vespera || self.inherits_vespera_cron
    }

    /// Whether `name` is a local name of vespera's `cron` in this module (see
    /// `cron_aliases`), own or inherited.
    pub(super) fn is_cron_alias(&self, name: &str) -> bool {
        self.cron_aliases.iter().any(|alias| alias == name)
    }

    /// Whether a path spelled `segments` names vespera's `cron` here: `cron`
    /// (or an alias of it), or `vespera::cron` (or `<alias of the vespera
    /// crate>::cron`). An alias is recognised only where this module's `use`
    /// items (or the globs it inherits) bind it, so a `job` bound to another
    /// crate's `cron` is not a job.
    pub(super) fn is_cron_segments(&self, segments: &[String]) -> bool {
        match segments {
            [name] => name == "cron" || self.cron_aliases.contains(name),
            [krate, name] => {
                name == "cron" && (krate == "vespera" || self.crate_aliases.contains(krate))
            }
            _ => false,
        }
    }
}

/// The bare form `#[X]` that `#[self::X]` (or `#[crate::X]` in the crate root)
/// names in the module the fn is in: the module's own `use` items decide it
/// exactly as they decide a bare attribute (R95-MR5-L2). Any other spelling is
/// returned as written.
pub(super) fn in_module_form(segments: &[String], at_root: bool) -> &[String] {
    match segments {
        [first, _] if first == "self" || (at_root && first == "crate") => &segments[1..],
        _ => segments,
    }
}

/// Appends each name of `inherited` that `own` lacks and `bound` does not
/// shadow.
fn extend_unbound(own: &mut Vec<String>, inherited: &[String], bound: &[String]) {
    for name in inherited {
        if !bound.contains(name) {
            push_unique(own, name);
        }
    }
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}

/// `Some(false)` for a direct child of `super` (`use super::X;`), `Some(true)`
/// for one of `crate` (`use crate::X;`), `None` for anything else.
fn parent_or_root(root: Option<&syn::Ident>, depth: usize) -> Option<bool> {
    match root.filter(|_| depth == 1)?.unraw().to_string().as_str() {
        "super" => Some(false),
        "crate" => Some(true),
        _ => None,
    }
}

/// Whether the first segment `root` of a use path names another crate: one the
/// compiler was given as an `--extern` crate other than vespera. A local module,
/// `crate` / `self` / `super`, or a name that is no extern is this crate's
/// (R50-MR5-M1: the walk cannot follow a local re-export, so it is not foreign).
///
/// With no `--extern` list at all (rust-analyzer's long-lived proc-macro server,
/// whose argv has none) nothing tells the crates apart, so the pre-R50 rule
/// decides: a first segment this module neither declares (nor aliases vespera
/// as) nor spells `vespera` / `crate` / `self` / `super` is another crate's
/// (R51-MR5-L2).
fn names_foreign_crate(root: &syn::Ident, scope: &NameScope) -> bool {
    let root = root.unraw().to_string();
    if scope.externs.is_empty() {
        return !matches!(root.as_str(), "vespera" | "crate" | "self" | "super")
            && !scope.declared.contains(&root);
    }
    scope
        .externs
        .get(&root)
        .is_some_and(|krate| krate != "vespera")
}

/// `use other as v;` / `use other::{self as v};` / `use other::sub as v;`:
/// `v` is a module of another crate (R54-MR5-L1). `under_root` is whether the
/// tree has a path root, and `foreign` whether that root names another crate.
fn note_foreign_alias(
    tree: &syn::UseTree,
    under_root: bool,
    foreign: bool,
    scope: &NameScope,
    out: &mut CronImports,
) {
    let syn::UseTree::Rename(rename) = tree else {
        return;
    };
    let names_foreign = if under_root {
        foreign
    } else {
        names_foreign_crate(&rename.ident, scope)
    };
    if names_foreign {
        out.foreign_crate_aliases
            .push(rename.rename.unraw().to_string());
    }
}

// `depth` counts the path segments above `tree`: 1 is a direct child of
// the first segment (`vespera::cron as job` or `vespera::{cron as job}`).
// `segments` is the path above `tree` (its first entry is `root`).
fn collect(
    tree: &syn::UseTree,
    root: Option<&syn::Ident>,
    segments: &[String],
    depth: usize,
    conditional: bool,
    scope: &NameScope,
    out: &mut CronImports,
) {
    let foreign = root.is_some_and(|root| names_foreign_crate(root, scope));
    note_foreign_alias(tree, root.is_some(), foreign, scope, out);
    // `use <root>::{self as cron};` binds a module (type namespace), not the
    // macro: it takes the module-alias arms only, never the `cron` arms.
    let module_self =
        matches!(tree, syn::UseTree::Rename(rename) if rename.ident.unraw() == "self");
    let bound = match tree {
        syn::UseTree::Name(name) => Some(name.ident.unraw().to_string()),
        syn::UseTree::Rename(rename) => Some(rename.rename.unraw().to_string()),
        _ => None,
    };
    out.bound.extend(bound);
    // `use super::X;` / `use crate::X;` (a direct child of the parent or the
    // crate root): `Some(from_root)`.
    let from_parent_or_root = parent_or_root(root, depth);
    match tree {
        syn::UseTree::Path(path) => {
            let mut prefix = segments.to_vec();
            prefix.push(path.ident.unraw().to_string());
            collect(
                &path.tree,
                root.or(Some(&path.ident)),
                &prefix,
                depth + 1,
                conditional,
                scope,
                out,
            );
        }
        syn::UseTree::Name(name)
            if name.ident.unraw() == "cron" && from_parent_or_root.is_some() =>
        {
            out.inherited_cron = from_parent_or_root;
        }
        syn::UseTree::Rename(rename)
            if !module_self && rename.rename.unraw() == "cron" && from_parent_or_root.is_some() =>
        {
            if rename.ident.unraw() == "cron" {
                out.inherited_cron = from_parent_or_root;
            } else {
                // `use super::job as cron;` / `use crate::job as cron;` is
                // still an explicit `cron` import, which shadows the globs
                // (R46-MR5-M1). Which macro it binds is the parent's or the
                // root's `job`, so it is resolved in `inheriting`.
                let source = rename.ident.unraw().to_string();
                inherit_name(out, &source, "cron", from_parent_or_root, conditional);
            }
        }
        syn::UseTree::Name(name) if from_parent_or_root.is_some() => {
            let name = name.ident.unraw().to_string();
            inherit_name(out, &name, &name, from_parent_or_root, conditional);
        }
        syn::UseTree::Rename(rename) if !module_self && from_parent_or_root.is_some() => {
            let source = rename.ident.unraw().to_string();
            let local = rename.rename.unraw().to_string();
            inherit_name(out, &source, &local, from_parent_or_root, conditional);
        }
        // `use <root>::cron;` / `use <root>::job as cron;`: an explicit `cron`
        // import whose root is vespera, a local module, or a crate alias. A
        // foreign root is recorded now (conditional or not); the other roots are
        // recorded as a `cron` rename and decided in `inheriting`, since an alias
        // of another crate inherited through `use super::v;` looks local here.
        syn::UseTree::Name(name) if name.ident.unraw() == "cron" => {
            out.note_explicit_cron_path(root, depth, foreign, conditional);
        }
        syn::UseTree::Rename(rename) if !module_self && rename.rename.unraw() == "cron" => {
            out.note_explicit_cron_path(root, depth, foreign, conditional);
        }
        // `use <root>::cron as job;`: recorded for any path with a root, and
        // `inheriting` decides it (R51-MR5-L1, R53-MR5-L1), since an alias of
        // vespera inherited through `use super::v;` looks foreign in this module.
        syn::UseTree::Rename(rename) if rename.ident.unraw() == "cron" && root.is_some() => {
            out.cron_renames.push(CronRename {
                root: root.map_or_else(String::new, |root| root.unraw().to_string()),
                local: rename.rename.unraw().to_string(),
                deep: depth > 1,
                foreign,
                conditional,
            });
        }
        // `use <root>::{self as v};`: the vespera crate under `v` when `<root>` is
        // vespera or one of its aliases, decided in `inheriting` (R53-MR5-L2).
        syn::UseTree::Rename(rename) if rename.ident.unraw() == "self" && depth == 1 => {
            let root = root.map_or_else(String::new, |root| root.unraw().to_string());
            out.crate_renames
                .push((root, rename.rename.unraw().to_string()));
        }
        syn::UseTree::Rename(rename) if rename.ident.unraw() == "vespera" && root.is_none() => {
            out.crate_aliases.push(rename.rename.unraw().to_string());
        }
        // `use <src> as <local>;`: `local` is whatever `src` names (resolved in
        // `inheriting`, so `use vespera as v; use v as w;` chains).
        syn::UseTree::Rename(rename) if root.is_none() => {
            out.module_renames.push((
                rename.ident.unraw().to_string(),
                rename.rename.unraw().to_string(),
            ));
        }
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                collect(tree, root, segments, depth, conditional, scope, out);
            }
        }
        // A glob of another crate brings in its `cron` (`foreign_glob`). Any
        // other glob (`crate::a::*`, `super::super::*`, `self::x::*`, a local
        // module's `prelude::*`, or vespera's own) names a module of this
        // crate, or nothing; the walked tree decides what it brings in
        // (`module_index`), so the path is recorded and resolved later.
        syn::UseTree::Glob(_) => {
            if foreign {
                out.foreign_glob = true;
            } else {
                out.path_globs.push(segments.to_vec());
            }
        }
        _ => {}
    }
}

/// The `use` state of one module: `all` holds every `use` item (what the
/// module's own items see, its private imports included), `public` only the
/// items visible outside the module (what a glob of it from another module
/// brings in, see `module_index`).
#[derive(Clone, Default)]
pub(super) struct ModuleImports {
    pub(super) all: CronImports,
    pub(super) public: CronImports,
}

vespera_core::record!(ModuleImports {
    all: "all" required,
    public: "public" required,
});

/// Whether a `use` item is visible outside its own module, so a glob of the
/// module from elsewhere brings it in. `pub` and the restricted forms
/// (`pub(crate)`, `pub(super)`, `pub(in path)`) count as visible: deciding a
/// restricted path cheaply is not possible, so it is kept. `pub(self)` and an
/// item with no visibility are private.
fn is_exported(vis: &syn::Visibility) -> bool {
    match vis {
        syn::Visibility::Inherited => false,
        syn::Visibility::Restricted(restricted) => !restricted.path.is_ident("self"),
        syn::Visibility::Public(_) => true,
    }
}

/// The [`ModuleImports`] of `items` (the `use` items of one module).
pub(super) fn cron_imports(items: &[syn::Item]) -> ModuleImports {
    let scope = NameScope::of(items);
    let mut imports = ModuleImports::default();
    for item in items {
        // A `use` compiled out by a statically false gate binds nothing.
        if let syn::Item::Use(item) = item
            && !compiled_out(&item.attrs)
        {
            let conditional = undecided_cfg(&item.attrs);
            collect(
                &item.tree,
                None,
                &[],
                0,
                conditional,
                &scope,
                &mut imports.all,
            );
            if is_exported(&item.vis) {
                collect(
                    &item.tree,
                    None,
                    &[],
                    0,
                    conditional,
                    &scope,
                    &mut imports.public,
                );
            }
        }
    }
    // A renamed vespera dependency (`v = { package = "vespera" }`) is in the
    // extern prelude of every module, so `#[v::cron(..)]` names vespera's cron
    // with no `use` item; a local binding of the same name shadows it.
    for (name, krate) in &scope.externs {
        if krate == "vespera" && !imports.all.bound.contains(name) {
            push_unique(&mut imports.all.crate_aliases, name);
        }
    }
    imports
}
