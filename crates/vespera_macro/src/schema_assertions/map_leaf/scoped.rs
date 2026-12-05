//! The bare-name lookup of the call-site scan (sidecar of `map_leaf`, R104-MLF-1,
//! R104-MLF-2): the one rule every question about a name a derive sees is answered
//! by. Rustc resolves a bare name from the innermost scope outward: in each scope an
//! explicit `use` / `extern crate` binding or an item of the name wins; else the
//! scope's globs (not an ancestor's, see `is_ancestor_glob`) may bind it; else the
//! next outer scope. The walk ends at the derive's named module, since a `mod` item
//! does not see the names of the scopes it sits in.

use super::use_tree::{alias_target, crate_rooted, is_ancestor_glob};
use super::{Binding, UseCollector};

/// What a name binds in the scope chain of a derive (see [`UseCollector::resolve`]).
pub(super) enum Bound<'a> {
    /// An explicit `use` / `extern crate` binding the name (`binding`, written at `path`).
    Explicit {
        path: &'a [String],
        binding: &'a Binding,
    },
    /// An item the scope declares under the name.
    Item,
    /// A glob (`use path::*;`) of the scope that may bind the name.
    Glob(&'a [String]),
}

/// The name an explicit binding binds and the leaf it brings (`use a::Map as J;`
/// binds `J` to `Map`); `None` for a glob.
fn explicit_names(binding: &Binding) -> Option<(&str, &str)> {
    match binding {
        Binding::Name(name) => Some((name, name)),
        Binding::Rename { name, alias } => Some((alias, name)),
        Binding::Glob => None,
    }
}

