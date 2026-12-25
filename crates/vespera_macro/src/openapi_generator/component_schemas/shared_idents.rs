//! A bare type name several documented types declare, named through its import.
//!
//! `mod a { struct Page<T> }` and `mod b { #[schema(name = "RowPage")] struct
//! Page<T> }` are two components, but a use site writes both as `Page` after
//! its own `use`. The type conversion looks a bare ident up by name alone, so
//! it gave every `Page` the component actually named `Page`: a handler
//! returning `b::Page<User>` was documented with `a::Page`'s fields.
//!
//! Here such an ident is resolved the way the compiler resolves it, through
//! the scope of the module that writes it (`module_scope::resolve_name`: its
//! `use` items and local definitions), and rewritten to the declaration's
//! crate path (`crate::b::Page`), which the conversion looks up as a
//! module-scoped key (`parser::schema::scoped_ident`). Only idents that more
//! than one declaration share are touched, so a crate without such a pair
//! pays one pass over its struct names and nothing else. A path is resolved as
//! it is written (`Page`, `self::Page`, `m::Page` after `use crate::b as m;`)
//! and followed through the `use`s that pass it on (a re-export, a parent
//! module's import named by `super::Page`) down to the declaration.
//!
//! So is a documented name an undocumented type goes by too, another crate's or
//! one of this crate without a schema (`homonyms`): a use of that type is written
//! with a leading `::`, which the conversion never looks up by its last segment,
//! and documented as any value. And so is the name of a `type` alias (`aliases`):
//! it is replaced by the type the alias stands for.
//!
//! The documented type itself may be declared more than once, alike in several modules
//! (`alike`): a use of any of them is a use of it.
//!
//! A use the scope cannot pin down (a macro-made import, a glob of another
//! crate) stays as written and keeps the lookup by name: `Page` is then the
//! schema of that name. When every `Page` is renamed there is no such schema,
//! the lookup has no answer (`build_schema_lookups` registers the ident for none
//! of them) and the use is refused ([`SharedIdents::refusal`]): the document
//! never shows one of them picked by its name.

use crate::gather::Gather as _;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use super::rust_scope;
use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::parser::schema::rewrite_attribute_types;
use crate::parser::{ident_text, is_known_crate, is_known_type_name};
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::crate_layout::crate_layout;
use crate::schema_macro::module_scope::{
    Alias, MAX_ALIAS_EXPANSIONS, Resolved, TypeAlias, alias, module_scope, resolve_name,
    segment_ident, type_alias,
};
use crate::tree_walk::{NodeMut, Rewriter, walk_mut};

mod aliases;
mod alike;
mod homonyms;

pub use homonyms::next_path;

/// The Rust idents the lookup by name may answer with another type than the one
/// a use means, and the crate paths of the declarations of each
/// (`crate::b::Page`).
#[derive(Default)]
pub struct SharedIdents {
    idents: HashSet<String>,
    paths: HashMap<String, Declared>,
    /// The only declaration of an ident that is also the schema name of another
    /// type (`#[schema(name = "User")] struct UserDto` beside `#[schema(name =
    /// "UserRow")] struct User`): a `User` no scope resolves is still that
    /// declaration, never the schema `User`.
    only: HashMap<String, Vec<String>>,
    /// The idents only renamed types declare, two or more of them, with the
    /// schema names those are registered as: nothing is named by such an ident
    /// alone.
    ambiguous: BTreeMap<String, Vec<String>>,
    /// The names of the `type` aliases the document comes across, each with the
    /// texts it may stand for.
    aliases: HashMap<String, Vec<String>>,
    /// What modules import such a name as, by module and name
    /// ([`aliases::imported`]).
    imported: HashMap<Vec<String>, HashMap<String, Vec<String>>>,
    /// The other declarations of such a type, by their crate path, with the path the
    /// documented one is registered under (`alike`).
    alike: HashMap<String, Vec<String>>,
    /// Those that only read like it, as the warning names them.
    apart: Vec<String>,
}

/// A documented type: its schema name, and the source identity it was stored with.
#[derive(Clone)]
struct Declared {
    schema: String,
    identity: Option<String>,
    /// Another type is registered under the same path: two functions of the module
    /// declare one of that name each.
    twice: bool,
}

/// What a path written in a module names, as far as the scopes tell.
enum Meaning {
    /// A declaration of a shared ident, by the crate path it is registered under.
    Declaration(Vec<String>),
    /// A type nothing documents, by its path: another crate's, or one this crate
    /// declares without a schema.
    Undocumented(Vec<String>),
    /// The `type` alias at this path.
    Alias(Vec<String>, TypeAlias),
    /// Nothing the scopes pin down.
    Open,
}

/// The path `segments`, written in `module`, as that module's scope reads it. One
/// starting at no name of the module (`krate::Page`) is a path already; a single
/// name the scope does not know has none.
fn in_scope(segments: &[String], module: &[String]) -> Option<Vec<String>> {
    match resolve_name(segments, module) {
        Resolved::Path(mut path) => {
            if path.len() > 1 && path[0].is_empty() && is_own_name(&path[1]) {
                path.splice(..2, ["crate".to_owned()]);
            }
            Some(path)
        }
        Resolved::Unknown => (segments.len() > 1).then(|| segments.to_vec()),
    }
}

