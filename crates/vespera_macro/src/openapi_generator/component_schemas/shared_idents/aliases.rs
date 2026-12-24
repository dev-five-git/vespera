//! `type` aliases, documented as what they stand for.
//!
//! `Path<UserId>` after `use crate::ids::UserId;`, or a field `id: UserId`, names no
//! documented type and none the parser knows: it was documented as any value. Such a
//! name is resolved like a shared ident (`SharedIdents::meaning`) and, where it ends at
//! a `type` alias, replaced by the type the alias stands for. The names of that type
//! mean what they do in the module of the alias: they are resolved there, those of
//! other aliases included ([`Qualify::expand`]).
//!
//! Only a name the texts of the document hold is looked at, so an alias of the code
//! alone (`type AppState = Arc<Inner>;`, seen in a `State<..>` at most) costs one look
//! at the names of the crate's aliases, which the walk over its files has already
//! (`collector::alias_names`). The name of a type the parser knows (`Uuid`, `Result`)
//! stays that type.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use syn::visit_mut::VisitMut as _;

use super::homonyms::{Scope, next_path};
use super::{Qualify, in_scope, source_file};
use crate::collector::{AliasNames, alias_names};
use crate::metadata::StructMetadata;
use crate::openapi_generator::component_schemas::request_types::{Words, is_word};
use crate::parser::is_known_type_name;
use crate::parser::schema::substitute_type;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::crate_layout::crate_layout;
use crate::schema_macro::file_cache::get_file_content;
use crate::schema_macro::module_scope::{Alias, TypeAlias, alias, file_module};

/// How many aliases one after the other a name is followed through.
const MAX_DEPTH: usize = 8;

/// How many aliases one name is expanded into (`type A = (B, B);`, and so on).
pub(super) const MAX_EXPANSIONS: usize = 256;

/// The aliases the texts of the document name.
#[derive(Default)]
pub(super) struct Aliases {
    /// Each name one goes by, with the texts it may stand for: those of every alias of
    /// that name, and the name a `use` gives another one for.
    pub(super) names: HashMap<String, Vec<String>>,
    pub(super) declared: Vec<Declared>,
}

/// Where an alias is declared.
pub(super) struct Declared {
    pub(super) file: PathBuf,
    /// The inline modules in the file.
    pub(super) chain: Vec<String>,
    /// Its type, and the defaults of its parameters.
    pub(super) texts: Vec<String>,
}

/// The names of the aliases of the crate `scopes` are files of (none when it is not the
/// one being compiled, as in a unit test).
fn names_of_the_crate(scopes: &[Scope<'_>]) -> Rc<AliasNames> {
    let compiled =
        crate_layout().is_some_and(|layout| scopes.iter().any(|scope| layout.contains(scope.file)));
    if compiled {
        alias_names()
    } else {
        Rc::default()
    }
}

/// Where `text` holds the word `name`.
fn occurrences<'t>(text: &'t str, name: &'t str) -> impl Iterator<Item = usize> + 't {
    let bytes = text.as_bytes();
    let found = text.match_indices(name).map(|(at, _)| at);
    found.filter(move |at| {
        let around = [at.wrapping_sub(1), at + name.len()];
        !around
            .iter()
            .any(|at| bytes.get(*at).is_some_and(|byte| is_word(*byte)))
    })
}

/// Whether `text` holds the word `name`.
pub(super) fn holds(text: &str, name: &str) -> bool {
    text.contains(name) && occurrences(text, name).next().is_some()
}

/// The search for the aliases texts name.
struct Uses<'a> {
    /// Every name an alias goes by.
    names: &'a HashSet<&'a str>,
    /// The extractors a document does not show, as far as no documented type is called
    /// like one.
    hidden: Vec<&'static str>,
    found: BTreeSet<&'a str>,
}

