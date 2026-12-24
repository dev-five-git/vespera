//! The `type` aliases the types of a derive name (sidecar of `map_leaf`).
//!
//! rustc reads the `OrderId` of a field as the `i64` it stands for, which has no `Schema`
//! impl to assert. So a type of the crate is looked up before it is asserted: among the
//! aliases around the item, and through the `use`s that pass one on. The document shows
//! what the alias stands for (`openapi_generator::component_schemas::shared_idents`).
//!
//! Every derive asks for every type of the crate it names, in every build, so no answer may
//! cost a parse of a file: a module is the file its path leads to or an inline one of the
//! file above it, and what it declares and imports is read off its text
//! (`file_cache::bindings`). A name this does not find (in a module a `#[path]` moves, in
//! another crate, written by a macro) is asserted as it stands.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use super::site::InCrate;
use super::use_tree::module_of;
use super::{Binding, ItemSite, ScopeFacts};
use crate::parser::strip_raw_prefix_owned;
use crate::schema_macro::crate_layout::{CrateLayout, crate_layout};
use crate::schema_macro::file_cache::{PerLayout, Tracked, bindings};
use crate::schema_macro::module_scope::{Alias, MAX_ALIAS_DEPTH, TypeAlias, inline_chain_at};
use crate::schema_macro::{is_crate_local_root, is_extern_crate};

/// The alias a type names.
#[derive(Clone)]
pub(in crate::schema_assertions) struct Named {
    pub(in crate::schema_assertions) alias: TypeAlias,
    /// The module its names are those of; `None` when they are the ones of the item.
    pub(in crate::schema_assertions) site: Option<Rc<ItemSite>>,
}

/// Finds what a path from the crate root stands for.
type Follow<'a> = &'a mut dyn FnMut(Vec<String>) -> Option<Named>;

impl ItemSite {
    /// The alias of this crate the type `path`, whose last segment is `name`, is a use of.
    pub(in crate::schema_assertions) fn alias_of(
        &self,
        path: &syn::Path,
        name: &str,
    ) -> Option<Named> {
        if path.leading_colon.is_some() {
            return None;
        }
        let facts = self.around();
        let mut follow = |path: Vec<String>| known(&crate_layout()?, path);
        if path.segments.len() == 1 {
            return self.find(&*facts?, name, &mut follow);
        }
        let segments = path.segments.iter();
        let names = segments.map(|segment| segment.ident.to_string());
        follow(self.from_the_root(&facts.unwrap_or_default(), names.collect())?)
    }

    /// What is known of the scopes the names of the item are looked up in. An item a macro
    /// writes (`schema_type!`) is not among those of the file: it is where the macro was
    /// given its name.
    fn around(&self) -> Option<Arc<ScopeFacts>> {
        if self.facts.scopes.is_some() {
            return Some(Arc::clone(&self.facts));
        }
        let InCrate::At(file) = &self.in_crate else {
            return None;
        };
        let line = self.position()?.line;
        Some(self.collector.facts_in(&inline_chain_at(file, line)))
    }

    /// What `name` stands for in the scopes of `facts`: the innermost one that declares or
    /// imports it tells, and a glob what none of them does.
    fn find(&self, facts: &ScopeFacts, name: &str, follow: Follow<'_>) -> Option<Named> {
        let scopes = facts.scopes.as_deref()?;
        // Another item of the name hides what is found further out.
        let hidden = |from: usize| {
            let mut nearer = scopes.iter().skip(from);
            nearer.any(|scope| self.collector.declares(scope, name))
        };
        for (at, scope) in scopes.iter().enumerate().rev() {
            let mut declared = self.collector.aliases.iter();
            let found = if let Some(declared) =
                declared.find(|alias| alias.name == name && alias.scope == *scope)
            {
                let Alias::Of(alias) = &declared.alias else {
                    return None;
                };
                let (alias, site) = (alias.clone(), None);
                Some(Named { alias, site })
            } else if let Some(import) = self.import(facts, scope, name) {
                follow(self.from_the_root(facts, import)?)
            } else {
                continue;
            };
            return found.filter(|_| !hidden(at + 1));
        }
        for (at, scope) in scopes.iter().enumerate().rev() {
            let globs = facts.written(&self.collector);
            let globs =
                globs.filter(|(_, binding, at)| matches!(binding, Binding::Glob) && at == scope);
            for (glob, ..) in globs {
                let path = glob.iter().cloned().chain([name.to_owned()]).collect();
                let path = self.from_the_root(facts, path);
                if let Some(found) = path.and_then(&mut *follow) {
                    return (!hidden(at)).then_some(found);
                }
            }
        }
        None
    }

    /// The path the `use` that binds `name` in `scope` imports it from.
    fn import(&self, facts: &ScopeFacts, scope: &[String], name: &str) -> Option<Vec<String>> {
        let mut written = facts.written(&self.collector);
        written.find_map(|(path, binding, at)| {
            let (bound, source) = match binding {
                // `use a::b::{self};`
                Binding::Name(name) if name == "self" => (path.last()?, None),
                Binding::Name(name) => (name, Some(name)),
                Binding::Rename { name, alias } => (alias, Some(name)),
                Binding::Glob => return None,
            };
            let import = || path.iter().chain(source).cloned().collect();
            (bound == name && at == scope).then(import)
        })
    }

