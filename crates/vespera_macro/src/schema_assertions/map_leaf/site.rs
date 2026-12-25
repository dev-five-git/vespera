//! Where a derived item is declared, and what its file makes of the names its types spell
//! (sidecar of `map_leaf`).
//!
//! Every `#[derive(Schema)]` asks its source file the same questions: which crate aliases
//! apply, which bare names are serde_json's, which names an ancestor's glob brings in, and
//! which derives rustc did not show it. The answers depend on the file and on the scope the
//! item is declared in, so a file keeps them per scope ([`ScopeFacts`], with its bindings),
//! and a derive looks its item up once ([`ItemSite`]) for all of its steps.

use crate::gather::Gather as _;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use proc_macro2::LineColumn;

use super::collector_memo::collector_at;
use super::inherited::{InheritedName, scopes_inherited};
use super::use_tree::chain;
use super::{BareNames, Binding, DeriveSite, PathRewriter, UseCollector};
use crate::parser::strip_raw_prefix_owned;
use crate::schema_impl::serde_repr::Declaration;

/// What the bindings and items around a derived item make of the names its types spell.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
pub(in crate::schema_assertions) struct ScopeFacts {
    /// The bare leaf names that are serde_json's / SeaORM's items.
    pub(in crate::schema_assertions) bare: BareNames,
    /// The crate aliases, `(alias, crate)` (see `UseCollector::crate_aliases`).
    pub(in crate::schema_assertions) aliases: Vec<(String, String)>,
    /// The bare names stored as a full path, `(name, path)` (see [`bare_targets`]).
    pub(in crate::schema_assertions) targets: Vec<(String, String)>,
    /// The names an ancestor's glob brings in, or that a `#[cfg]` leaves undecided: a
    /// field type that roots one is refused.
    pub(in crate::schema_assertions) inherited: Vec<InheritedName>,
    /// The scopes the item sees, the outermost first, when its place is known.
    pub(super) scopes: Option<Vec<Vec<String>>>,
    /// The names bound or declared in them (see [`ItemSite::leaves_unbound`]), read on the
    /// first ask: `None` when a glob may bind any name, or the scopes are not known.
    bound: OnceLock<Option<HashSet<String>>>,
    /// Which bindings of the file are written in the scopes (see [`Self::written`]).
    written: OnceLock<Vec<usize>>,
}

impl ScopeFacts {
    /// The facts of an item declared in `scopes` of the file `collector` read (`None`: the
    /// file does not declare the item, so its bindings are read file-wide, and nothing is
    /// known about the names its module inherits).
    fn read(collector: &UseCollector, scopes: Option<Vec<Vec<String>>>) -> Self {
        let seen = scopes.as_deref();
        let inherited = scopes_inherited(collector, seen.unwrap_or_default());
        Self {
            bare: BareNames {
                map: collector.imports_serde_json_map(seen),
                json_value: collector.imports_json_value(seen),
            },
            aliases: collector.crate_aliases(seen),
            targets: seen.map_or_else(Vec::new, |scopes| {
                bare_targets(collector, scopes, &inherited)
            }),
            inherited,
            scopes,
            bound: OnceLock::new(),
            written: OnceLock::new(),
        }
    }

    /// The bindings written in the scopes, in the order of the file `collector` read.
    pub(super) fn written<'a>(
        &'a self,
        collector: &'a UseCollector,
    ) -> impl Iterator<Item = &'a (Vec<String>, Binding, Vec<String>)> + 'a {
        let written = self.written.get_or_init(|| {
            let scopes = self.scopes.as_deref().unwrap_or_default();
            let bindings = collector.bindings.iter().enumerate();
            let written = bindings.filter(|(_, (.., scope))| scopes.contains(scope));
            written.map(|(index, _)| index).into_list()
        });
        written
            .iter()
            .filter_map(|index| collector.bindings.get(*index))
    }
}