/// Whether the crate calls itself `name` (`extern crate self as api;`): `::api::Page` is
/// a type of its own then.
fn is_own_name(name: &str) -> bool {
    let root = ["crate".to_owned()];
    let scope = module_scope(&root);
    let imports = scope.as_ref().and_then(|scope| scope.imports.get(name));
    imports.is_some_and(|imports| imports.iter().any(|path| *path == root))
}

/// The Rust ident a struct was declared with: its recorded one (a renamed
/// type), else the one its source identity (`file::Ident@line:column`) names,
/// else (no identity) its name.
pub fn declared_ident(meta: &StructMetadata) -> &str {
    let identified = || {
        let (base, _) = meta.source_identity.as_deref()?.rsplit_once('@')?;
        Some(base.rsplit_once("::")?.1.trim_start_matches("r#"))
    };
    let recorded = meta.rust_ident.as_deref();
    recorded.or_else(identified).unwrap_or(&meta.name)
}

/// Whether the path root `root` names another crate: a leading `::` (an empty
/// segment), `std` and its parts, or a crate the compiler links. (A module of
/// that name or an import of it has been followed already.)
fn is_foreign_root(root: &str) -> bool {
    matches!(root, "" | "std" | "core" | "alloc") || crate::schema_macro::is_extern_crate(root)
}

/// The file a struct is declared in, as its source identity
/// (`file::Ident@line:column`) spells it.
fn source_file(meta: &StructMetadata) -> Option<&str> {
    let (base, _) = meta.source_identity.as_deref()?.rsplit_once('@')?;
    Some(base.rsplit_once("::")?.0)
}

/// Whether the source identity of `meta` gives its line (`@line:column`; an
/// expansion without source positions has none, or `@tokens:hash`).
fn has_position(meta: &StructMetadata) -> bool {
    meta.source_identity
        .as_deref()
        .and_then(|identity| identity.rsplit_once('@')?.1.split_once(':'))
        .is_some_and(|(line, _)| line.parse::<usize>().is_ok())
}

/// The module (`["crate", ..]`) a struct is declared in, from its source
/// identity.
fn declaring_module(meta: &StructMetadata) -> Option<Vec<String>> {
    let (modules, _) = rust_scope::crate_path(meta.source_identity.as_deref()?)?;
    Some(
        std::iter::once("crate".to_string())
            .chain(modules)
            .into_list(),
    )
}

/// The crate path (`crate::b::Page`) a struct is registered under, with what it
/// is. `None` when its module is not known.
fn registered(meta: &StructMetadata) -> Option<(String, Declared)> {
    let module = declaring_module(meta)?;
    let declared = Declared {
        schema: meta.name.clone(),
        identity: meta.source_identity.clone(),
        twice: false,
    };
    Some((
        format!("{}::{}", module.join("::"), declared_ident(meta)),
        declared,
    ))
}

/// The module the module tree gives the file of a source identity, its
/// `#[path]` declarations included, and the inline `mod`s around its line. `None` for a
/// file the crate does not load as a module.
fn tree_module(identity: &str) -> Option<Vec<String>> {
    let (base, _) = identity.rsplit_once('@')?;
    let file = Path::new(base.rsplit_once("::")?.0);
    let module = crate_layout()?.loaded_module_of(file)?;
    let inline = rust_scope::inline_chain(identity)?;
    Some(module.iter().cloned().chain(inline).into_list())
}