    /// The path `names` written here, from the crate root; `None` for one of another crate.
    fn from_the_root(&self, facts: &ScopeFacts, mut names: Vec<String>) -> Option<Vec<String>> {
        let scopes = facts.scopes.as_deref().unwrap_or_default();
        // The module it starts in may have its name from a `use`, a few times over.
        for _ in 0..MAX_ALIAS_DEPTH {
            let first = names.first()?;
            if is_crate_local_root(first) {
                break;
            }
            let mut scopes = scopes.iter().rev();
            let import = scopes.find_map(|scope| self.import(facts, scope, first));
            let Some(import) = import.filter(|import| import.first() != Some(first)) else {
                break;
            };
            names.splice(..1, import);
        }
        let mut path = match names.first()?.as_str() {
            "crate" => Vec::new(),
            "std" | "core" | "alloc" => return None,
            first if is_extern_crate(first) => return None,
            _ => self.module(facts)?,
        };
        for name in names {
            match name.as_str() {
                "crate" | "self" => {}
                "super" => {
                    path.pop()?;
                }
                _ => path.push(strip_raw_prefix_owned(name)),
            }
        }
        Some(path)
    }

    /// The path of the module the item is in, from the crate root.
    fn module(&self, facts: &ScopeFacts) -> Option<Vec<String>> {
        match &self.in_crate {
            InCrate::Unknown => None,
            InCrate::Module(path) => Some(path.clone()),
            InCrate::At(file) => {
                let module = crate_layout()?.disk_module_of(file);
                let inline = module_of(facts.scopes.as_deref()?.last()?);
                Some(module.iter().skip(1).chain(inline).cloned().collect())
            }
        }
    }
}

thread_local! {
    /// The modules of the crate asked for, by their path from its root.
    static MODULES: RefCell<PerLayout<Vec<String>, Option<Rc<ItemSite>>>> =
        const { RefCell::new(PerLayout::new()) };
    /// What the paths asked for stand for.
    static KNOWN: RefCell<PerLayout<Vec<String>, Option<Named>>> =
        const { RefCell::new(PerLayout::new()) };
}

/// The alias `path`, from the crate root, leads to. Kept while the files it was looked for
/// in are unchanged: a type is named by many others.
fn known(layout: &CrateLayout, path: Vec<String>) -> Option<Named> {
    let kept = KNOWN.with(|known| known.borrow_mut().get(Some(layout), path.as_slice()));
    kept.unwrap_or_else(|| {
        let entry = Tracked::compute(|| search(layout, path.clone(), &mut HashSet::new()));
        let found = entry.peek().clone();
        KNOWN.with(|known| known.borrow_mut().insert(Some(layout), path, entry));
        found
    })
}

/// [`known`], worked out. `asked` holds the paths on the way: globs may go in a circle.
fn search(
    layout: &CrateLayout,
    path: Vec<String>,
    asked: &mut HashSet<Vec<String>>,
) -> Option<Named> {
    if !asked.insert(path.clone()) {
        return None;
    }
    let (name, above) = path.split_last()?;
    let Some(site) = module(layout, above) else {
        // One of the modules on the way is another one that a `use` passes on.
        let mut nearest = (0..above.len()).rev();
        let (at, site) = nearest.find_map(|at| Some((at, module(layout, &above[..at])?)))?;
        let scope = site.facts.scopes.as_deref()?.last()?;
        let import = site.import(&site.facts, scope, &above[at])?;
        let mut path = site.from_the_root(&site.facts, import)?;
        path.extend(above[at + 1..].iter().chain([name]).cloned());
        return search(layout, path, asked);
    };
    let found = site.find(&site.facts, name, &mut |path| search(layout, path, asked))?;
    let (alias, module) = (found.alias, found.site.unwrap_or(site));
    Some(Named {
        alias,
        site: Some(module),
    })
}

/// The module at `path` from the crate root, kept like the answers of [`known`].
fn module(layout: &CrateLayout, path: &[String]) -> Option<Rc<ItemSite>> {
    let kept = MODULES.with(|modules| modules.borrow_mut().get(Some(layout), path));
    kept.unwrap_or_else(|| {
        let entry = Tracked::compute(|| find_module(layout, path).map(Rc::new));
        let found = entry.peek().clone();
        MODULES.with(|modules| {
            let mut modules = modules.borrow_mut();
            modules.insert(Some(layout), path.to_vec(), entry);
        });
        found
    })
}

/// [`module`], looked for: the file that usually is it, or an inline one of the module above.
fn find_module(layout: &CrateLayout, path: &[String]) -> Option<ItemSite> {
    let Some((name, above)) = path.split_last() else {
        let root = layout.roots.iter().find_map(|root| bindings(root))?;
        return Some(ItemSite::of_module(path, &root, &[]));
    };
    let mut dir = layout.module_dir.clone();
    dir.extend(above);
    let files = [
        dir.join(format!("{name}.rs")),
        dir.join(name).join("mod.rs"),
    ];
    if let Some(file) = files.iter().find_map(|file| bindings(file)) {
        return Some(ItemSite::of_module(path, &file, &[]));
    }
    let above = module(layout, above)?;
    let mut scope = above.facts.scopes.as_deref()?.last()?.clone();
    scope.push(name.clone());
    let inline = above.collector.inline_modules.contains(&scope);
    inline.then(|| ItemSite::of_module(path, &above.collector, &scope))
}