/// The bare names the derive's `scopes` read as an exempt serde_json / SeaORM item, each
/// with the full path it stands for: the bare `Map` (`binds_bare_map`), the bare
/// `JsonValue` (`bare_json_value_target`), and the renamed spellings of those items
/// (`use serde_json::Map as M;`, see `UseCollector::renamed_exempt_leaves`). The derive's
/// text is rewritten with them ([`ItemSite::name_the_files_items`]), so the leaf
/// classifiers see the full path whatever the module's binding is called.
///
/// A refused name keeps its spelling: the rewritten path would no longer name the item the
/// refusal is about. Refused are the names of `inherited` (the scopes' own, see
/// [`scopes_inherited`]) and the renamed names a `#[cfg]` leaves undecided
/// (`undecided_renamed_names`).
pub(super) fn bare_targets(
    collector: &UseCollector,
    scopes: &[Vec<String>],
    inherited: &[InheritedName],
) -> Vec<(String, String)> {
    let mut targets = Vec::new();
    if collector.binds_bare_map(scopes) {
        targets.push(("Map".to_owned(), "vespera::serde_json::Map".to_owned()));
    }
    if let Some(json_value) = collector.bare_json_value_target(scopes) {
        targets.push(("JsonValue".to_owned(), json_value));
    }
    targets.extend(collector.renamed_exempt_leaves(scopes));
    if !targets.is_empty() {
        let undecided = collector.undecided_renamed_names(scopes);
        targets.retain(|(name, _)| {
            !undecided.contains(name) && !inherited.iter().any(|found| found.name == *name)
        });
    }
    targets
}

/// The [`ScopeFacts`] a file has already read, one per place an item can be declared in.
/// A file of `n` derives was otherwise walked several times per derive.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct ScopeMemo {
    /// The facts of an item the file does not declare.
    file_wide: OnceLock<Arc<ScopeFacts>>,
    /// The facts per scope an item is declared in.
    scopes: Mutex<HashMap<Vec<String>, Arc<ScopeFacts>>>,
}

/// Where a file declares a derived item (see [`UseCollector::place_of`]).
pub(super) enum Place<'a> {
    /// Nowhere: a derive expanded from a macro's body.
    Unknown,
    /// In several modules, with no position to tell which.
    Ambiguous,
    /// In this scope.
    In(&'a [String]),
}

impl UseCollector {
    /// The place the derive `site` is declared in. An item at the site's position is the
    /// derived item outright. Otherwise the modules whose item of that name carries
    /// `#[derive(Schema)]` are preferred (a sibling module's same-named struct without the
    /// derive is not the derived item, R98-M4-H1). A name declared in two or more modules
    /// with no position to tell them apart is ambiguous, so no alias or bare import applies
    /// (R99-S-1, R99-S-2) rather than the union of their bindings.
    pub(super) fn place_of(&self, site: &DeriveSite) -> Place<'_> {
        // The items are in source order (`visit_file` sorts them).
        if let Some(at) = site.at
            && let Ok(index) = self.declared.binary_search_by_key(&at, |item| item.at)
            && self.declared[index].name == site.name
        {
            return Place::In(&self.declared[index].scope);
        }
        let named = || self.declared.iter().filter(|item| item.name == site.name);
        let any_derived = named().any(|item| item.derives);
        let mut candidates = named().filter(|item| item.derives || !any_derived);
        let Some(first) = candidates.next() else {
            return Place::Unknown;
        };
        if candidates.all(|item| item.scope == first.scope) {
            Place::In(&first.scope)
        } else {
            Place::Ambiguous
        }
    }

    /// The facts of the derive `site`, read on the first ask of its place.
    pub(super) fn facts_of(&self, site: &DeriveSite) -> Arc<ScopeFacts> {
        match self.place_of(site) {
            Place::Unknown => {
                let read = || Arc::new(ScopeFacts::read(self, None));
                Arc::clone(self.memo.file_wide.get_or_init(read))
            }
            Place::Ambiguous => Arc::default(),
            Place::In(scope) => self.facts_in(scope),
        }
    }

    /// The facts of an item in `scope`, read on the first ask of it.
    pub(super) fn facts_in(&self, scope: &[String]) -> Arc<ScopeFacts> {
        // A thread that panicked in here left the table as it was.
        let kept = self.memo.scopes.lock();
        let mut kept = kept.unwrap_or_else(PoisonError::into_inner);
        if let Some(facts) = kept.get(scope) {
            return Arc::clone(facts);
        }
        let facts = Arc::new(ScopeFacts::read(self, Some(chain(scope))));
        kept.insert(scope.to_vec(), Arc::clone(&facts));
        facts
    }

    /// The names of the imports, types and modules written in `scopes`, without a raw
    /// prefix; `None` when one of them is a glob.
    fn bound_names(&self, scopes: &[Vec<String>]) -> Option<HashSet<String>> {
        let mut names: HashSet<String> = self
            .declared
            .iter()
            .filter(|item| scopes.contains(&item.scope))
            .map(|item| strip_raw_prefix_owned(item.name.clone()))
            .collect();
        for (path, binding, _) in self.visible_bindings(Some(scopes)) {
            let name = match binding {
                Binding::Glob => return None,
                // `use a::b::{self};` binds `b`.
                Binding::Name(name) if name == "self" => path.last().unwrap_or(name),
                Binding::Name(name) | Binding::Rename { alias: name, .. } => name,
            };
            names.insert(strip_raw_prefix_owned(name.clone()));
        }
        Some(names)
    }
}

