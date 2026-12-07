//! The bare-name lookup of the call-site scan (sidecar of `map_leaf`, R104-MLF-1,
//! R104-MLF-2, R105-1, R105-2, R105-3): the one rule every question about a name a
//! derive sees is answered by. Rustc resolves a bare name from the innermost scope
//! outward: in each scope an explicit `use` / `extern crate` binding or an item of
//! the name decides it; else the scope's globs (not an ancestor's, see
//! `is_ancestor_glob`) may bind it, and within one scope the globs are unordered
//! (rustc gives them equal precedence). A scope whose globs do not bind the name
//! blocks the outer scopes: the walk stops there, it does not fall through to them. A
//! scope with no glob either leaves the name to the next outer scope. The walk ends at
//! the derive's named module, since a `mod` item does not see the names of the scopes
//! it sits in.
//!
//! A crate glob (`use crate::models::*;`) is followed when its module is declared with
//! a body in this file: the module decides the name as the derive's scope would (R111-A).
//! A glob that cannot be followed (another file, an external crate) gives no decision,
//! so the name is not exempt and its assertion stays.

use super::use_tree::{alias_target, crate_rooted, glob_target, is_ancestor_glob};
use super::{Binding, UseCollector};

/// A name decided by an explicit binding of the scope (see [`UseCollector::decide`]).
type ExplicitFn<'a, T> = dyn Fn(&[String], &Binding) -> Option<T> + 'a;
/// A name decided by a glob, given the glob's scope and path (see [`UseCollector::decide`]).
type GlobFn<'a, T> = dyn Fn(&[String], &[String]) -> Option<T> + 'a;
/// A name decided by an external glob, given its path (see [`UseCollector::decide_followed`]).
type ExternalFn<'a, T> = dyn Fn(&[String]) -> Option<T> + 'a;

/// How many globs deep [`UseCollector::followed`] reads (a module's own globs).
const GLOB_DEPTH: usize = 8;

/// The name an explicit binding binds and the leaf it brings (`use a::Map as J;`
/// binds `J` to `Map`); `None` for a glob.
pub(super) fn explicit_names(binding: &Binding) -> Option<(&str, &str)> {
    match binding {
        Binding::Name(name) => Some((name, name)),
        Binding::Rename { name, alias } => Some((alias, name)),
        Binding::Glob => None,
    }
}

/// Whether an explicit `Map` binding at `path` is serde_json's `Map`: the leaf is
/// `Map` under the bound name `Map`, and the path reaches serde_json (or one of its
/// crate aliases in `serde`) without being rooted at this crate.
pub(super) fn is_serde_map(path: &[String], binding: &Binding, serde: &[&str]) -> bool {
    matches!(explicit_names(binding), Some(("Map", "Map")))
        && !crate_rooted(path)
        && path.iter().any(|segment| serde.contains(&segment.as_str()))
}

/// Whether the path is an external serde_json / SeaORM one (not rooted at this crate).
pub(super) fn json_external(path: &[String]) -> bool {
    !crate_rooted(path)
        && path
            .iter()
            .any(|segment| segment == "sea_orm" || segment == "serde_json")
}

/// Whether an explicit binding at `path` is SeaORM's `JsonValue` (or serde_json's
/// `Value` renamed to it): the bound name is `JsonValue`, the leaf `JsonValue` or
/// `Value`, and the path is external.
pub(super) fn is_json_value_import(path: &[String], binding: &Binding) -> bool {
    matches!(
        explicit_names(binding),
        Some(("JsonValue", "JsonValue" | "Value"))
    ) && json_external(path)
}

/// Whether a glob at `path` may bring SeaORM's `JsonValue`: a SeaORM glob that is
/// not rooted at this crate (the globs a `use sea_orm::*;` / `use sea_orm::prelude::*;`
/// names).
pub(super) fn sea_orm_glob(path: &[String]) -> bool {
    !crate_rooted(path) && path.iter().any(|segment| segment == "sea_orm")
}