impl SharedIdents {
    /// The shared idents among `structs`. A declaring module is looked up
    /// only for an ident at least two structs were declared with, or whose
    /// name a renamed type took.
    pub fn of<'a>(structs: impl IntoIterator<Item = &'a StructMetadata>) -> Self {
        let structs: Vec<&StructMetadata> = structs.into_iter().into_list();
        Self::among(&structs).0
    }

    /// [`Self::of`], and the index of the last struct declared with each ident.
    fn among<'a>(structs: &[&'a StructMetadata]) -> (Self, HashMap<&'a str, usize>) {
        // The usual crate declares each Rust ident once: one pass over borrowed
        // names (this runs on every expansion, cache hits included, for the
        // storage-verdict key) and nothing is grouped or looked up.
        let mut seen: HashMap<&str, usize> = HashMap::with_capacity(structs.len());
        let mut unique = true;
        for (index, meta) in structs.iter().enumerate() {
            unique &= seen.insert(declared_ident(meta), index).is_none();
        }
        // A renamed type whose schema name is another type's ident.
        let renamed = || structs.iter().filter(|meta| meta.rust_ident.is_some());
        if unique && !renamed().any(|meta| seen.contains_key(meta.name.as_str())) {
            return (Self::default(), seen);
        }
        let mut by_ident: BTreeMap<&str, Vec<&StructMetadata>> = BTreeMap::new();
        for meta in structs {
            by_ident.entry(declared_ident(meta)).or_default().push(meta);
        }
        let taken: HashSet<&str> = renamed().map(|meta| meta.name.as_str()).collect();
        let mut shared = Self::default();
        for (ident, declarations) in by_ident {
            let taken = taken.contains(ident);
            if declarations.len() < 2 && !taken {
                continue;
            }
            let mut paths: BTreeMap<String, Declared> = BTreeMap::new();
            for (path, mut declared) in declarations.iter().filter_map(|meta| registered(meta)) {
                let known = paths.get(&path);
                declared.twice = known.is_some_and(|known| known.schema != declared.schema);
                paths.insert(path, declared);
            }
            if taken
                && declarations.len() == 1
                && let Some(path) = paths.keys().next()
            {
                let path = path.split("::").map(str::to_string).into_list();
                shared.only.insert(ident.to_string(), path);
            }
            // Declarations sharing one path are `cfg` twins: one type.
            if paths.len() > 1 || shared.only.contains_key(ident) {
                shared.idents.insert(ident.to_string());
                shared.paths.extend(paths);
            }
            // Without source positions (an editor's expansion) no use can be
            // resolved, whatever the code says: none is refused either.
            if declarations.len() > 1
                && declarations.iter().all(|meta| meta.name != ident)
                && declarations.iter().any(|meta| has_position(meta))
            {
                let names: BTreeSet<&str> = declarations.iter().map(|m| m.name.as_str()).into_set();
                let names = names.into_iter().map(str::to_string).into_list();
                shared.ambiguous.insert(ident.to_string(), names);
            }
        }
        (shared, seen)
    }

    /// What a generation of `metadata` resolves names with ([`Self::of_crate`]), which
    /// says what it cannot document.
    pub fn of_metadata(metadata: &CollectedMetadata, routes: &[StoredRouteInfo]) -> Self {
        let files = metadata.routes.iter();
        let files = files.map(|route| Path::new(route.file_path.as_str()));
        let shared = Self::of_crate(&metadata.structs, files, routes);
        if let Some(warning) = shared.apart_warning() {
            eprintln!("{warning}");
        }
        shared
    }

    /// The shared idents among `structs`, the names an import of a documented
    /// type renames it to ([`Self::with_renames`]), and the documented names an
    /// undocumented type goes by too (`homonyms`), as far as `route_files`, the
    /// files of the documented types and the stored `routes` tell (the
    /// route-cache key reads those files already).
    ///
    /// With the `type` aliases those texts name ([`aliases`]).
    ///
    /// The usual crate has none of them: it pays one lookup of each file's imports
    /// (`collector::FileScope`, off the facts the collector reads of the same
    /// files) and one of each name they and the written paths end in.
    pub fn of_crate<'a>(
        structs: impl IntoIterator<Item = &'a StructMetadata>,
        route_files: impl IntoIterator<Item = &'a Path>,
        routes: &'a [StoredRouteInfo],
    ) -> Self {
        let structs = structs.into_iter().into_list();
        Self::of_files(&structs, route_files.into_iter().into_set(), routes)
    }

    /// [`Self::of_crate`] of the collected `structs` and `scanned` route files:
    /// compiled once, not once for each kind of iterator.
    fn of_files<'a>(
        structs: &[&'a StructMetadata],
        scanned: BTreeSet<&'a Path>,
        routes: &'a [StoredRouteInfo],
    ) -> Self {
        // One spelling of each route file: a stored route's is the compiler's, as
        // a type's is (`src/routes/a.rs`), a scanned file is absolute.
        let stored = routes.iter().filter_map(|route| route.file_path.as_deref());
        let stored: BTreeSet<&Path> = stored.map(Path::new).into_set();
        let cwd = crate::schema_macro::file_cache::current_dir();
        let key = |file: &Path| crate::collector::route_file_key(file, &cwd);
        let keys: HashSet<String> = stored.iter().map(|file| key(file)).collect();
        let unstored = scanned
            .into_iter()
            .filter(|file| !keys.contains(&key(file)));
        let route_files: BTreeSet<&Path> = stored.iter().copied().chain(unstored).into_set();
        let declaring: BTreeSet<&str> = structs
            .iter()
            .filter_map(|meta| source_file(meta))
            .into_set();
        let files = declaring
            .into_iter()
            .map(Path::new)
            .chain(route_files.iter().copied());
        let files: BTreeSet<&Path> = files.into_set();
        let scopes = files.into_iter().filter_map(homonyms::Scope::of);
        let mut scopes: Vec<homonyms::Scope<'_>> = scopes.into_list();

        let (shared, names) = Self::among(structs);
        let written = homonyms::Written::of(&scopes, &route_files, routes);
        let aliases = aliases::Aliases::of(structs, &names, &scopes, &written);
        // The type an alias stands for is written with the names of its own file.
        scopes.extend(aliases.files().into_iter().filter_map(homonyms::Scope::of));
        let mut renamed = Vec::new();
        for import in scopes.iter().flat_map(homonyms::Scope::imports) {
            if let Some(source) = import.path.last()
                && *source != import.name
                && import.name != "_"
            {
                renamed.push((source.clone(), import.name.clone()));
            }
        }
        let mut shared = shared.with_renames(structs, renamed);
        for (name, documented) in homonyms::homonyms(structs, names, &scopes, &written, &aliases) {
            shared.idents.insert(name.to_string());
            shared.paths.extend(registered(documented));
        }
        shared.imported = aliases::imported(&scopes, &aliases.names);
        shared.aliases = aliases.names;
        shared.find_alike(structs);
        shared
    }

    /// With the imports that rename a documented type (`use
    /// crate::models::User as UserModel;`, a pair of `renamed`): the new name is
    /// no component, so the type conversion documented a use of it as any value.
    /// It is resolved like a shared ident instead, through the scope of the
    /// module that writes it, down to the declaration it renames. So is the new
    /// name of a type of another crate the parser knows by its own (`use
    /// axum::extract::Path as AxumPath;`, [`Self::undocumented`]).
    ///
    /// Only a rename of an ident some documented type declares, of a name the
    /// parser knows, or of such a rename counts.
    fn with_renames(
        mut self,
        structs: &[&StructMetadata],
        mut renamed: Vec<(String, String)>,
    ) -> Self {
        if renamed.is_empty() {
            return self;
        }
        renamed.sort_unstable();
        // The declarations of the idents the renames name, on either side.
        let mut declared: HashMap<&str, Vec<(String, Declared)>> = renamed
            .iter()
            .flat_map(|(source, name)| [source.as_str(), name.as_str()])
            .map(|ident| (ident, Vec::new()))
            .collect();
        for meta in structs {
            if let Some(declarations) = declared.get_mut(declared_ident(meta)) {
                declarations.extend(registered(meta));
            }
        }
        // A rename of a rename (`use api::U as UserModel;` after `use
        // models::User as U;`) is found once the first one is.
        loop {
            let before = self.idents.len();
            for (source, name) in &renamed {
                if declared[source.as_str()].is_empty()
                    && !self.idents.contains(source)
                    && !is_known_type_name(source)
                {
                    continue;
                }
                self.idents.insert(name.clone());
                // The new name may be another type's own ident too.
                for ident in [source, name] {
                    self.paths.extend(declared[ident.as_str()].iter().cloned());
                }
            }
            if self.idents.len() == before {
                return self;
            }
        }
    }

    /// What the path `segments`, written in `module` (`["crate", ..]`), names.
    /// The path is resolved in the module's scope, then followed through the
    /// `use`s that only pass the name on: `crate::api::Page` for a `pub use
    /// crate::b::Page;` in `api`, or a parent's private import named by
    /// `super::Page`, is what that module means by `Page`. However long the
    /// chain of `use`s, it is followed to its end: a name left unresolved is
    /// looked up by its ident alone, which may be another module's type. Two
    /// `use`s naming each other (which rustc rejects) end at the path seen twice.
    ///
    /// A `type` alias ends it. One nothing can be written in the place of (a
    /// `#[cfg]` nobody can decide here, a constant it takes) is a type nobody
    /// documents, or, when its name is one a documented type has, the path it
    /// stands for (its arguments are not read).
    ///
    /// A name no text of the module has is the type a macro writes there, when one (and
    /// one alone) is documented.
    fn meaning(&self, segments: &[String], module: &[String]) -> Meaning {
        let Some(mut path) = self.in_scope(segments, module) else {
            let here = [module, segments].concat();
            let declared = |path: &[String]| self.paths.get(&path.join("::"));
            let written = match declared(&here) {
                Some(_) => Some(here),
                None => self.declared_at(&here),
            };
            let written = written.filter(|path| declared(path).is_some_and(|it| !it.twice));
            return written.map_or(Meaning::Open, Meaning::Declaration);
        };
        let shared = segments.last().is_some_and(|name| self.shares(name));
        let mut seen = HashSet::new();
        while !self.paths.contains_key(&path.join("::")) {
            if path.first().is_some_and(|root| is_foreign_root(root)) {
                return Meaning::Undocumented(path);
            }
            let next = path
                .split_last()
                .and_then(|(name, owner)| self.in_scope(std::slice::from_ref(name), owner));
            let Some(mut next) = next else {
                return Meaning::Open;
            };
            if next == path {
                // The module declares the name itself.
                if let Some(declaration) = self.declared_at(&path) {
                    return Meaning::Declaration(declaration);
                }
                let declared = path.split_last();
                let read = declared.and_then(|(name, owner)| alias(owner, name));
                if let Some(Alias::Of(alias)) = read {
                    return Meaning::Alias(path, alias);
                }
                let target = declared.filter(|_| shared).and_then(|(name, owner)| {
                    let alias = type_alias(owner, name)?;
                    in_scope(&alias.segments, owner)
                });
                let Some(target) = target else {
                    return Meaning::Undocumented(path);
                };
                next = target;
            }
            if !seen.insert(std::mem::replace(&mut path, next)) {
                return Meaning::Open;
            }
        }
        Meaning::Declaration(path)
    }

    /// [`in_scope`], off the imports of the module's file where they tell.
    fn in_scope(&self, segments: &[String], module: &[String]) -> Option<Vec<String>> {
        if let [name] = segments
            && let Some(path) = self.imported.get(module).and_then(|names| names.get(name))
        {
            return Some(path.clone());
        }
        in_scope(segments, module)
    }

    /// The registered path of the documented type the module tree finds at
    /// `path`, when that is another one: the type of a file a `#[path]` loads is
    /// registered by the file's place on disk, and of the types several modules
    /// declare alike one is.
    fn declared_at(&self, path: &[String]) -> Option<Vec<String>> {
        if let Some(documented) = self.alike.get(&path.join("::")) {
            return Some(documented.clone());
        }
        let (name, owner) = path.split_last()?;
        let here = self.paths.iter().filter(|(registered, declared)| {
            registered.rsplit("::").next() == Some(name.as_str())
                && declared
                    .identity
                    .as_deref()
                    .and_then(tree_module)
                    .as_deref()
                    == Some(owner)
        });
        let registered = here.map(|(registered, _)| registered).min()?;
        Some(registered.split("::").map(str::to_string).into_list())
    }

    /// What to write for `written`, which names the undocumented type at `path`:
    /// - that path, when it is a type of another crate the parser knows by its own
    ///   name (`AxumPath<u32>` is `axum::extract::Path<u32>`) and an import renamed
    ///   it, or a documented type is called like it;
    /// - that path with a leading `::` (an empty first segment), which names no
    ///   documented type, when the lookup by name would find one;
    /// - `None` (as written) when it finds none either.
    fn undocumented(&self, written: &[String], path: Vec<String>) -> Option<Vec<String>> {
        let documented = |ident: &str| {
            self.paths.iter().any(|(path, declared)| {
                declared.schema == ident || path.rsplit("::").next() == Some(ident)
            })
        };
        // `use ::axum::Json as Body;` starts with an empty segment.
        let path: Vec<String> = path.into_iter().filter(|s| !s.is_empty()).into_list();
        let (root, name, ident) = (path.first()?, path.last()?, written.last()?);
        let known = root != "crate" && is_known_type_name(name);
        if known && (is_known_crate(root) || !documented(name)) {
            return (ident != name || documented(name)).then_some(path);
        }
        documented(ident).then(|| std::iter::once(String::new()).chain(path).into_list())
    }

    /// Whether every use of every ident means what the lookup by name finds
    /// (the usual crate): nothing is ever rewritten or refused.
    pub fn is_empty(&self) -> bool {
        self.idents.is_empty() && self.ambiguous.is_empty() && self.aliases.is_empty()
    }

    /// The texts a `type` alias called `name` may stand for (none for any other
    /// name).
    pub(super) fn alias(&self, name: &str) -> &[String] {
        self.aliases.get(name).map_or(&[], Vec::as_slice)
    }

    /// The crate paths a use of a shared or renamed ident may resolve to.
    pub(super) fn declarations(&self) -> impl Iterator<Item = &str> {
        self.paths.keys().map(String::as_str)
    }

    /// Whether the lookup by name may answer `ident` with another type than the
    /// one a use means.
    fn shares(&self, ident: &str) -> bool {
        self.idents.contains(ident) || self.ambiguous.contains_key(ident)
    }

    /// Whether `ident` is one a use of has to be resolved.
    fn names(&self, ident: &str) -> bool {
        self.shares(ident) || self.aliases.contains_key(ident)
    }

    /// Whether `text` holds the name of such an ident (the parse decides whether it
    /// names a type there).
    fn may_name(&self, text: &str) -> bool {
        let shared = self.idents.iter().chain(self.ambiguous.keys());
        let mut names = shared.chain(self.aliases.keys());
        names.any(|name| aliases::holds(text, name))
    }

    /// The error for a use of the ambiguous `ident` that resolves to none of its
    /// declarations.
    fn refusal(&self, ident: &str) -> syn::Error {
        let names = self.ambiguous.get(ident).map_or(&[][..], Vec::as_slice);
        let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).into_list();
        syn::Error::new(
            proc_macro2::Span::call_site(),
            format!(
                "ambiguous type `{ident}`: `#[schema(name = ...)]` registers it as {} — \
                 the OpenAPI generator cannot tell which one a use of `{ident}` means; \
                 write its module path, import it with a `use`, or rename one of the Rust types",
                names.join(" and "),
            ),
        )
    }

    /// `sig` with every bare shared ident named through the scope of `module`
    /// (`["crate", ..]`), `None` when nothing changes. An error for a use of an
    /// ambiguous ident nothing resolves.
    pub fn qualify_signature(
        &self,
        sig: &syn::Signature,
        module: &[String],
    ) -> syn::Result<Option<syn::Signature>> {
        if self.is_empty() {
            return Ok(None);
        }
        let mut qualified = sig.clone();
        let mut rewrite = Qualify::new(self, module, &sig.generics);
        rewrite.rewrite(NodeMut::Signature(&mut qualified));
        Ok(rewrite.finish()?.then_some(qualified))
    }

    /// The type `text` (a `responses = [..]` entry) with every bare shared
    /// ident named through the scope of `module`; `None` when nothing changes
    /// (or `text` is no type). An error as for [`Self::qualify_signature`].
    pub fn qualify_type(&self, text: &str, module: &[String]) -> syn::Result<Option<String>> {
        if !self.may_name(text) {
            return Ok(None);
        }
        let Ok(mut ty) = syn::parse_str::<syn::Type>(text) else {
            return Ok(None);
        };
        let mut rewrite = Qualify::new(self, module, &syn::Generics::default());
        rewrite.rewrite(NodeMut::Type(&mut ty));
        Ok(rewrite
            .finish()?
            .then(|| quote::ToTokens::to_token_stream(&ty).to_string()))
    }

    /// The definition of `meta` with every bare shared ident its fields (and the
    /// types its attributes name) use resolved in its own module; `None` when
    /// nothing changes. An error as for [`Self::qualify_signature`], naming the
    /// schema. A type whose module is not known (an editor's expansion has no
    /// source positions) resolves nothing.
    pub fn qualify_definition(&self, meta: &StructMetadata) -> syn::Result<Option<String>> {
        let (definition, refused) = self.resolve_definition(meta);
        let Some(error) = refused else {
            return Ok(definition);
        };
        let place = format!("{error} (in the definition of `{}`)", meta.name);
        Err(syn::Error::new(error.span(), place))
    }

    /// [`Self::qualify_definition`] with a use nothing resolves left as it is
    /// written, and the refusal of the first of them.
    pub fn resolve_definition(
        &self,
        meta: &StructMetadata,
    ) -> (Option<String>, Option<syn::Error>) {
        if !self.may_name(&meta.definition) {
            return (None, None);
        }
        let Ok(mut item) = syn::parse_str::<syn::Item>(&meta.definition) else {
            return (None, None);
        };
        let generics = match &item {
            syn::Item::Struct(item) => item.generics.clone(),
            syn::Item::Enum(item) => item.generics.clone(),
            _ => return (None, None),
        };
        // Its names are those of its module, which a `#[path]` may load from anywhere.
        let module = meta.source_identity.as_deref().and_then(tree_module);
        let module = module.or_else(|| declaring_module(meta));
        let module = module.unwrap_or_default();
        let mut rewrite = Qualify::new(self, &module, &generics);
        // Its own ident is the type itself, wherever it is declared.
        rewrite.own = Some(declared_ident(meta));
        rewrite.rewrite(NodeMut::Item(&mut item));
        let changed = rewrite.changed;
        let definition = changed.then(|| quote::ToTokens::to_token_stream(&item).to_string());
        (definition, rewrite.finish().err())
    }

    /// `metadata` with the definitions of [`Self::qualify_definition`]
    /// (borrowed when none changes): every later lookup, memo and comparison of
    /// the generation then reads one consistent text per struct.
    pub fn qualified<'a>(
        &self,
        metadata: &'a CollectedMetadata,
    ) -> syn::Result<Cow<'a, CollectedMetadata>> {
        let mut resolved = Cow::Borrowed(metadata);
        if self.is_empty() {
            return Ok(resolved);
        }
        for (index, meta) in metadata.structs.iter().enumerate() {
            if let Some(definition) = self.qualify_definition(meta)? {
                resolved.to_mut().structs[index].definition = definition;
            }
        }
        Ok(resolved)
    }

    /// What the route-cache key must cover of this resolution, sorted: the
    /// declarations of the shared idents, and every struct definition that may
    /// name one. `resolved` gives the definition as it reads once resolved
    /// (its file's imports decide, which the stored text does not show), or the
    /// error it is refused with, and leaves out the ones nothing changes in;
    /// otherwise the stored text.
    pub fn key_material<'a>(
        &self,
        structs: impl IntoIterator<Item = &'a StructMetadata>,
        resolved: bool,
    ) -> Vec<String> {
        let mut material: Vec<String> = self
            .paths
            .iter()
            .map(|(path, declared)| format!("{path}\u{0}{}", declared.schema))
            .into_list();
        material.extend(structs.into_iter().filter_map(|meta| {
            let definition = if resolved {
                self.qualify_definition(meta)
                    .unwrap_or_else(|error| Some(error.to_string()))?
            } else {
                self.may_name(&meta.definition)
                    .then(|| meta.definition.clone())?
            };
            Some(format!("{}\u{0}{definition}", meta.name))
        }));
        material.sort_unstable();
        material
    }
}

