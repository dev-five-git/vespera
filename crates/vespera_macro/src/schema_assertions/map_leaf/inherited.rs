//! The names a derive's module inherits through a glob of an ancestor module
//! (`use super::*;`, `use crate::a::*;`). vespera does not follow them: a glob's
//! names are not written in the derive's module, so a field type that roots one
//! of them is a compile error rather than a schema that silently differs from the
//! one the module means (sidecar of `map_leaf`; R100 owner decision, rule 2).

use std::cell::{LazyCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use syn::Type;
use syn::ext::IdentExt;
use syn::visit::Visit;

use super::scoped::{
    exempt_target, explicit_names, is_json_value_import, is_serde_map, json_external,
    renamed_names, sea_orm_glob, serde_json_glob,
};
use super::use_tree::{alias_target, crate_rooted, glob_target, is_ancestor_glob, module_of};
use super::{
    Binding, Declared, DeriveSite, GLOB_NAME, GatedName, UseCollector, memoized_collector,
};

/// One binding or item of a name a `#[cfg]` pair is read from (see
/// [`UseCollector::undecided_pair`]).
struct Member {
    /// Whether its path is serde_json's / SeaORM's (not rooted at this crate).
    external: bool,
    /// Whether it is `#[cfg]`-gated and undecided.
    gated: bool,
    /// The member as written, for the diagnostic.
    written: String,
    /// The full path it binds (empty for an item).
    target: String,
}

/// One name an ancestor module binds that a glob would bring into the derive's module.
#[derive(Clone)]
pub(in crate::schema_assertions) struct InheritedName {
    /// The name the field type spells (the alias, or the bare `Map` / `JsonValue`).
    pub(super) name: String,
    /// The module that binds it (`[]` for the crate root).
    pub(super) module: Vec<String>,
    /// The `use` as written (`std::collections::BTreeMap as Map`).
    pub(super) import: String,
    /// What the name stands for (`std::collections::BTreeMap`, `serde_json::Map`).
    pub(super) target: String,
    /// Whether the name is decided by an undecided `#[cfg]` (R103-SCOPE-2): `import`
    /// is then the gated item, and the name is refused, not rewritten.
    pub(super) gated: bool,
    /// Whether the gated name is decided by two `#[cfg]`-gated bindings of the same scope
    /// that disagree (a serde_json / SeaORM one and a crate one) rather than by a glob
    /// (R106-MLF-1): `import` is the crate one and `target` the serde_json / SeaORM path.
    pub(super) pair: bool,
    /// Whether the gated name is decided by a gated binding or item that a build without
    /// it reads differently (R108-SCOPE-1): `import` is that binding (or the item
    /// `name`) and `target` its full path, empty for an item.
    pub(super) decider: bool,
}

/// The lazy [`InheritedName`]s of the derive of `site` (read on first use, like
/// [`super::BareImports`]).
pub(in crate::schema_assertions) type InheritedNames =
    LazyCell<Vec<InheritedName>, Box<dyn FnOnce() -> Vec<InheritedName>>>;

/// The lazy [`InheritedNames`] of the derive `site`: none when the file does not
/// place the derive in exactly one module.
pub(in crate::schema_assertions) fn inherited_names(site: DeriveSite) -> InheritedNames {
    LazyCell::new(Box::new(move || call_site_inherited(&site)))
}

fn call_site_inherited(site: &DeriveSite) -> Vec<InheritedName> {
    let file = crate::schema_macro::crate_layout::call_site_file();
    let collector = memoized_collector(file.as_deref());
    let scopes = collector.scopes_of(site).unwrap_or_default();
    collector
        .memo
        .inherited(&scopes, || scopes_inherited(&collector, &scopes))
        .to_vec()
}

/// The [`InheritedName`]s of a derive declared in `scopes` of the file `collector` read.
pub(super) fn scopes_inherited(
    collector: &UseCollector,
    scopes: &[Vec<String>],
) -> Vec<InheritedName> {
    // The derive's module is its innermost scope's module (a block derive sits in one).
    scopes.last().map_or_else(Vec::new, |deepest| {
        collector
            .inherited_aliases(module_of(deepest))
            .into_iter()
            .chain(collector.undecided_glob_names(scopes))
            .collect()
    })
}

/// The answers a file's [`UseCollector`] gives for one set of derive scopes, kept with
/// the collector (so for as long as the file is unchanged, see `memoized_collector`).
/// Each derive of a file asked again, and each answer walks every binding and item of
/// the file: a file of `n` derives was walked `n` times (three times per derive).
#[derive(Default)]
pub(super) struct ScopeMemo {
    inherited: PerScopes<Rc<[InheritedName]>>,
    unrewritten: PerScopes<Rc<HashSet<String>>>,
}

/// One answer per derive scope chain.
type PerScopes<T> = RefCell<HashMap<Vec<Vec<String>>, T>>;

impl ScopeMemo {
    /// The inherited names of `scopes` (`compute` on the first ask).
    pub(super) fn inherited(
        &self,
        scopes: &[Vec<String>],
        compute: impl FnOnce() -> Vec<InheritedName>,
    ) -> Rc<[InheritedName]> {
        if let Some(found) = self.inherited.borrow().get(scopes) {
            return Rc::clone(found);
        }
        let found: Rc<[InheritedName]> = compute().into();
        self.inherited
            .borrow_mut()
            .insert(scopes.to_vec(), Rc::clone(&found));
        found
    }

    /// The names `scopes` leave unrewritten (`compute` on the first ask).
    pub(super) fn unrewritten(
        &self,
        scopes: &[Vec<String>],
        compute: impl FnOnce() -> HashSet<String>,
    ) -> Rc<HashSet<String>> {
        if let Some(found) = self.unrewritten.borrow().get(scopes) {
            return Rc::clone(found);
        }
        let found = Rc::new(compute());
        self.unrewritten
            .borrow_mut()
            .insert(scopes.to_vec(), Rc::clone(&found));
        found
    }
}

impl UseCollector {
    /// The names the module `scope` inherits through its ancestors' globs
    /// (transitively, the first binding of each name wins) that a field could
    /// name: a crate or `std` / `core` alias, a bare `Map` from serde_json and a
    /// bare `JsonValue` from SeaORM / serde_json. A name `scope` binds itself, or
    /// that the ancestor's own module declares, is not inherited.
    pub(super) fn inherited_aliases(&self, scope: &[String]) -> Vec<InheritedName> {
        let mut found: Vec<InheritedName> = Vec::new();
        // Each pending module with the names bound or declared by the modules from
        // `scope` up to it (R101-SCOPE-2: a nearer module shadows the ancestors above it).
        let mut pending: Vec<(Vec<String>, HashSet<&str>)> =
            vec![(scope.to_vec(), self.module_names(scope))];
        while let Some((current, shadow)) = pending.pop() {
            for (path, binding, glob_scope) in &self.bindings {
                if glob_scope != &current || !matches!(binding, Binding::Glob) {
                    continue;
                }
                // A strict ancestor only: the recursion then shortens.
                let Some(target) = glob_target(&current, path) else {
                    continue;
                };
                if target.len() >= current.len() || !current.starts_with(&target) {
                    continue;
                }
                for (path, binding, binding_scope) in &self.bindings {
                    if binding_scope != &target {
                        continue;
                    }
                    if let Some(name) = self.inherited_name(path, binding, &target, &shadow)
                        && !found.iter().any(|known| known.name == name.name)
                    {
                        found.push(name);
                    }
                }
                let mut beyond = shadow.clone();
                beyond.extend(self.module_names(&target));
                pending.push((target, beyond));
            }
        }
        found
    }

    /// The glob-reachable names a `#[cfg]` decides (R103-SCOPE-2, R106-MLF-1): a bare
    /// `Map` a serde_json glob binds, or a bare `JsonValue` a SeaORM glob binds, when
    /// every binding of that name the derive sees is `#[cfg]`-gated and one of them is
    /// not serde_json's own. With no such glob, the same holds for the bindings of the
    /// name that disagree (see [`Self::undecided_pair`]), and for the binding that
    /// decides the name when a build without it reads the name differently
    /// (see [`Self::undecided_decider`]).
    pub(super) fn undecided_glob_names(&self, scopes: &[Vec<String>]) -> Vec<InheritedName> {
        let serde = self.serde_crate_names(Some(scopes));
        let map = self.undecided_name(
            scopes,
            "Map",
            |path, binding| is_serde_map(path, binding, &serde),
            serde_json_glob,
        );
        let json_value =
            self.undecided_name(scopes, "JsonValue", is_json_value_import, sea_orm_glob);
        let aliases = self.undecided_alias_pairs(scopes);
        map.into_iter().chain(json_value).chain(aliases).collect()
    }

    /// The renamed exempt spellings (`use serde_json::Map as M;`, see
    /// [`Self::renamed_exempt_leaves`]) that a `#[cfg]` leaves undecided: the same rules
    /// as the bare `Map` / `JsonValue` ([`Self::undecided_name`]), read for the alias. An
    /// external glob may bind the name as the exempt crate's, a crate glob may bind it as
    /// another item. Such a name is not rewritten, so it keeps its `Schema` assertion:
    /// that fails to compile in a build where rustc reads it as serde_json's, and holds
    /// in one where it is another item, so it is never silently exempt.
    pub(super) fn undecided_renamed_names(&self, scopes: &[Vec<String>]) -> Vec<String> {
        let serde = self.serde_crate_names(Some(scopes));
        renamed_names(self)
            .into_iter()
            .filter(|name| {
                self.undecided_name(
                    scopes,
                    name,
                    |path, binding| exempt_target(path, binding, &serde).is_some(),
                    json_external,
                )
                .is_some()
            })
            .map(str::to_owned)
            .collect()
    }

    /// The renamed names (`use std::collections::BTreeMap as M;`) that a `#[cfg]` pair
    /// binds differently: one of the gated bindings is serde_json's / SeaORM's and another
    /// is not, so a build reads the name as the exempt crate's and another reads it as a
    /// plain item (R111-B). vespera expands the std alias in every build, so the name is
    /// refused instead, as the bare `Map` / `JsonValue` pairs are (see
    /// [`Self::undecided_pair`]). A pair whose readings agree is not refused.
    fn undecided_alias_pairs(&self, scopes: &[Vec<String>]) -> Vec<InheritedName> {
        // The scopes the derive reads, and the ancestor modules its globs reach (a gated
        // `use super::*` brings the parent's gated renames in, R111-B).
        let mut reach: Vec<Vec<String>> = scopes.to_vec();
        reach.extend(self.reached_ancestors(scopes));
        let gated_renames = |external: bool| -> Vec<&GatedName> {
            self.gated
                .iter()
                .filter(|gated| {
                    gated.external == external
                        && !gated.target.is_empty()
                        && gated.name != GLOB_NAME
                        && gated.name != "Map"
                        && gated.name != "JsonValue"
                        && reach.contains(&gated.scope)
                })
                .collect()
        };
        // The exempt readings: the gated external renames, and the ungated ones of the
        // scopes the derive reads (a block's gated std alias over a module's serde rename).
        let mut externals: Vec<(String, String)> = gated_renames(true)
            .into_iter()
            .map(|gated| (gated.name.clone(), gated.target.clone()))
            .collect();
        externals.extend(
            self.bindings
                .iter()
                .filter(|(path, _, scope)| {
                    reach.contains(scope)
                        && !crate_rooted(path)
                        && path
                            .iter()
                            .any(|segment| segment == "serde_json" || segment == "sea_orm")
                })
                .filter_map(|(path, binding, _)| match binding {
                    Binding::Rename { alias, .. } if alias != "Map" && alias != "JsonValue" => {
                        Some((alias.clone(), binding_target(path, binding)))
                    }
                    _ => None,
                }),
        );
        let module = scopes
            .last()
            .map_or_else(Vec::new, |innermost| module_of(innermost).to_vec());
        let mut pairs: Vec<InheritedName> = Vec::new();
        for local in gated_renames(false) {
            if pairs.iter().any(|known| known.name == local.name) {
                continue;
            }
            if let Some((_, target)) = externals.iter().find(|(name, _)| *name == local.name) {
                pairs.push(InheritedName {
                    name: local.name.clone(),
                    module: module.clone(),
                    import: local.written.clone(),
                    target: target.clone(),
                    gated: true,
                    pair: true,
                    decider: false,
                });
            }
        }
        pairs
    }

    /// The undecided [`InheritedName`] of the bare `name` the derive's `scopes` see, if
    /// any. `explicit` tells whether an explicit binding is the exempt one (serde_json's
    /// / SeaORM's) and `glob` whether a glob brings the exempt one. Tried in order: the
    /// glob route (a gated shadow of an exempt glob), the pair route, then the decider
    /// route. A glob route whose shadow is absent falls through to the others
    /// (R108-SCOPE-2: it used to end the name there).
    fn undecided_name(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: impl Fn(&[String], &Binding) -> bool,
        glob: impl Fn(&[String]) -> bool,
    ) -> Option<InheritedName> {
        let glob_path =
            self.visible_bindings(Some(scopes))
                .find_map(|(path, binding, glob_scope)| {
                    (matches!(binding, Binding::Glob)
                        && !is_ancestor_glob(glob_scope, path)
                        && glob(path))
                    .then_some(path)
                });
        let shadow = glob_path.and_then(|glob| {
            self.undecided_shadow(scopes, name).map(|shadow| {
                (
                    shadow.written.clone(),
                    format!("{}::{name}", glob.join("::")),
                )
            })
        });
        let (import, target, pair, decider) = if let Some((import, target)) = shadow {
            (import, target, false, false)
        } else if let Some((import, target)) = self.undecided_pair(scopes, name) {
            (import, target, true, false)
        } else if let Some((import, target)) =
            self.undecided_gated_glob(scopes, name, &explicit, &glob)
        {
            (import, target, false, true)
        } else {
            let (import, target) = self.undecided_decider(scopes, name, &explicit, &glob)?;
            (import, target, false, true)
        };
        Some(InheritedName {
            name: name.to_owned(),
            module: module_of(scopes.last()?).to_vec(),
            import,
            target,
            gated: true,
            pair,
            decider,
        })
    }

    /// The gated glob route (R110-MLF-4): the exempt glob that decides the bare `name`
    /// (a `#[cfg]`-gated `use serde_json::*;` for `Map`, `use sea_orm::*;` for
    /// `JsonValue`) is gated, and another source of the name the derive sees binds it in
    /// some build: a glob that is not exempt, an explicit binding or an item that is not
    /// exempt. A gated exempt glob that is the only source is no refusal. An ungated
    /// explicit binding or item of the name in a scope at or inside the glob's scope
    /// decides the name in every build, so the glob changes no reading (R111-MLF-1). Returns
    /// the glob as written and its full path (`serde_json::Map`).
    fn undecided_gated_glob(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: &impl Fn(&[String], &Binding) -> bool,
        glob: &impl Fn(&[String]) -> bool,
    ) -> Option<(String, String)> {
        let reached = self.reached_ancestors(scopes);
        let visible = |scope: &[String]| {
            scopes.iter().any(|own| own.as_slice() == scope)
                || reached.iter().any(|module| module.as_slice() == scope)
        };
        let gated = self.gated.iter().find(|gated| {
            gated.name == GLOB_NAME
                && visible(gated.scope.as_slice())
                && glob(gated.path.as_slice())
        })?;
        // The innermost scope with an ungated binding or item of the name decides it, as
        // `decide` and `undecided_pair` read the scopes; the glob cannot reach past it.
        let explicit_decider = scopes.iter().rev().find(|scope| {
            self.name_members(scope, name)
                .iter()
                .any(|member| !member.gated)
        });
        if explicit_decider.is_some_and(|scope| scope.starts_with(&gated.scope)) {
            return None;
        }
        let other_glob_or_binding = self.bindings.iter().any(|(path, binding, scope)| {
            visible(scope.as_slice())
                && match binding {
                    Binding::Glob => !glob(path),
                    _ => {
                        explicit_names(binding).is_some_and(|(bound, _)| bound == name)
                            && !explicit(path, binding)
                    }
                }
        });
        let other = other_glob_or_binding
            || self
                .declared
                .iter()
                .any(|item| item.name == name && visible(item.scope.as_slice()));
        other.then(|| {
            (
                gated.written.clone(),
                format!("{}::{name}", gated.path.join("::")),
            )
        })
    }

    /// The decider route (R108-SCOPE-1): the binding or item that decides the bare
    /// `name` in the derive's innermost scope (read as [`Self::decide`] reads it: the
    /// first explicit binding, else an item, and a scope's globs block the outer ones)
    /// is `#[cfg]`-gated and undecided, and a build that drops it reads the name
    /// differently: some other binding, item or glob of the name the derive sees (in its
    /// scopes or an enclosing module) is exempt (serde_json's / SeaORM's) where the decider
    /// is not, or the reverse (see [`Self::differs_in_some_build`]). Returns the decider as
    /// written and its full path (empty for an item).
    fn undecided_decider(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        explicit: &impl Fn(&[String], &Binding) -> bool,
        glob: &impl Fn(&[String]) -> bool,
    ) -> Option<(String, String)> {
        for scope in scopes.iter().rev() {
            let Some(member) = self.name_members(scope, name).into_iter().next() else {
                // A scope whose globs do not bind the name blocks the outer scopes.
                let blocks = self.bindings.iter().any(|(path, binding, binding_scope)| {
                    binding_scope == scope
                        && matches!(binding, Binding::Glob)
                        && !is_ancestor_glob(scope, path)
                });
                if blocks {
                    return None;
                }
                continue;
            };
            if !member.gated {
                return None;
            }
            let exempt = self
                .bindings
                .iter()
                .find(|(_, binding, binding_scope)| {
                    binding_scope == scope
                        && explicit_names(binding).is_some_and(|(bound, _)| bound == name)
                })
                .is_some_and(|(path, binding, _)| explicit(path, binding));
            return self
                .differs_in_some_build(scopes, name, exempt, scope, explicit, glob)
                .then_some((member.written, member.target));
        }
        None
    }

    /// Whether some binding, item or glob of `name` the derive's innermost scope sees
    /// (its own scopes, or an ancestor module it reaches, see
    /// [`Self::reached_ancestors`]) is exempt differently from `exempt`, the decider's own
    /// exemption. An explicit binding or an item beats a glob of the same name, so the
    /// globs count only when no ungated explicit binding or item of the name is visible
    /// in the decider's scope `nearest` or a scope inside it. A scope outside `nearest`
    /// does not shadow a glob of `nearest`: rustc resolves the innermost scope first.
    fn differs_in_some_build(
        &self,
        scopes: &[Vec<String>],
        name: &str,
        exempt: bool,
        nearest: &[String],
        explicit: &impl Fn(&[String], &Binding) -> bool,
        glob: &impl Fn(&[String]) -> bool,
    ) -> bool {
        let reached = self.reached_ancestors(scopes);
        let visible = |scope: &[String]| {
            scopes.iter().any(|own| own.as_slice() == scope)
                || reached.iter().any(|module| module.as_slice() == scope)
        };
        // Whether `scope` is `nearest` or a scope of the derive's chain inside it.
        let inside = |scope: &[String]| {
            let at = scopes.iter().position(|own| own.as_slice() == scope);
            let near = scopes.iter().position(|own| own.as_slice() == nearest);
            matches!((at, near), (Some(at), Some(near)) if at >= near)
        };
        let bound: Vec<&(Vec<String>, Binding, Vec<String>)> = self
            .bindings
            .iter()
            .filter(|(_, binding, scope)| {
                visible(scope.as_slice())
                    && explicit_names(binding).is_some_and(|(bound, _)| bound == name)
            })
            .collect();
        let items: Vec<&Declared> = self
            .declared
            .iter()
            .filter(|item| visible(item.scope.as_slice()) && item.name == name)
            .collect();
        let ungated_shadow = bound.iter().any(|(path, binding, scope)| {
            inside(scope) && !self.is_gated(scope, name, &binding_target(path, binding))
        }) || items
            .iter()
            .any(|item| inside(&item.scope) && !self.is_gated(&item.scope, name, ""));
        let explicit_exempt = bound
            .iter()
            .map(|(path, binding, _)| explicit(path, binding));
        let item_exempt = items.iter().map(|_| false);
        let glob_exempt: Vec<bool> = if ungated_shadow {
            Vec::new()
        } else {
            self.bindings
                .iter()
                .filter(|(path, binding, scope)| {
                    visible(scope.as_slice())
                        && matches!(binding, Binding::Glob)
                        && !is_ancestor_glob(scope, path)
                })
                .map(|(path, _, _)| glob(path))
                .collect()
        };
        explicit_exempt
            .chain(item_exempt)
            .chain(glob_exempt)
            .any(|other| other != exempt)
    }

    /// The strict ancestor modules the derive's scopes reach through a glob of an
    /// ancestor (`use super::*;`, `use crate::a::*;`), transitively (R109-SCOPE-1). A
    /// child module does not see its parent's bindings or items without such a glob, so
    /// only these count as the derive's names. Empty for a derive with no scope.
    fn reached_ancestors(&self, scopes: &[Vec<String>]) -> Vec<Vec<String>> {
        let mut reached: Vec<Vec<String>> = Vec::new();
        let mut pending: Vec<Vec<String>> = scopes
            .last()
            .map(|innermost| module_of(innermost).to_vec())
            .into_iter()
            .collect();
        while let Some(current) = pending.pop() {
            for (path, binding, glob_scope) in &self.bindings {
                let in_reach = glob_scope == &current || scopes.iter().any(|own| own == glob_scope);
                if !matches!(binding, Binding::Glob) || !in_reach {
                    continue;
                }
                if is_ancestor_glob(glob_scope, path)
                    && let Some(target) = glob_target(glob_scope, path)
                    && !reached.contains(&target)
                {
                    reached.push(target.clone());
                    pending.push(target);
                }
            }
        }
        reached
    }

    /// The pair route of [`Self::undecided_glob_names`] (R106-MLF-1): the explicit
    /// bindings and items of `name` that `scopes` see disagree on being serde_json's /
    /// SeaORM's (one external, one not) and one of them is `#[cfg]`-gated, so a build
    /// that drops the gated one decides the name differently from one that keeps it.
    /// Returns the non-external member as written and the external member's full path,
    /// whichever source order they come in. Members that are all ungated are not a
    /// pair (a duplicate name without a cfg does not compile).
    ///
    /// The members are read innermost scope first, as [`Self::decide`] reads them
    /// (R107-MLF-1): the walk stops at the first scope holding an ungated binding or
    /// item of the name, which decides it in every build, so only the members up to
    /// and including that scope count. A scope with gated members alone is read on.
    fn undecided_pair(&self, scopes: &[Vec<String>], name: &str) -> Option<(String, String)> {
        let mut members: Vec<Member> = Vec::new();
        for scope in scopes.iter().rev() {
            let here = self.name_members(scope, name);
            let decides = here.iter().any(|member| !member.gated);
            members.extend(here);
            if decides {
                break;
            }
        }
        let gated = members.iter().any(|member| member.gated);
        let external = members.iter().find(|member| member.external)?;
        let import = members.iter().find(|member| !member.external)?;
        gated.then(|| (import.written.clone(), external.target.clone()))
    }

    /// The members of `name` that the module `scope` itself binds (its explicit
    /// bindings, in source order) and then declares (its items), see
    /// [`Self::undecided_pair`].
    fn name_members(&self, scope: &[String], name: &str) -> Vec<Member> {
        let bindings = self
            .bindings
            .iter()
            .filter(|(_, _, binding_scope)| binding_scope.as_slice() == scope)
            .filter_map(|(path, binding, _)| {
                let (original, leaf) = match binding {
                    Binding::Name(bound) if bound == name => (bound.clone(), bound.clone()),
                    Binding::Rename {
                        name: original,
                        alias,
                    } if alias == name => (original.clone(), format!("{original} as {alias}")),
                    _ => return None,
                };
                let target = path
                    .iter()
                    .cloned()
                    .chain([original])
                    .collect::<Vec<_>>()
                    .join("::");
                Some(Member {
                    external: !crate_rooted(path)
                        && path
                            .iter()
                            .any(|segment| segment == "serde_json" || segment == "sea_orm"),
                    gated: self.is_gated(scope, name, &target),
                    written: format!(
                        "`use {}`",
                        path.iter()
                            .cloned()
                            .chain([leaf])
                            .collect::<Vec<_>>()
                            .join("::")
                    ),
                    target,
                })
            });
        let items = self
            .declared
            .iter()
            .filter(|item| item.name == name && item.scope.as_slice() == scope)
            .map(|item| Member {
                external: false,
                gated: self.is_gated(&item.scope, name, ""),
                written: format!("item `{name}`"),
                target: String::new(),
            });
        bindings.chain(items).collect()
    }

    /// Whether the `#[cfg]`-gated binding or item `name` of the module `scope` (its
    /// full `target`, empty for an item) is recorded as undecided.
    fn is_gated(&self, scope: &[String], name: &str, target: &str) -> bool {
        self.gated.iter().any(|gated| {
            gated.scope.as_slice() == scope && gated.name == name && gated.target == target
        })
    }

    /// The names `module` binds (a `use`, renamed or not) or declares.
    fn module_names(&self, module: &[String]) -> HashSet<&str> {
        self.bindings
            .iter()
            .filter(|(_, _, binding_scope)| binding_scope.as_slice() == module)
            .filter_map(|(_, binding, _)| match binding {
                Binding::Name(name) => Some(name.as_str()),
                Binding::Rename { alias, .. } => Some(alias.as_str()),
                Binding::Glob => None,
            })
            .chain(
                self.declared
                    .iter()
                    .filter(|item| item.scope.as_slice() == module)
                    .map(|item| item.name.as_str()),
            )
            .collect()
    }

    /// The inherited name `binding` (a `use` of the ancestor module `module`)
    /// brings, when a field could name it through a glob.
    fn inherited_name(
        &self,
        path: &[String],
        binding: &Binding,
        module: &[String],
        own: &HashSet<&str>,
    ) -> Option<InheritedName> {
        if crate_rooted(path) {
            return None;
        }
        let (name, bound, alias) = match binding {
            Binding::Rename { name, alias } => (name.as_str(), alias.as_str(), Some(alias)),
            Binding::Name(name) => (name.as_str(), name.as_str(), None),
            Binding::Glob => return None,
        };
        if own.contains(bound) || self.declares(module, bound) {
            return None;
        }
        let through = |krate: &str| path.iter().any(|segment| segment == krate);
        let target = match (alias.and(alias_target(path, name)), bound) {
            (Some(target), _) => target,
            (None, "Map") if through("serde_json") => format!("{}::{name}", path.join("::")),
            (None, "JsonValue") if through("sea_orm") || through("serde_json") => {
                format!("{}::{name}", path.join("::"))
            }
            _ => return None,
        };
        let written = if alias.is_some() && name != bound {
            format!("{}::{name} as {bound}", path.join("::"))
        } else {
            format!("{}::{name}", path.join("::"))
        };
        Some(InheritedName {
            name: bound.to_owned(),
            module: module.to_vec(),
            import: written,
            target,
            gated: false,
            pair: false,
            decider: false,
        })
    }
}

/// The full path an explicit binding binds (`path` then the original name, empty for a
/// glob), the target of a gated binding in [`UseCollector::is_gated`].
fn binding_target(path: &[String], binding: &Binding) -> String {
    let original = explicit_names(binding).map_or("", |(_, leaf)| leaf);
    path.iter()
        .map(String::as_str)
        .chain(std::iter::once(original))
        .collect::<Vec<_>>()
        .join("::")
}

/// The lazy [`InheritedNames`] holding one `(name, target)` pair per entry: the
/// unit-test seam, since a unit test's call site declares no file to read.
#[cfg(test)]
pub(in crate::schema_assertions) fn inherited_names_of(names: &[(&str, &str)]) -> InheritedNames {
    let names: Vec<InheritedName> = names
        .iter()
        .map(|(name, target)| InheritedName {
            name: (*name).to_owned(),
            module: Vec::new(),
            import: format!("{target} as {name}"),
            target: (*target).to_owned(),
            gated: false,
            pair: false,
            decider: false,
        })
        .collect();
    LazyCell::new(Box::new(move || names))
}

/// The compile errors for the inherited names that a type `ty` roots, outside
/// the generic parameters `generics` (a parameter named like a name shadows it).
pub(in crate::schema_assertions) fn inherited_errors(
    ty: &Type,
    generics: &HashSet<String>,
    inherited: &[InheritedName],
) -> Vec<syn::Error> {
    let mut roots = InheritedRoots {
        generics,
        inherited,
        errors: Vec::new(),
    };
    roots.visit_type(ty);
    roots.errors
}

/// Finds each type path whose first segment is an inherited name.
struct InheritedRoots<'a> {
    generics: &'a HashSet<String>,
    inherited: &'a [InheritedName],
    errors: Vec<syn::Error>,
}

