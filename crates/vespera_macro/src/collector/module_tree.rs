//! The `mod` chain of each route file in the route folder, read off the
//! declarations that load it.
//!
//! [`ModuleTable::new`] walks the declarations from the folder's own declarers
//! (`<folder>/mod.rs`, and `<folder>.rs` beside the folder) with rustc's
//! directory rules: a by-name `mod x;` loads `<dir>/x.rs` or `<dir>/x/mod.rs`,
//! where `<dir>` is the directory its declarer's children sit in; a `#[path]`
//! is relative to the directory of the file declaring it, and the file it names
//! owns the directory it sits in for its own `mod`s. Every declaration is
//! followed wherever its `#[path]` leads, so a route file loaded through a
//! `#[path]` declared in a file of another directory (`routes/admin.rs`
//! declaring `#[path = "helpers/x.rs"] mod x;`) is the module `routes::admin::x`,
//! whatever its own directory is. Inline `mod name { .. }` blocks are walked
//! too: their `mod`s load files under `<dir>/name/` (or the `#[path]` of the
//! block), carrying the block's own `#[cfg(..)]` chain. Only `mod` items of a
//! declarer's top level and of such blocks count.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use quote::ToTokens;

use super::module_scope::{cfg_predicates, parse_cfg_attr_args, sibling_rs_file};
use crate::{
    file_utils::file_to_segments,
    schema_macro::{
        cfg_eval::{Predicate, statically_active, statically_false},
        file_cache,
    },
};

/// One `mod` declaration on the way to a route file: the Rust name it is
/// declared under and its own `#[cfg(..)]` predicates.
#[derive(Clone)]
struct Step {
    name: String,
    cfgs: Vec<String>,
}

/// The `mod` chains that load each route file of a folder, by the route file's
/// segments relative to the folder. A chain is every declaration from the
/// folder's declarers down to the file, in order; a file several declarations
/// load (cfg-disjoint twins) has several chains.
pub(super) struct ModuleTable {
    by_segments: HashMap<Vec<String>, Vec<Vec<Step>>>,
}

impl ModuleTable {
    /// The table of the route folder `folder_path`.
    pub(super) fn new(folder_path: &Path) -> Self {
        let folder = fold_dots(folder_path);
        let mut walk = Walk {
            folder: &folder,
            by_segments: HashMap::new(),
            chain: Vec::new(),
            on_path: HashSet::new(),
        };
        walk.declarer(&folder.join("mod.rs"), &folder);
        walk.declarer(&sibling_rs_file(&folder), &folder);
        Self {
            by_segments: walk.by_segments,
        }
    }

    /// The names the route file with `segments` (relative to the folder) is
    /// called through: each module as its declaration names it (a `#[path]`
    /// module by its declaration), a segment no declaration loads keeping its
    /// own name.
    pub(super) fn declared_segments(&self, segments: &[String]) -> Vec<String> {
        self.resolve(segments).0
    }

    /// The `#[cfg(..)]` predicates (token text, ANDed) under which the route
    /// file with `segments` is part of the crate: none when an ungated
    /// declaration loads it.
    pub(super) fn cfg_predicates(&self, segments: &[String]) -> Vec<String> {
        self.resolve(segments).1
    }

    /// The two call paths (`a::b`) of the route file `segments` when its
    /// cfg-gated declarations name it differently: `#[cfg(unix)]
    /// #[path = "users_impl.rs"] mod users;` beside `#[cfg(not(unix))] mod
    /// users_impl;` loads one file under two names, and no single call path is
    /// right on both platforms. An ungated declaration loads the file in every
    /// build under its own name, so it is the call path and nothing conflicts
    /// (`pub mod shared;` beside an ungated `#[path]` twin).
    pub(super) fn name_conflict(&self, segments: &[String]) -> Option<(String, String)> {
        let (_, chains) = self.loaded_chains(segments)?;
        if chains.iter().any(|chain| ungated(chain)) {
            return None;
        }
        let call_path = |chain: &[Step]| {
            chain
                .iter()
                .map(|step| step.name.as_str())
                .collect::<Vec<_>>()
                .join("::")
        };
        let first = call_path(chains.first()?);
        let other = chains
            .iter()
            .map(|chain| call_path(chain))
            .find(|path| *path != first)?;
        Some((first, other))
    }