/// How each shared ident resolves in each of `modules` (the route files with
/// their modules: a handler signature is resolved in its own) that may name it,
/// for the route-cache key. The answer follows the module's imports, a glob's
/// target included, so it is asked through the file cache: a tracked computation
/// records every file it read. Empty for a crate without a shared ident.
pub fn resolutions_in(shared: &SharedIdents, modules: &[(&Path, Vec<String>)]) -> Vec<String> {
    let idents: BTreeSet<&String> = shared
        .idents
        .iter()
        .chain(shared.ambiguous.keys())
        .into_set();
    let resolution = |module: &[String], ident: &String| {
        let target = match shared.meaning(std::slice::from_ref(ident), module) {
            Meaning::Declaration(path) => path.join("::"),
            Meaning::Undocumented(path) => format!("::{}", path.join("::")),
            Meaning::Alias(path, alias) => format!("{} = {alias:?}", path.join("::")),
            Meaning::Open => String::new(),
        };
        format!("{}\u{0}{ident}\u{0}{target}", module.join("::"))
    };
    let mut resolutions = Vec::new();
    for (file, module) in modules {
        // The scope of a module is a parse of its file.
        let named = idents
            .iter()
            .filter(|ident| crate::collector::may_name(file, ident));
        resolutions.extend(named.map(|ident| resolution(module, ident)));
    }
    resolutions
}