/// Whether an explicit `Map` binding at `path` is serde_json's `Map`: the leaf is
/// `Map` under the bound name `Map`, and the path reaches serde_json (or one of its
/// crate aliases in `serde`) without being rooted at this crate.
fn is_serde_map(path: &[String], binding: &Binding, serde: &[&str]) -> bool {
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
fn is_json_value_import(path: &[String], binding: &Binding) -> bool {
    matches!(
        explicit_names(binding),
        Some(("JsonValue", "JsonValue" | "Value"))
    ) && json_external(path)
}

/// Whether a glob at `path` may bring SeaORM's `JsonValue`: a SeaORM glob that is
/// not rooted at this crate (the globs a `use sea_orm::*;` / `use sea_orm::prelude::*;`
/// names).
fn sea_orm_glob(path: &[String]) -> bool {
    !crate_rooted(path) && path.iter().any(|segment| segment == "sea_orm")
}

/// Whether a glob at `path` is a serde_json one (`use serde_json::*;`, not rooted at
/// this crate).
fn serde_json_glob(path: &[String]) -> bool {
    !crate_rooted(path) && path.iter().any(|segment| segment == "serde_json")
}

impl UseCollector {
    /// What `name` binds in the derive's `scopes` (outermost first, as [`chain`]
    /// builds them): the first scope, walking from the innermost, that binds it,
    /// with its explicit binding first, then its item, then its globs. `glob_counts`
    /// says which globs may bind the name (the others are skipped, as if they did not
    /// name it). `None` when no scope of the chain binds it.
    ///
    /// [`chain`]: super::use_tree::chain
    pub(super) fn resolve<'a>(
        &'a self,
        scopes: &[Vec<String>],
        name: &str,
        glob_counts: impl Fn(&[String]) -> bool,
    ) -> Option<Bound<'a>> {
        for scope in scopes.iter().rev() {
            let here = || {
                self.bindings
                    .iter()
                    .filter(move |(_, _, binding_scope)| binding_scope == scope)
            };
            if let Some((path, binding, _)) = here().find(|(_, binding, _)| {
                explicit_names(binding).is_some_and(|(bound, _)| bound == name)
            }) {
                return Some(Bound::Explicit {
                    path: path.as_slice(),
                    binding,
                });
            }
            if self.declares(scope, name) {
                return Some(Bound::Item);
            }
            if let Some((path, _, _)) = here().find(|(path, binding, _)| {
                matches!(binding, Binding::Glob)
                    && !is_ancestor_glob(scope, path)
                    && glob_counts(path.as_slice())
            }) {
                return Some(Bound::Glob(path.as_slice()));
            }
        }
        None
    }

    /// Whether the explicit binding `binding` is the one `alias` resolves to in
    /// `scopes`: no nearer item or import of the alias shadows it. Globs do not
    /// shadow an alias (they carry no alias names; see `inherited_aliases`).
    fn binds_alias(&self, scopes: &[Vec<String>], alias: &str, binding: &Binding) -> bool {
        matches!(
            self.resolve(scopes, alias, |_| false),
            Some(Bound::Explicit { binding: found, .. }) if std::ptr::eq(found, binding)
        )
    }

    /// The serde_json crate's names in the chain: `serde_json` and the aliases a
    /// visible `use serde_json as sj;` / `extern crate serde_json as sj;` gives it.
    /// `None` reads the whole file.
    fn serde_crate_names<'a>(&'a self, scopes: Option<&'a [Vec<String>]>) -> Vec<&'a str> {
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

    /// The `(alias, target)` pairs of the renames that bind a serde_json, an
    /// `--extern` crate or a `std` / `core` item. The target is the crate name,
    /// or the whole `std::time` style path of a `std` / `core` item (`use
    /// std::time as st;` gives `("st", "std::time")`). A path rooted at `crate` /
    /// `self` / `super` names a module of this crate, never an external one.
    /// An alias a nearer scope declares or imports under the same name is shadowed
    /// (R104-MLF-2), so it is left out (see [`Self::resolve`]).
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

    /// Whether the bare `Map` the derive sees is serde_json's: its resolution is an
    /// explicit serde_json `Map`, or a glob (lenient: a prelude re-exports `Map`
    /// through one the scanner cannot follow, see [`Self::bare_map_binding`]). A
    /// rename to another name (`use serde_json::Map as Json;`) does not bind `Map`.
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
            |scopes| self.bare_map_binding(scopes, |_| true),
        )
    }

    /// Whether the derive's bare `Map` is serde_json's through a binding that
    /// `resolve_file_aliases` pre-resolves to `vespera::serde_json::Map`: an explicit
    /// serde_json `Map`, or a serde_json glob the walk reaches (a glob of another
    /// crate may bring a user `Map`, whose stored text stays bare). A nearer glob of
    /// another crate may bring its own `Map`, which would shadow the serde_json one
    /// that is further out: vespera cannot tell, so the name is left bare (R104-MLF-2).
    pub(super) fn binds_bare_map(&self, scopes: &[Vec<String>]) -> bool {
        match self.resolve(scopes, "Map", |_| true) {
            Some(Bound::Glob(path)) if !serde_json_glob(path) => false,
            _ => self.bare_map_binding(scopes, serde_json_glob),
        }
    }

    /// Whether the bare `Map` of the `scopes` resolves to serde_json's, with the
    /// globs `glob_counts` admits. An explicit `Map` decides by its path, an item of
    /// the scope never is serde_json's, and a glob that counts is.
    fn bare_map_binding(
        &self,
        scopes: &[Vec<String>],
        glob_counts: impl Fn(&[String]) -> bool,
    ) -> bool {
        let serde = self.serde_crate_names(Some(scopes));
        match self.resolve(scopes, "Map", glob_counts) {
            Some(Bound::Explicit { path, binding }) => is_serde_map(path, binding, &serde),
            Some(Bound::Glob(_)) => true,
            Some(Bound::Item) | None => false,
        }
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
            |scopes| match self.resolve(scopes, "JsonValue", |_| true) {
                Some(Bound::Explicit { path, binding }) => is_json_value_import(path, binding),
                Some(Bound::Glob(_)) => true,
                Some(Bound::Item) | None => false,
            },
        )
    }

    /// The full path a bare `JsonValue` of the derive's `scopes` stands for, when its
    /// resolution is an explicit SeaORM / serde_json `JsonValue` (or `Value`
    /// renamed to it) or a SeaORM glob, which the walk reaches only when no nearer
    /// scope binds or declares the name (R102-SCOPE-1, R102-SCHEMA-2). An explicit
    /// `JsonValue` of any other source, or an item of the scope named `JsonValue`,
    /// gives no target (`None`), as does a glob that is not SeaORM's.
    pub(super) fn bare_json_value_target(&self, scopes: &[Vec<String>]) -> Option<syn::Path> {
        // A nearer glob of another crate may bring its own `JsonValue` (R104-MLF-2): left bare.
        if let Some(Bound::Glob(path)) = self.resolve(scopes, "JsonValue", |_| true)
            && !sea_orm_glob(path)
        {
            return None;
        }
        let target = match self.resolve(scopes, "JsonValue", sea_orm_glob)? {
            Bound::Explicit { path, binding } => {
                let (_, leaf) = explicit_names(binding)?;
                is_json_value_import(path, binding)
                    .then(|| format!("{}::{leaf}", path.join("::")))?
            }
            Bound::Glob(path) => format!("{}::JsonValue", path.join("::")),
            Bound::Item => return None,
        };
        syn::parse_str(&target).ok()
    }
}