/// What the source file of one derive says about its item, looked up once per derive. The
/// default is a derive whose call-site file is not known: it has no declaration and no
/// binding.
#[derive(Default)]
pub struct ItemSite {
    /// The position of the item's name, when the compiler reports one.
    position: Option<LineColumn>,
    /// The bindings and declarations of the file.
    pub(super) collector: Arc<UseCollector>,
    /// The facts of the item's place in it.
    pub(in crate::schema_assertions) facts: Arc<ScopeFacts>,
    pub(super) in_crate: InCrate,
}

/// Where in the crate the file of an [`ItemSite`] is.
#[derive(Default)]
pub(super) enum InCrate {
    #[default]
    Unknown,
    /// At this path.
    At(PathBuf),
    /// The site is that of a whole module, the one at this path from the crate root.
    Module(Vec<String>),
}

impl ItemSite {
    /// The site of the item `name`, whose name stands at `position` of `file`.
    pub fn of(name: &str, position: Option<LineColumn>, file: &Path) -> Self {
        let collector = collector_at(Some(file));
        let facts = collector.facts_of(&DeriveSite {
            name: name.to_owned(),
            at: position,
        });
        Self {
            position,
            collector,
            facts,
            in_crate: InCrate::At(file.to_path_buf()),
        }
    }

    /// The site of the module at `path` from the crate root, which is `scope` of the file
    /// `collector` read.
    pub(super) fn of_module(
        path: &[String],
        collector: &Arc<UseCollector>,
        scope: &[String],
    ) -> Self {
        Self {
            position: None,
            collector: Arc::clone(collector),
            facts: collector.facts_in(scope),
            in_crate: InCrate::Module(path.to_vec()),
        }
    }

    /// Whether the file declares the item: one a macro writes is in no text of it.
    pub fn is_declared(&self) -> bool {
        self.facts.scopes.is_some()
    }

    /// The position of the item's name, when the compiler reports one.
    pub const fn position(&self) -> Option<LineColumn> {
        self.position
    }

    /// The enum / struct declarations of the item's file, in source order (none when it
    /// cannot be read, does not parse or is not known).
    pub fn declarations(&self) -> &[Declaration] {
        &self.collector.declarations
    }

    /// Whether no import, type or module around the item is called `root` (without a raw
    /// prefix): a type path that starts with it then means what it means in a file without
    /// any of them, the prelude's type or a crate's. `false` also when that is not known,
    /// because a glob may bind the name or the item's place is not known.
    pub fn leaves_unbound(&self, root: &str) -> bool {
        self.facts
            .bound
            .get_or_init(|| self.collector.bound_names(self.facts.scopes.as_deref()?))
            .as_ref()
            .is_some_and(|bound| !bound.contains(root))
    }

    /// The text of `input`, every type path of it that its file binds to another name
    /// rewritten to the item it names there. The derive stores it and the `vespera!` expansion
    /// parses it in whichever file that is, so its paths must already name what the declaring
    /// file meant: a crate or `std` alias is the crate (or item) it stands for (R82-P4-L1), a bare
    /// `Map` / `JsonValue` that the item's module imports from serde_json / SeaORM the full
    /// path of that item, whatever crate-wide component has that name (R100-SCOPE-1,
    /// R101-SCOPE-3). Only the bindings visible where the item is declared apply
    /// (R97-MR4-M1).
    pub fn name_the_files_items(&self, input: &mut syn::DeriveInput) -> String {
        // A type parameter of the item shadows a file alias of its name
        // (`struct Holder<Map> { m: Map }`), so that `Map` is not rewritten (R95-MR4-L1).
        let params: Vec<String> = input
            .generics
            .type_params()
            .map(|param| param.ident.to_string())
            .into_list();
        let shadowed = |name: &str| params.iter().any(|param| param == name);
        let aliases = unshadowed(&self.facts.aliases, shadowed);
        let targets = unshadowed(&self.facts.targets, shadowed);
        PathRewriter {
            aliases: &aliases,
            targets: &targets,
        }
        .text(input)
    }
}

/// The entries of `names` whose name is not `shadowed` by a generic parameter of the item.
pub(in crate::schema_assertions) fn unshadowed(
    names: &[(String, String)],
    shadowed: impl Fn(&str) -> bool,
) -> Cow<'_, [(String, String)]> {
    if names.iter().any(|(name, _)| shadowed(name)) {
        names
            .iter()
            .filter(|(name, _)| !shadowed(name))
            .cloned()
            .collect()
    } else {
        Cow::Borrowed(names)
    }
}