/// The stored signature and `responses = [..]` types of each of `routes` that
/// change once their shared idents are resolved in the handler's module
/// (`module_of` its file), as resolved, sorted: for the route-cache key. A
/// signature may name a shared ident by a path (`m::Page`, `super::Page`)
/// that [`resolutions_in`] does not ask about, and the files such a path is
/// followed through are inputs of the tracked computation that asks here.
pub fn stored_resolutions(
    shared: &SharedIdents,
    routes: &[StoredRouteInfo],
    module_of: impl Fn(&Path) -> Vec<String>,
) -> Vec<String> {
    let mut resolutions = Vec::new();
    for route in routes {
        let Some(file) = route.file_path.as_deref() else {
            continue;
        };
        let responses = route.typed_responses.iter().flatten();
        let named = |text: &str| shared.may_name(text);
        if !named(&route.fn_sig_str) && !responses.clone().any(|(_, ty)| named(ty)) {
            continue;
        }
        let module = module_of(Path::new(file));
        // A refused use is an answer of its own: the error it is refused with.
        let refused = |error: syn::Error| Some(error.to_string());
        let signature = syn::parse_str::<syn::Signature>(&route.fn_sig_str)
            .ok()
            .and_then(|sig| {
                let sig = shared.qualify_signature(&sig, &module);
                sig.map_or_else(refused, |sig| {
                    sig.map(|sig| quote::ToTokens::to_token_stream(&sig).to_string())
                })
            });
        let types = responses
            .filter_map(|(_, ty)| shared.qualify_type(ty, &module).unwrap_or_else(refused));
        resolutions.extend(
            signature
                .into_iter()
                .chain(types)
                .map(|resolved| format!("{file}\u{0}{}\u{0}{resolved}", route.fn_name)),
        );
    }
    resolutions.sort_unstable();
    resolutions
}