impl<'a> Uses<'a> {
    /// Notes the aliases `text` names: those of `here` (the names the file it is written
    /// in may know), and the ones its paths end in.
    fn read(&mut self, text: &str, here: &[&'a str]) {
        for name in here {
            if !self.found.contains(name) && self.shows(text, name) {
                self.found.insert(name);
            }
        }
        let mut at = 0;
        while let Some((segments, written)) = next_path(text, at) {
            at = written.end;
            let name = segments.last().and_then(|name| self.names.get::<str>(name));
            if self.is_shown(text, written.start) {
                self.found.extend(name);
            }
        }
    }

    /// Whether `text` names `name`, and not only as the state of a handler.
    fn shows(&self, text: &str, name: &str) -> bool {
        // The first question is one the standard library answers many bytes at a time.
        text.contains(name) && occurrences(text, name).any(|at| self.is_shown(text, at))
    }

    /// Whether the type written at `at` is not the argument of a hidden extractor.
    fn is_shown(&self, text: &str, at: usize) -> bool {
        let before = text[..at].trim_end().strip_suffix('<').map(str::trim_end);
        !self.hidden.iter().any(|extractor| {
            let before = before.and_then(|before| before.strip_suffix(extractor));
            before.is_some_and(|before| !before.bytes().next_back().is_some_and(is_word))
        })
    }
}

impl Aliases {
    /// The aliases the signatures and `responses` of `routes`, the definitions of
    /// `structs` and the handlers of `route_files` no `#[route]` stored name. `scopes` are
    /// the files of all of them, `documented` the names of the types.
    pub(super) fn of(
        structs: &[&StructMetadata],
        documented: &HashMap<&str, usize>,
        scopes: &[Scope<'_>],
        route_files: &BTreeSet<&Path>,
        routes: &[StoredRouteInfo],
    ) -> Self {
        let known = names_of_the_crate(scopes);
        // What the files declare themselves is asked for too: a macro may write the `mod`
        // of one, where the walk over the crate does not see it.
        let mut places: HashMap<&str, Vec<(&Path, &[String])>> = HashMap::new();
        let mut renamed: Vec<(&str, &str)> = Vec::new();
        for scope in scopes {
            for import in scope.imports() {
                match import.path.last() {
                    None if !is_known_type_name(&import.name) => {
                        let places = places.entry(&import.name).or_default();
                        places.push((scope.file, &import.chain));
                    }
                    Some(source) if *source != import.name => renamed.push((source, &import.name)),
                    _ => {}
                }
            }
        }
        for (name, declared) in &known.declared {
            if !is_known_type_name(name) {
                let declared = declared.iter();
                let declared = declared.map(|(file, chain)| (file.as_path(), chain.as_slice()));
                places.entry(name).or_default().extend(declared);
            }
        }
        if places.is_empty() {
            return Self::default();
        }
        let of_the_crate = known.renamed.iter();
        renamed.extend(of_the_crate.map(|(source, name)| (source.as_str(), name.as_str())));
        let mut names: HashSet<&str> = places.keys().copied().collect();
        // A rename of a rename is found once the first one is.
        loop {
            let before = names.len();
            for (source, name) in &renamed {
                if names.contains(source) && !is_known_type_name(name) {
                    names.insert(name);
                }
            }
            if names.len() == before {
                break;
            }
        }
        let named = named(structs, documented, scopes, (route_files, routes), &names);

        let mut aliases = Self::default();
        let mut pending: Vec<&str> = named.into_iter().collect();
        while let Some(name) = pending.pop() {
            if aliases.names.contains_key(name) {
                continue;
            }
            let sources = renamed
                .iter()
                .filter(|(source, renamed)| *renamed == name && names.contains(source));
            let mut texts: Vec<String> = sources.map(|(source, _)| (*source).to_owned()).collect();
            let mut modules = BTreeSet::new();
            for &(file, chain) in places.get(name).into_iter().flatten() {
                let Some(mut module) = file_module(file) else {
                    continue;
                };
                module.extend(chain.iter().cloned());
                if let Some(Alias::Of(alias)) = alias(&module, name)
                    && modules.insert(module)
                {
                    let defaults = alias.parameters.into_iter().filter_map(|(_, text)| text);
                    let written: Vec<String> = defaults.chain([alias.target]).collect();
                    texts.extend(written.iter().cloned());
                    aliases.declared.push(Declared {
                        file: file.to_path_buf(),
                        chain: chain.to_vec(),
                        texts: written,
                    });
                }
            }
            let words = texts.iter().flat_map(|text| Words(text));
            pending.extend(words.filter_map(|word| names.get(word)));
            aliases.names.insert(name.to_owned(), texts);
        }
        aliases
    }

    /// The files of the aliases.
    pub(super) fn files(&self) -> BTreeSet<&Path> {
        let declared = self.declared.iter();
        declared.map(|alias| alias.file.as_path()).collect()
    }
}

/// The ones of `names` the texts of the document hold (see [`Aliases::of`]).
fn named<'a>(
    structs: &[&StructMetadata],
    documented: &HashMap<&str, usize>,
    scopes: &'a [Scope<'_>],
    (route_files, routes): (&BTreeSet<&Path>, &[StoredRouteInfo]),
    names: &'a HashSet<&'a str>,
) -> BTreeSet<&'a str> {
    let mut hidden = vec!["State", "Extension"];
    hidden.retain(|name| !documented.contains_key(name));
    let mut uses = Uses {
        names,
        hidden,
        found: BTreeSet::new(),
    };
    // A glob may bring any of them into a file.
    let known_to = |scope: &'a Scope<'_>| -> Vec<&'a str> {
        if scope.names.globs() {
            return names.iter().copied().collect();
        }
        let imports = scope.imports().iter();
        let known: BTreeSet<&str> = imports
            .filter_map(|import| names.get(import.name.as_str()).copied())
            .collect();
        known.into_iter().collect()
    };
    let files: HashMap<&Path, Vec<&str>> = scopes
        .iter()
        .map(|scope| (scope.file, known_to(scope)))
        .collect();
    let mut stored = HashSet::new();
    for route in routes {
        let Some(file) = route.file_path.as_deref().map(Path::new) else {
            continue;
        };
        if !route.own_test_only {
            stored.insert((file, route.fn_name.trim_start_matches("r#")));
        }
        if let Some(here) = files.get(file) {
            uses.read(&route.fn_sig_str, here);
            for (_, ty) in route.typed_responses.iter().flatten() {
                uses.read(ty, here);
            }
        }
    }
    // The text of a field that is a `State<..>` of the user's own is one to read.
    let hidden = std::mem::take(&mut uses.hidden);
    for meta in structs {
        let file = source_file(meta).map(Path::new);
        if let Some(here) = file.and_then(|file| files.get(file)) {
            uses.read(&meta.definition, here);
        }
    }
    uses.hidden = hidden;
    // A handler no `#[route]` stored is documented off its file.
    for scope in scopes {
        let is_stored = |handler: &str| stored.contains(&(scope.file, handler));
        if route_files.contains(scope.file)
            && !scope.names.handlers().all(is_stored)
            && let Some(content) = get_file_content(scope.file)
        {
            let named = names.iter().filter(|name| uses.shows(&content, name));
            let named: Vec<&str> = named.copied().collect();
            uses.found.extend(named);
        }
    }
    uses.found
}

