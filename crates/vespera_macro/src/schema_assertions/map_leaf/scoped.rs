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

use super::use_tree::{alias_target, crate_rooted, is_ancestor_glob};
use super::{Binding, UseCollector};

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
fn json_external(path: &[String]) -> bool {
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
    /// and its globs are read by `glob`, of which the first one that gives a decision
    /// wins (the globs of one scope are unordered). A scope whose globs give none
    /// blocks the name from the scopes further out (R105-1, R104-MLF-2). `None` when
    /// no scope binds it, or the binding gives no decision.
    ///
    /// [`chain`]: super::use_tree::chain
    fn decide<T>(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: impl Fn(&[String], &Binding) -> Option<T>,
        glob: impl Fn(&[String]) -> Option<T>,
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
                return globs.into_iter().find_map(&glob);
            }
        }
        None
    }

    /// Whether `name` is left to the lenient reading of a glob (a prelude may
    /// re-export it through one the scanner cannot follow): no explicit import or item
    /// of the name in the `scopes`, a glob of them that is not an ancestor's, and no
    /// `external` glob (serde_json's `Map` / SeaORM's `JsonValue`, which
    /// [`Self::decide`] follows). A name the chain also binds by an explicit import
    /// beside such a glob is undecided, and its assertion stays (R105-2).
    fn lenient_glob_only(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        external: impl Fn(&[String]) -> bool,
    ) -> bool {
        let named = scopes.iter().any(|scope| self.declares(scope, name))
            || self.visible_bindings(Some(scopes)).any(|(_, binding, _)| {
                explicit_names(binding).is_some_and(|(bound, _)| bound == name)
            });
        if named {
            return false;
        }
        let globs: Vec<&[String]> = self
            .visible_bindings(Some(scopes))
            .filter(|(path, binding, scope)| {
                matches!(binding, Binding::Glob) && !is_ancestor_glob(scope, path)
            })
            .map(|(path, _, _)| path.as_slice())
            .collect();
        !globs.is_empty() && !globs.iter().any(|path| external(path))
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
    /// `scopes`. In the innermost scope that declares the alias or imports it, an
    /// item of the scope shadows it (also a `cfg` twin's item, as before R104), and
    /// otherwise the first explicit binding of the alias that targets an external
    /// crate or a std / core item wins, so a `cfg` twin pair applies the one that
    /// is an alias target (R105-3). Globs do not shadow an alias (they carry no alias
    /// names; see `inherited_aliases`).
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
                (!explicit.is_empty()).then(|| {
                    explicit
                        .into_iter()
                        .find(|(path, found, _)| is_alias_rename(path, found))
                        .is_some_and(|(_, found, _)| std::ptr::eq(found, binding))
                })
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
    /// binding: an explicit serde_json `Map`, or a serde_json glob that the innermost
    /// binding scope holds.
    fn map_decided(&self, scopes: &[Vec<String>]) -> bool {
        let serde = self.serde_crate_names(Some(scopes));
        self.decide(
            scopes,
            "Map",
            |path, binding| is_serde_map(path, binding, &serde).then_some(()),
            |path| serde_json_glob(path).then_some(()),
        )
        .is_some()
    }

    /// Whether the file may bind the name `Map` to serde_json's.
    ///
    /// A glob (`use x::*;`) counts: a prelude re-exports `Map` through one that
    /// the scanner cannot follow, so globs stay lenient, unless the module shadows
    /// the name (see [`Self::lenient_glob_only`]). A rename to another name
    /// (`use serde_json::Map as Json;`) does not count: that spelling is not the
    /// bare `Map` leaf, while a same-name rename (`use serde_json::Map as Map;`)
    /// binds it and does. A crate alias (`use serde_json as sj;`, `extern crate
    /// serde_json as sj;`) makes a `sj::Map` import a serde_json one. A glob of an
    /// ancestor module is inherited, not the module's own, so it does not count.
    /// A file-wide view (`None`, a macro-expanded derive) reads every binding.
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
            |scopes| {
                self.map_decided(scopes) || self.lenient_glob_only(scopes, "Map", serde_json_glob)
            },
        )
    }

    /// Whether the derive's bare `Map` is serde_json's through a binding that
    /// `resolve_file_aliases` pre-resolves to `vespera::serde_json::Map`: an explicit
    /// serde_json `Map`, or a serde_json glob the innermost binding scope holds. A
    /// nearer glob of another crate may bring its own `Map`, which would shadow the
    /// serde_json one that is further out: vespera cannot tell, so the name is left
    /// bare (R104-MLF-2). A serde_json glob that shares its scope with a glob of the
    /// other crate is pre-resolved all the same: the globs of one scope are unordered
    /// (R105-1), so the serde_json one decides the name (R106-MLF-2).
    pub(super) fn binds_bare_map(&self, scopes: &[Vec<String>]) -> bool {
        self.map_decided(scopes)
    }

    /// Whether the file may bind the bare `JsonValue` to SeaORM's alias of
    /// `serde_json::Value`: the resolution is an explicit SeaORM / serde_json
    /// `JsonValue` (or a `Value` renamed to it), or a glob (lenient, as for `Map`,
    /// but not an ancestor's glob). A user `JsonValue` imported from a module of this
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
                self.decide(
                    scopes,
                    "JsonValue",
                    |path, binding| is_json_value_import(path, binding).then_some(()),
                    |path| sea_orm_glob(path).then_some(()),
                )
                .is_some()
                    || self.lenient_glob_only(scopes, "JsonValue", sea_orm_glob)
            },
        )
    }

    /// The full path a bare `JsonValue` of the derive's `scopes` stands for, when the
    /// innermost binding scope holds an explicit SeaORM / serde_json `JsonValue` (or
    /// `Value` renamed to it) or a SeaORM glob (R102-SCOPE-1, R102-SCHEMA-2). An
    /// explicit `JsonValue` of any other source, or an item of the scope named
    /// `JsonValue`, gives no target (`None`), as does a glob that is not SeaORM's,
    /// and a SeaORM glob that shares its scope with a glob of another crate still
    /// targets SeaORM's `JsonValue`: the globs of one scope are unordered, so the SeaORM
    /// one decides the name (R105-1, R106-MLF-2).
    pub(super) fn bare_json_value_target(&self, scopes: &[Vec<String>]) -> Option<syn::Path> {
        let target = self.decide(
            scopes,
            "JsonValue",
            |path, binding| {
                let (_, leaf) = explicit_names(binding)?;
                is_json_value_import(path, binding).then(|| format!("{}::{leaf}", path.join("::")))
            },
            |path| sea_orm_glob(path).then(|| format!("{}::JsonValue", path.join("::"))),
        )?;
        syn::parse_str(&target).ok()
    }
}