/// Whether a glob at `path` is a serde_json one (`use serde_json::*;`, not rooted at
/// this crate).
pub(super) fn serde_json_glob(path: &[String]) -> bool {
    !crate_rooted(path) && path.iter().any(|segment| segment == "serde_json")
}

/// Whether an explicit binding is a rename that targets an external crate or a
/// `std` / `core` item (the renames [`UseCollector::crate_aliases`] can apply).
fn is_alias_rename(path: &[String], binding: &Binding) -> bool {
    !crate_rooted(path)
        && matches!(binding, Binding::Rename { name, .. } if alias_target(path, name).is_some())
}

impl UseCollector {
    /// The decision the derive's `scopes` make on `name` (outermost first, as
    /// [`chain`] builds them): the innermost scope that binds it decides. Its first
    /// explicit binding is read by `explicit`, an item of the scope gives no decision,
    /// and its globs are read by `glob` (given the glob's scope and its path), of which
    /// the first one that gives a decision wins (the globs of one scope are unordered).
    /// A scope whose globs give none blocks the name from the scopes further out (R105-1,
    /// R104-MLF-2). `None` when no scope binds it, or the binding gives no decision.
    ///
    /// [`chain`]: super::use_tree::chain
    fn decide<T>(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: &ExplicitFn<'_, T>,
        glob: &GlobFn<'_, T>,
    ) -> Option<T> {
        for scope in scopes.iter().rev() {
            let found = self.bindings.iter().find(|(_, binding, binding_scope)| {
                binding_scope == scope
                    && explicit_names(binding).is_some_and(|(bound, _)| bound == name)
            });
            if let Some((path, binding, _)) = found {
                return explicit(path.as_slice(), binding);
            }
            if self.declares(scope, name) {
                return None;
            }
            let globs: Vec<&[String]> = self
                .bindings
                .iter()
                .filter(|(path, binding, binding_scope)| {
                    binding_scope == scope
                        && matches!(binding, Binding::Glob)
                        && !is_ancestor_glob(scope, path)
                })
                .map(|(path, _, _)| path.as_slice())
                .collect();
            if !globs.is_empty() {
                return globs.into_iter().find_map(|path| glob(scope, path));
            }
        }
        None
    }

    /// [`Self::decide`] for a name whose exempt source is an explicit import or a glob
    /// of an external crate (`external`: serde_json's `Map` / SeaORM's `JsonValue`). A
    /// crate glob is followed when its module is declared with a body in this file (see
    /// [`Self::followed`]); one that cannot be followed gives no decision, so the name is
    /// not exempt and its assertion stays (R111-A: when unknown, assert).
    fn decide_followed<T>(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: &ExplicitFn<'_, T>,
        external: &ExternalFn<'_, T>,
    ) -> Option<T> {
        self.decide(scopes, name, explicit, &|scope, path| {
            external(path)
                .or_else(|| self.followed(scope, path, name, explicit, external, GLOB_DEPTH))
        })
    }

    /// The decision the glob `path` written in `glob_scope` gives on `name`, read from
    /// its module when that module is declared with a body in this file (`mod models {
    /// .. }`, an inline `mod` of a block included). The module is decided as a derive
    /// scope would be (its own explicit bindings, items and globs), with its globs
    /// followed up to `depth` levels. `None` when the module is in another file or an
    /// external crate, or binds the name nothing decisive.
    fn followed<T>(
        &self,
        glob_scope: &[String],
        path: &[String],
        name: &str,
        explicit: &ExplicitFn<'_, T>,
        external: &ExternalFn<'_, T>,
        depth: usize,
    ) -> Option<T> {
        if depth == 0 {
            return None;
        }
        let target = glob_target(glob_scope, path)?;
        if !self.inline_modules.contains(&target) {
            return None;
        }
        self.decide(
            std::slice::from_ref(&target),
            name,
            explicit,
            &|scope, path| {
                external(path)
                    .or_else(|| self.followed(scope, path, name, explicit, external, depth - 1))
            },
        )
    }