/// What the files of `scopes` import under one of `names`, by module and name, where
/// that takes no scope of the module (a scope is read off a parse of its file): the one
/// `use` of the name in a file without a glob, of a path of this crate.
pub(super) fn imported(
    scopes: &[Scope<'_>],
    names: &HashMap<String, Vec<String>>,
) -> HashMap<Vec<String>, HashMap<String, Vec<String>>> {
    let mut imported: HashMap<Vec<String>, HashMap<String, Vec<String>>> = HashMap::new();
    for scope in scopes.iter().filter(|scope| !scope.names.globs()) {
        let own = || {
            let imports = scope.imports().iter();
            imports.filter(|import| import.chain.is_empty())
        };
        for import in own().filter(|import| names.contains_key(&import.name)) {
            let root = import.path.first().map(String::as_str);
            if matches!(root, Some("crate" | "self" | "super"))
                && own().filter(|other| other.name == import.name).count() == 1
                && !scope.names.types().contains(&import.name)
                && let Some(module) = scope.module()
                && let Some(path) = scope.absolute(&import.path, &[])
            {
                let imports = imported.entry(module.clone()).or_default();
                imports.insert(import.name.clone(), path);
            }
        }
    }
    imported
}

impl Qualify<'_> {
    /// The type `alias`, declared in the module at `owner`, stands for where it is given
    /// `arguments` (resolved already). `None` when nothing can be written in its place:
    /// behind more than [`MAX_DEPTH`] others (or a cycle), for arguments it does not
    /// take, and where a name of it would be read as a type parameter around the use.
    pub(super) fn expand(
        &mut self,
        owner: &[String],
        alias: &TypeAlias,
        arguments: &syn::PathArguments,
    ) -> Option<syn::Type> {
        let mut types: Vec<syn::Type> = match arguments {
            syn::PathArguments::AngleBracketed(arguments) => {
                let types = arguments.args.iter().filter_map(|argument| match argument {
                    syn::GenericArgument::Type(ty) => Some(ty.clone()),
                    // A lifetime.
                    _ => None,
                });
                types.collect()
            }
            _ => Vec::new(),
        };
        let parameters = &alias.parameters;
        if types.len() > parameters.len() || self.depth == MAX_DEPTH || self.expansions == 0 {
            return None;
        }
        let names: Vec<String> = parameters.iter().map(|(name, _)| name.clone()).collect();
        let mut inner = Qualify {
            shared: self.shared,
            module: owner,
            parameters: names.iter().cloned().collect(),
            around: self.around.union(&self.parameters).cloned().collect(),
            own: None,
            changed: false,
            unresolved: None,
            target: None,
            open: false,
            depth: self.depth + 1,
            expansions: self.expansions - 1,
        };
        // A default may name the parameters before its own, the type all of them.
        let defaults = parameters.iter().skip(types.len());
        let defaults = defaults.map(|(_, default)| default.as_deref());
        for text in defaults.chain([Some(alias.target.as_str())]) {
            let mut ty = syn::parse_str::<syn::Type>(text?).ok()?;
            inner.visit_type_mut(&mut ty);
            let given: Vec<&syn::Type> = types.iter().collect();
            types.push(substitute_type(&ty, &names[..given.len()], &given));
        }
        self.expansions = inner.expansions;
        if inner.open || inner.unresolved.is_some() {
            return None;
        }
        types.pop()
    }

    /// The path to write for `written`, a name of an alias as it stands, when a type
    /// parameter around the use of the alias is called like it.
    pub(super) fn apart_from_parameters(&mut self, written: &[String]) -> Option<Vec<String>> {
        let [name] = written else {
            return None;
        };
        if self.target.is_some() || self.parameters.contains(name) || !self.around.contains(name) {
            return None;
        }
        let path = in_scope(written, self.module);
        self.open |= path.is_none();
        path
    }
}

#[cfg(test)]
mod tests;