impl<'ast> Visit<'ast> for InheritedRoots<'_> {
    fn visit_type_path(&mut self, type_path: &'ast syn::TypePath) {
        if type_path.qself.is_none()
            && type_path.path.leading_colon.is_none()
            && let Some(root) = type_path.path.segments.first()
        {
            let name = root.ident.unraw().to_string();
            if !self.generics.contains(&name)
                && let Some(found) = self.inherited.iter().find(|found| found.name == name)
            {
                let module = if found.module.is_empty() {
                    "the crate root".to_owned()
                } else {
                    format!("module `{}`", found.module.join("::"))
                };
                let message = if found.gated && found.pair {
                    format!(
                        "`{name}` here is bound by `#[cfg]`-gated bindings in {module} that disagree in some builds: {} and `use {}`; vespera does not evaluate cfg, so write the full path of the type you mean, or remove the cfg",
                        found.import, found.target
                    )
                } else if found.gated && found.decider {
                    format!(
                        "`{name}` here is bound by the `#[cfg]`-gated {} in {module}, and another binding or glob of the name may bind it in a build without it; vespera does not evaluate cfg, so write the full path of the type you mean, or remove the cfg",
                        found.import
                    )
                } else if found.gated {
                    format!(
                        "`{name}` here is bound differently across builds: `{}` through a glob, and the `#[cfg]`-gated {} in {module}, may both bind it; vespera does not evaluate cfg, so write the full path of the type you mean, or remove the cfg",
                        found.target, found.import
                    )
                } else {
                    format!(
                        "`{name}` here comes from the glob import of `use {}` in {module}; vespera does not follow aliases through glob imports - write the full path (`{}`) or import it in this module",
                        found.import, found.target
                    )
                };
                self.errors
                    .push(syn::Error::new(root.ident.span(), message));
            }
        }
        syn::visit::visit_type_path(self, type_path);
    }
}