/// Rewrites the bare shared idents of the types it visits (see the module
/// docs).
struct Qualify<'a> {
    shared: &'a SharedIdents,
    module: &'a [String],
    /// The item's own type parameters: `T` is no import, whatever its name.
    parameters: HashSet<String>,
    /// Those around the use of the alias whose type is visited: a name of it that is
    /// called like one is written by its path.
    around: HashSet<String>,
    /// The ident of the definition being rewritten.
    own: Option<&'a str>,
    changed: bool,
    /// The first ambiguous ident a use of names none of its declarations.
    unresolved: Option<String>,
    /// What the path just visited stands for, when it named a `type` alias.
    target: Option<syn::Type>,
    /// Whether a name called like one of the parameters `around` has no path.
    open: bool,
    /// How many aliases the type visited stands behind, and how many more the use
    /// around it may be expanded into.
    depth: usize,
    expansions: usize,
}

impl<'a> Qualify<'a> {
    fn new(shared: &'a SharedIdents, module: &'a [String], generics: &syn::Generics) -> Self {
        Self {
            shared,
            module,
            parameters: generics
                .type_params()
                .map(|parameter| ident_text(&parameter.ident))
                .collect(),
            around: HashSet::new(),
            own: None,
            changed: false,
            unresolved: None,
            target: None,
            open: false,
            depth: 0,
            expansions: 0,
        }
    }