    /// A hash of the whole table: the route-cache key covers it, so an edit to
    /// a declaration outside the folder (a `#[path]` declarer under `src/`)
    /// that changes a route file's module chain or predicates invalidates the
    /// cached router, even though no fingerprinted file changed.
    pub(super) fn digest(&self) -> u64 {
        let mut entries: Vec<(&Vec<String>, &Vec<Vec<Step>>)> = self.by_segments.iter().collect();
        entries.sort_unstable_by(|left, right| left.0.cmp(right.0));
        let mut hasher = DefaultHasher::new();
        for (segments, chains) in entries {
            segments.hash(&mut hasher);
            chains.len().hash(&mut hasher);
            for chain in chains {
                chain.len().hash(&mut hasher);
                for step in chain {
                    step.name.hash(&mut hasher);
                    step.cfgs.hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    /// The longest leading run of `segments` some declaration loads (the file
    /// itself, or the module above it) with the chains loading it.
    fn loaded_chains(&self, segments: &[String]) -> Option<(usize, &Vec<Vec<Step>>)> {
        (1..=segments.len()).rev().find_map(|depth| {
            self.by_segments
                .get(&segments[..depth])
                .map(|chains| (depth, chains))
        })
    }

    /// The call-path names and the predicates of the route file `segments`.
    fn resolve(&self, segments: &[String]) -> (Vec<String>, Vec<String>) {
        // The rest of `segments` past the loaded run keep their own names. They
        // sit inside the loaded module (a file no `mod` names under a gated
        // module is still that module's child), so they carry its predicates:
        // a route file the walk cannot see is compiled out with its parent.
        let Some((depth, chains)) = self.loaded_chains(segments) else {
            return (segments.to_vec(), Vec::new());
        };
        // The call path is an ungated chain's name when one exists (it loads
        // the file in every build), else the first chain's.
        let chain = chains
            .iter()
            .find(|chain| ungated(chain))
            .unwrap_or(&chains[0]);
        let mut names: Vec<String> = chain.iter().map(|step| step.name.clone()).collect();
        names.extend_from_slice(&segments[depth..]);
        let per_chain: Vec<Vec<String>> = chains
            .iter()
            .map(|chain| {
                chain
                    .iter()
                    .flat_map(|step| step.cfgs.iter().cloned())
                    .collect()
            })
            .collect();
        (names, declared_cfg(&per_chain))
    }
}

/// The walk of [`ModuleTable::new`].
struct Walk<'a> {
    folder: &'a Path,
    by_segments: HashMap<Vec<String>, Vec<Vec<Step>>>,
    /// The declarations from the folder's declarers down to the one being read.
    chain: Vec<Step>,
    /// The declaring files on the current chain: a `#[path]` cycle ends there.
    on_path: HashSet<PathBuf>,
}

impl Walk<'_> {
    /// Reads the `mod`s `declarer` declares, whose children sit in `children_dir`.
    fn declarer(&mut self, declarer: &Path, children_dir: &Path) {
        if !self.on_path.insert(declarer.to_path_buf()) {
            return;
        }
        let dir = declarer.parent().unwrap_or(children_dir);
        for module in declared_mods(declarer) {
            self.module(dir, children_dir, &module);
        }
        self.on_path.remove(declarer);
    }

    /// One `mod` of a declarer whose `mod`s sit in `dir` (a `#[path]` is
    /// relative to it) and whose by-name children sit in `children_dir`: the
    /// chain through it is recorded under the segments of the route file it
    /// loads, then the files it loads are read. A `#[path]` that names no
    /// route file segment (`mod.rs` of the folder, or an empty value) loads the
    /// module by its own name, as without one.
    fn module(&mut self, dir: &Path, children_dir: &Path, module: &DeclaredMod) {
        if let Some(content) = &module.inline {
            // An inline block loads no file itself: its `mod`s sit in the
            // directory it names (`#[path]`, else `<children_dir>/<name>`).
            let inline_dir = module
                .path
                .as_deref()
                .filter(|path| !path.is_empty())
                .map_or_else(
                    || children_dir.join(&module.name),
                    |path| fold_dots(&dir.join(path)),
                );
            self.chain.push(Step {
                name: module.name.clone(),
                cfgs: module.cfgs.clone(),
            });
            for inner in content {
                self.module(&inline_dir, &inline_dir, inner);
            }
            self.chain.pop();
            return;
        }
        let by_path = module
            .path
            .as_deref()
            .filter(|path| !path.is_empty())
            .map(|path| fold_dots(&dir.join(path)))
            .filter(|file| self.segments(file) != Some(Vec::new()));
        let (segments, loads) = by_path.map_or_else(
            || self.by_name(children_dir, &module.name),
            |file| self.loaded_file(file),
        );
        self.chain.push(Step {
            name: module.name.clone(),
            cfgs: module.cfgs.clone(),
        });
        if let Some(segments) = segments.filter(|segments| !segments.is_empty()) {
            self.by_segments
                .entry(segments)
                .or_default()
                .push(self.chain.clone());
        }
        for (file, children) in loads {
            self.declarer(&file, &children);
        }
        self.chain.pop();
    }

    /// The route-file segments and the files a `mod` loads by a `#[path]` of
    /// `file`, each with the directory its own `mod`s sit in.
    fn loaded_file(&self, file: PathBuf) -> (Option<Vec<String>>, Vec<(PathBuf, PathBuf)>) {
        let children = file.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        (self.segments(&file), vec![(file, children)])
    }

    /// The by-name `mod name;` of a declarer whose children sit in
    /// `children_dir`: the route-file segments and both files it may load
    /// (`<name>.rs` or `<name>/mod.rs`, each with the directory `<name>/`).
    fn by_name(
        &self,
        children_dir: &Path,
        name: &str,
    ) -> (Option<Vec<String>>, Vec<(PathBuf, PathBuf)>) {
        let base = children_dir.join(name);
        (
            self.segments(&base),
            vec![
                (sibling_rs_file(&base), base.clone()),
                (base.join("mod.rs"), base),
            ],
        )
    }

    /// The route-file segments of `file` relative to the folder, `None` when it
    /// lies outside the folder (it is never a route file).
    fn segments(&self, file: &Path) -> Option<Vec<String>> {
        file.strip_prefix(self.folder)
            .ok()
            .map(|relative| file_to_segments(relative, Path::new("")))
    }
}

/// A chain no `#[cfg(..)]` gates: it loads the file in every build.
fn ungated(chain: &[Step]) -> bool {
    chain.iter().all(|step| step.cfgs.is_empty())
}

/// The predicates under which the `mod` declarations of one module load it,
/// one list per chain (each chain's predicates are ANDed). An ungated chain
/// loads the module in every build, so nothing gates it. Cfg-disjoint twins
/// are ORed (only one of them is compiled per build): `#[cfg(unix)] mod m;`
/// beside `#[cfg(not(unix))] mod m;` is `any(all(unix), all(not(unix)))`.
fn declared_cfg(chains: &[Vec<String>]) -> Vec<String> {
    if chains.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    match chains {
        [single] => single.clone(),
        many => {
            let twins: Vec<String> = many
                .iter()
                .map(|cfgs| format!("all({})", cfgs.join(", ")))
                .collect();
            vec![format!("any({})", twins.join(", "))]
        }
    }
}

/// One `mod` a declarer makes: the Rust name it is declared under, its
/// `#[path]` literal (`None` without one), its `#[cfg(..)]` predicates and,
/// for an inline `mod name { .. }` block, the `mod`s inside it.
#[derive(Clone)]
struct DeclaredMod {
    name: String,
    path: Option<String>,
    cfgs: Vec<String>,
    inline: Option<Vec<Self>>,
}

/// A declarer's top-level `mod`s (none when the file does not parse).
#[derive(Clone, Default)]
struct Declared(Vec<DeclaredMod>);

/// The top-level `mod`s of `declarer`, read once per file version
/// (`file_cache::derived`). A file that does not exist declares none.
fn declared_mods(declarer: &Path) -> Vec<DeclaredMod> {
    file_cache::derived(declarer, |content| {
        Declared(
            syn::parse_file(content)
                .map(|file| {
                    // The declarer's own inner `#![cfg(..)]` gates every `mod`
                    // it declares, as an outer `#[cfg(..)]` on each would.
                    let inner = cfg_predicates(&file.attrs);
                    let mut mods = declared_items(&file.items);
                    for module in &mut mods {
                        module.cfgs.extend(inner.iter().cloned());
                    }
                    mods
                })
                .unwrap_or_default(),
        )
    })
    .map(|declared| declared.0.clone())
    .unwrap_or_default()
}

/// The `mod` items among `items`, each with the `mod`s of its inline block.
fn declared_items(items: &[syn::Item]) -> Vec<DeclaredMod> {
    items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(module) => Some(declared_variants(module)),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The declarations one `mod` item makes. A `#[path]` (direct, or a
/// `cfg_attr(p, path = ..)`) loads the file its path names. A `cfg_attr` whose
/// `p` is statically decided contributes its path or nothing; an undecided `p`
/// makes the two declarations the cfg-disjoint twins `#[cfg(p)] #[path]` and
/// `#[cfg(not(p))]` would: the file under the path while `p` holds, the file
/// under its own name otherwise (R71-MR1-L1).
fn declared_variants(module: &syn::ItemMod) -> Vec<DeclaredMod> {
    let name = crate::parser::strip_raw_prefix_owned(module.ident.to_string());
    let cfgs = cfg_predicates(&module.attrs);
    let inline = module
        .content
        .as_ref()
        .map(|(_, content)| declared_items(content));
    let declare = |path: Option<String>, cfgs: Vec<String>| DeclaredMod {
        name: name.clone(),
        path,
        cfgs,
        inline: inline.clone(),
    };
    if module.attrs.iter().any(|attr| attr.path().is_ident("path")) {
        return vec![declare(declared_path(module), cfgs)];
    }
    match conditional_path(module) {
        Some((predicate, path)) if statically_active(&predicate) => {
            vec![declare(Some(path), cfgs)]
        }
        Some((predicate, path)) if !statically_false(&predicate) => {
            let text = predicate.to_token_stream().to_string();
            vec![
                declare(Some(path), [cfgs.clone(), vec![text.clone()]].concat()),
                declare(None, [cfgs, vec![format!("not({text})")]].concat()),
            ]
        }
        _ => vec![declare(None, cfgs)],
    }
}

/// The `(predicate, path)` of the first `cfg_attr(predicate, path = "..")` of
/// `module`.
fn conditional_path(module: &syn::ItemMod) -> Option<(Predicate, String)> {
    module.attrs.iter().find_map(|attr| {
        if !attr.path().is_ident("cfg_attr") {
            return None;
        }
        let (predicate, metas) = attr
            .meta
            .require_list()
            .ok()?
            .parse_args_with(parse_cfg_attr_args)
            .ok()?;
        let path = metas.iter().find_map(|meta| match meta {
            syn::Meta::NameValue(named) if named.path.is_ident("path") => {
                literal_string(&named.value)
            }
            _ => None,
        })?;
        Some((predicate, path))
    })
}

/// The string literal value of `expr`.
fn literal_string(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(value),
            ..
        }) => Some(value.value()),
        _ => None,
    }
}

/// The literal `#[path = ".."]` of a `mod` declaration, if it has one.
fn declared_path(module: &syn::ItemMod) -> Option<String> {
    module
        .attrs
        .iter()
        .find(|attr| attr.path().is_ident("path"))
        .and_then(|attr| attr.meta.require_name_value().ok())
        .and_then(|named| literal_string(&named.value))
}

/// `path` with its `.` and `..` components folded away (no filesystem access).
fn fold_dots(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

#[cfg(test)]
mod tests;