    /// The `(alias, target)` pairs of the renames that bind a serde_json, an
    /// `--extern` crate or a `std` / `core` item. The target is the crate name,
    /// or the whole `std::time` style path of a `std` / `core` item (`use
    /// std::time as st;` gives `("st", "std::time")`). A path rooted at `crate` /
    /// `self` / `super` names a module of this crate, never an external one.
    /// An alias a nearer scope declares or imports under the same name is shadowed
    /// (R104-MLF-2), so it is left out (see [`Self::binds_alias`]).
    ///
    /// `None` (a file-wide view) reads every rename, and only the rename's own
    /// module's item of the alias drops it.
    pub(super) fn crate_aliases(&self, scopes: Option<&[Vec<String>]>) -> Vec<(String, String)> {
        self.visible_bindings(scopes)
            .filter_map(|(path, binding, scope)| match binding {
                Binding::Rename { name, alias } if !crate_rooted(path) => {
                    let bound = scopes.map_or_else(
                        || !self.declares(scope, alias),
                        |scopes| self.binds_alias(scopes, alias, binding),
                    );
                    bound
                        .then(|| alias_target(path, name))
                        .flatten()
                        .map(|target| (alias.clone(), target))
                }
                _ => None,
            })
            .collect()
    }

    /// Whether the explicit binding `binding` is the one `alias` resolves to in
    /// `scopes`. In the innermost scope that declares the alias, imports it or holds a
    /// glob that may bind it, an item or a glob of the scope shadows it (also a `cfg`
    /// twin's item, as before R104; a glob, as rustc resolves a name from the innermost
    /// scope first, R111-C). Otherwise the first explicit binding of the alias that
    /// targets an external crate or a std / core item wins, so a `cfg` twin pair applies
    /// the one that is an alias target (R105-3). Globs do not shadow an alias in an
    /// outer scope (they carry no alias names; see `inherited_aliases`).
    fn binds_alias(&self, scopes: &[Vec<String>], alias: &str, binding: &Binding) -> bool {
        scopes
            .iter()
            .rev()
            .find_map(|scope| {
                if self.declares(scope, alias) {
                    return Some(false);
                }
                let explicit: Vec<&(Vec<String>, Binding, Vec<String>)> = self
                    .bindings
                    .iter()
                    .filter(|(_, found, binding_scope)| {
                        binding_scope == scope
                            && explicit_names(found).is_some_and(|(bound, _)| bound == alias)
                    })
                    .collect();
                if explicit.is_empty() {
                    let glob = self.bindings.iter().any(|(path, found, binding_scope)| {
                        binding_scope == scope
                            && matches!(found, Binding::Glob)
                            && !is_ancestor_glob(scope, path)
                    });
                    return glob.then_some(false);
                }
                Some(
                    explicit
                        .into_iter()
                        .find(|(path, found, _)| is_alias_rename(path, found))
                        .is_some_and(|(_, found, _)| std::ptr::eq(found, binding)),
                )
            })
            .unwrap_or(false)
    }