    /// Whether anything was rewritten; the refusal of a use left open.
    fn finish(self) -> syn::Result<bool> {
        self.unresolved
            .map_or(Ok(self.changed), |ident| Err(self.shared.refusal(&ident)))
    }

    /// The crate path (a module-scoped key of the conversion) of the
    /// declaration the path `segments`, ending in a shared ident, names in the
    /// module. `None` when it is no such declaration, or already written so: a
    /// bare ambiguous ident nothing resolves is noted as unresolved, and the type
    /// an alias given `arguments` stands for as the `target`.
    fn declaration(
        &mut self,
        segments: &[String],
        arguments: &syn::PathArguments,
    ) -> Option<Vec<String>> {
        // The item's own type parameter (`T`, `T::Page`) is no import.
        if self.parameters.contains(segments.first()?) {
            return None;
        }
        match self.shared.meaning(segments, self.module) {
            Meaning::Declaration(path) => return (path != segments).then_some(path),
            Meaning::Undocumented(path) => return self.shared.undocumented(segments, path),
            Meaning::Alias(path, alias) => return self.alias(segments, path, &alias, arguments),
            Meaning::Open => {}
        }
        let ident = segments.last()?;
        if let Some(path) = self.shared.only.get(ident) {
            return Some(path.clone());
        }
        // A path keeps the lookup by its module, a definition naming its own
        // ident means itself (`parse_component_schemas`).
        if segments.len() == 1
            && self.own != Some(ident)
            && self.unresolved.is_none()
            && self.shared.ambiguous.contains_key(ident)
        {
            self.unresolved = Some(ident.clone());
        }
        None
    }

