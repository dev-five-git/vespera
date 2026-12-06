//! The names a derive's module inherits through a glob of an ancestor module
//! (`use super::*;`, `use crate::a::*;`). vespera does not follow them: a glob's
//! names are not written in the derive's module, so a field type that roots one
//! of them is a compile error rather than a schema that silently differs from the
//! one the module means (sidecar of `map_leaf`; R100 owner decision, rule 2).

use std::cell::LazyCell;
use std::collections::HashSet;

use syn::Type;
use syn::ext::IdentExt;
use syn::visit::Visit;

use super::use_tree::{alias_target, crate_rooted, glob_target, is_ancestor_glob, module_of};
use super::{Binding, DeriveSite, UseCollector, memoized_collector};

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
    let file = proc_macro2::Span::call_site().local_file();
    let collector = memoized_collector(file.as_deref());
    let scopes = collector.scopes_of(site).unwrap_or_default();
    // The derive's module is its innermost scope's module (a block derive sits in one).
    scopes.last().map_or_else(Vec::new, |deepest| {
        collector
            .inherited_aliases(module_of(deepest))
            .into_iter()
            .chain(collector.undecided_glob_names(&scopes))
            .collect()
    })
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
    /// name that disagree (see [`Self::undecided_pair`]). vespera does not evaluate the
    /// cfg, so the field is refused.
    pub(super) fn undecided_glob_names(&self, scopes: &[Vec<String>]) -> Vec<InheritedName> {
        [("Map", "serde_json"), ("JsonValue", "sea_orm")]
            .into_iter()
            .filter_map(|(name, krate)| {
                let glob =
                    self.visible_bindings(Some(scopes))
                        .find_map(|(path, binding, glob_scope)| {
                            (matches!(binding, Binding::Glob)
                                && !crate_rooted(path)
                                && !is_ancestor_glob(glob_scope, path)
                                && path.iter().any(|segment| segment == krate))
                            .then_some(path)
                        });
                let (import, target, pair) = if let Some(glob) = glob {
                    let shadow = self.undecided_shadow(scopes, name)?;
                    (
                        shadow.written.clone(),
                        format!("{}::{name}", glob.join("::")),
                        false,
                    )
                } else {
                    let (import, target) = self.undecided_pair(scopes, name)?;
                    (import, target, true)
                };
                Some(InheritedName {
                    name: name.to_owned(),
                    module: module_of(scopes.last()?).to_vec(),
                    import,
                    target,
                    gated: true,
                    pair,
                })
            })
            .collect()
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
        })
    }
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
                        "`{name}` here is bound by `#[cfg]`-gated bindings in {module} that disagree in some builds: {} and `use {}`; vespera does not evaluate cfg - write the full path (`{}`) or drop the cfg",
                        found.import, found.target, found.target
                    )
                } else if found.gated {
                    format!(
                        "`{name}` here may be the glob-imported `{}`: a `#[cfg]`-gated {} in {module} shadows that glob in some builds, and vespera does not evaluate cfg - write the full path (`{}`) or drop the cfg",
                        found.target, found.import, found.target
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