    /// The serde_json crate's names in the chain: `serde_json` and the aliases a
    /// visible `use serde_json as sj;` / `extern crate serde_json as sj;` gives it.
    /// `None` reads the whole file.
    pub(super) fn serde_crate_names<'a>(
        &'a self,
        scopes: Option<&'a [Vec<String>]>,
    ) -> Vec<&'a str> {
        let mut names = vec!["serde_json"];
        names.extend(self.visible_bindings(scopes).filter_map(
            |(path, binding, _)| match binding {
                Binding::Rename { name, alias } if name == "serde_json" && !crate_rooted(path) => {
                    Some(alias.as_str())
                }
                _ => None,
            },
        ));
        names
    }

    /// Whether the bare `Map` of the derive's `scopes` is serde_json's by a decided
    /// binding: an explicit serde_json `Map`, a serde_json glob that the innermost
    /// binding scope holds, or a crate glob whose followed module brings serde_json's
    /// `Map` (see [`Self::decide_followed`]).
    fn map_decided(&self, scopes: &[Vec<String>]) -> bool {
        let serde = self.serde_crate_names(Some(scopes));
        self.decide_followed(
            scopes,
            "Map",
            &|path, binding| is_serde_map(path, binding, &serde).then_some(()),
            &|path| serde_json_glob(path).then_some(()),
        )
        .is_some()
    }

    /// Whether the file may bind the name `Map` to serde_json's.
    ///
    /// The decision is the derive's [`Self::map_decided`] one: a crate glob is followed
    /// to its module in this file, and one that cannot be followed (a module in another
    /// file, an external crate) does not exempt the bare `Map`, whose `Schema` assertion
    /// then stays (R111-A). A rename to another name (`use serde_json::Map as Json;`)
    /// does not count: that spelling is not the bare `Map` leaf, while a same-name rename
    /// (`use serde_json::Map as Map;`) binds it and does. A crate alias (`use serde_json
    /// as sj;`, `extern crate serde_json as sj;`) makes a `sj::Map` import a serde_json
    /// one. A glob of an ancestor module is inherited, not the module's own, so it does
    /// not count. A file-wide view (`None`, a macro-expanded derive) reads every binding.
    pub(super) fn imports_serde_json_map(&self, scopes: Option<&[Vec<String>]>) -> bool {
        scopes.map_or_else(
            || {
                let serde = self.serde_crate_names(None);
                self.bindings
                    .iter()
                    .any(|(path, binding, scope)| match binding {
                        Binding::Glob => !is_ancestor_glob(scope, path),
                        _ => is_serde_map(path, binding, &serde),
                    })
            },
            |scopes| self.map_decided(scopes),
        )
    }

    /// Whether the derive's bare `Map` is serde_json's through a binding that
    /// `resolve_file_aliases` pre-resolves to `vespera::serde_json::Map`: an explicit
    /// serde_json `Map`, or a serde_json glob the innermost binding scope holds (or a
    /// followed crate glob that brings it). A nearer glob of another crate may bring its
    /// own `Map`, which would shadow the serde_json one that is further out: vespera cannot
    /// tell, so the name is left bare (R104-MLF-2). A serde_json glob that shares its scope
    /// with a glob of the other crate is pre-resolved all the same: the globs of one scope
    /// are unordered (R105-1), so the serde_json one decides the name (R106-MLF-2).
    pub(super) fn binds_bare_map(&self, scopes: &[Vec<String>]) -> bool {
        self.map_decided(scopes)
    }

    /// Whether the file may bind the bare `JsonValue` to SeaORM's alias of
    /// `serde_json::Value`: the resolution is an explicit SeaORM / serde_json
    /// `JsonValue` (or a `Value` renamed to it), or a SeaORM glob, or a crate glob whose
    /// followed module brings it (see [`Self::decide_followed`]; a glob that cannot be
    /// followed does not, R111-A). A user `JsonValue` imported from a module of this
    /// crate, or declared by the scope, is not the alias.
    pub(super) fn imports_json_value(&self, scopes: Option<&[Vec<String>]>) -> bool {
        scopes.map_or_else(
            || {
                self.bindings
                    .iter()
                    .any(|(path, binding, scope)| match binding {
                        Binding::Glob => !is_ancestor_glob(scope, path),
                        _ => is_json_value_import(path, binding),
                    })
            },
            |scopes| {
                self.decide_followed(
                    scopes,
                    "JsonValue",
                    &|path, binding| is_json_value_import(path, binding).then_some(()),
                    &|path| sea_orm_glob(path).then_some(()),
                )
                .is_some()
            },
        )
    }

    /// The full path a bare `JsonValue` of the derive's `scopes` stands for, when the
    /// innermost binding scope holds an explicit SeaORM / serde_json `JsonValue` (or
    /// `Value` renamed to it) or a SeaORM glob (R102-SCOPE-1, R102-SCHEMA-2). An
    /// explicit `JsonValue` of any other source, or an item of the scope named
    /// `JsonValue`, gives no target (`None`), as does a glob that is not SeaORM's (or
    /// followed to one), and a SeaORM glob that shares its scope with a glob of another
    /// crate still targets SeaORM's `JsonValue`: the globs of one scope are unordered, so
    /// the SeaORM one decides the name (R105-1, R106-MLF-2).
    pub(super) fn bare_json_value_target(&self, scopes: &[Vec<String>]) -> Option<syn::Path> {
        let target = self.decide_followed(
            scopes,
            "JsonValue",
            &|path, binding| {
                let (_, leaf) = explicit_names(binding)?;
                is_json_value_import(path, binding).then(|| format!("{}::{leaf}", path.join("::")))
            },
            &|path| sea_orm_glob(path).then(|| format!("{}::JsonValue", path.join("::"))),
        )?;
        syn::parse_str(&target).ok()
    }

    /// The renamed spellings the derive's `scopes` decide to be an exempt item, as
    /// `(bound name, full path)`: `use serde_json::Map as M;` (or `{Map as M}`, or
    /// `serde_json::map::Map as M`) gives `M` the path `vespera::serde_json::Map`,
    /// `use serde_json::Value as V;` gives `V` `vespera::serde_json::Value`, and
    /// `use sea_orm::JsonValue as J;` gives `J` the path it is imported from. Each name is
    /// decided by [`Self::decide_followed`], the same innermost-first rule the bare `Map` /
    /// `JsonValue` use. A name whose binding is not exempt, or that a
    /// nearer scope shadows, gives no target. The bare `Map` / `JsonValue` / `Value` names
    /// are not listed: their own rules apply to them.
    pub(super) fn renamed_exempt_leaves(&self, scopes: &[Vec<String>]) -> Vec<(String, syn::Path)> {
        let serde = self.serde_crate_names(Some(scopes));
        renamed_names(self)
            .into_iter()
            .filter_map(|name| {
                let target = self.decide_followed(
                    scopes,
                    name,
                    &|path, binding| exempt_target(path, binding, &serde),
                    &|_| None,
                )?;
                syn::parse_str::<syn::Path>(&target)
                    .ok()
                    .map(|path| (name.to_owned(), path))
            })
            .collect()
    }
}