    /// [`Self::declaration`] of `segments` when they name the `alias` declared as
    /// `path`.
    fn alias(
        &mut self,
        segments: &[String],
        path: Vec<String>,
        alias: &TypeAlias,
        arguments: &syn::PathArguments,
    ) -> Option<Vec<String>> {
        if self.depth == 0 {
            self.expansions = MAX_ALIAS_EXPANSIONS;
        }
        self.target = self.expand(&path[..path.len() - 1], alias, arguments);
        if self.target.is_some() {
            return None;
        }
        self.shared.undocumented(segments, path)
    }
}

impl Rewriter for Qualify<'_> {
    fn rewrite(&mut self, node: NodeMut<'_>) {
        match node {
            // The types the document reads off an attribute (`#[schema(value_type =
            // Page)]`, `#[serde(into = "Page")]`); any other text of one (`rename =
            // "Page"`) names no type.
            NodeMut::Attribute(attribute) => {
                let rewrite = std::cell::RefCell::new(self);
                rewrite_attribute_types(std::slice::from_mut(attribute), &|ty| {
                    let mut ty = ty.clone();
                    rewrite.borrow_mut().rewrite(NodeMut::Type(&mut ty));
                    ty
                });
            }
            NodeMut::Type(ty) => {
                // The generic arguments first: `Page<Item>` may name two shared idents.
                walk_mut(self, NodeMut::Type(ty));
                if let syn::Type::Path(path) = ty {
                    self.type_path(path);
                }
                // The type in the place of an alias may be no path.
                if let Some(target) = self.target.take() {
                    *ty = target;
                    self.changed = true;
                }
            }
            node => walk_mut(self, node),
        }
    }
}

impl Qualify<'_> {
    /// Rewrites the path `node` itself; the types in its arguments are done.
    fn type_path(&mut self, node: &mut syn::TypePath) {
        let segments = &mut node.path.segments;
        if node.path.leading_colon.is_some()
            && let Some(first) = segments.first_mut()
            && is_own_name(&ident_text(&first.ident))
        {
            first.ident = segment_ident("crate");
            node.path.leading_colon = None;
            self.changed = true;
        }
        // Only a plain path whose last segment is a shared ident names a
        // declaration: `m::Page<T>`, never `<T as Trait>::Page`,
        // `::krate::Page` of another crate or `Wrapper<T>::Page`.
        let resolved = |segment: &syn::PathSegment| {
            let name = ident_text(&segment.ident);
            self.shared.names(&name) || self.around.contains(&name)
        };
        if !segments.last().is_some_and(resolved)
            || node.qself.is_some()
            || node.path.leading_colon.is_some()
            || segments
                .iter()
                .rev()
                .skip(1)
                .any(|s| !s.arguments.is_none())
        {
            return;
        }
        let written: Vec<String> = segments.iter().map(|s| ident_text(&s.ident)).into_list();
        let arguments = segments
            .last_mut()
            .map(|tail| std::mem::take(&mut tail.arguments))
            .unwrap_or_default();
        let named = self.declaration(&written, &arguments);
        let path = named.or_else(|| self.apart_from_parameters(&written));
        let Some(path) = path else {
            if let Some(tail) = segments.last_mut() {
                tail.arguments = arguments;
            }
            return;
        };
        // An empty first segment is a leading `::`.
        let named = path.iter().filter(|segment| !segment.is_empty());
        *segments = named
            .map(|segment| syn::PathSegment::from(segment_ident(segment)))
            .collect();
        // The generic arguments stay with the type: on the last segment.
        if let Some(tail) = segments.last_mut() {
            tail.arguments = arguments;
        }
        if path.first().is_some_and(String::is_empty) {
            node.path.leading_colon = Some(syn::token::PathSep::default());
        }
        self.changed = true;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_ambiguous;

#[cfg(test)]
mod tests_external;

#[cfg(test)]
mod tests_homonyms;

#[cfg(test)]
mod tests_known_names;