/// The alias names of the file's renamed imports (`M` for `use serde_json::Map as M;`),
/// without the bare `Map` / `JsonValue` / `Value` names, sorted and deduplicated (see
/// [`UseCollector::renamed_exempt_leaves`]). Every rename of the file is a candidate, not
/// only the derive's: a rename of an inline module that a glob of the derive's scopes
/// brings in (`mod models { pub use serde_json::Map as M; }` with `use models::*;`) is
/// decided through that glob, and one no scope reaches decides to nothing.
pub(super) fn renamed_names(collector: &UseCollector) -> Vec<&str> {
    let mut names: Vec<&str> = collector
        .bindings
        .iter()
        .filter_map(|(_, binding, _)| match binding {
            Binding::Rename { alias, .. }
                if !matches!(alias.as_str(), "Map" | "JsonValue" | "Value") =>
            {
                Some(alias.as_str())
            }
            _ => None,
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The full path an explicit binding of a renamed exempt item stands for, given the
/// serde_json crate names `serde` (see [`UseCollector::renamed_exempt_leaves`]): a
/// `Map` / `Value` of serde_json (not rooted at this crate) becomes the vespera
/// re-export, a `JsonValue` of an external serde_json / SeaORM path its own path.
pub(super) fn exempt_target(path: &[String], binding: &Binding, serde: &[&str]) -> Option<String> {
    let (_, leaf) = explicit_names(binding)?;
    let from_serde =
        !crate_rooted(path) && path.iter().any(|segment| serde.contains(&segment.as_str()));
    match leaf {
        "Map" if from_serde => Some("vespera::serde_json::Map".to_owned()),
        "Value" if from_serde => Some("vespera::serde_json::Value".to_owned()),
        "JsonValue" if json_external(path) => Some(format!("{}::JsonValue", path.join("::"))),
        _ => None,
    }
}
