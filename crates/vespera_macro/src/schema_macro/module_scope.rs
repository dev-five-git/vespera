//! Module-tree resolution and per-module name scopes.
//!
//! `schema_type!` copies field types and serde function paths out of a source
//! struct that usually lives in ANOTHER module, so every name written there
//! must be re-expressed as a path that resolves at the macro call site. That
//! needs two things this module provides:
//!
//! - **Where a module lives** ([`module_items`]): `crate::a::b` is looked up
//!   in `src/a/b.rs` / `src/a/b/mod.rs` (fast path, also for crates without a
//!   root file on disk), then by walking the module tree from the crate root
//!   (`src/lib.rs` / `src/main.rs`, or the test / example / bench / binary
//!   root, see [`super::crate_layout`]) through `mod x;` declarations — honouring
//!   `#[path = "..."]` — and inline `mod x { ... }` blocks.
//! - **What a name means inside it** ([`ModuleScope`] / [`resolve_name`]):
//!   `use` imports (private imports must not be re-exported through the
//!   module path: `E0603`), locally defined items, child modules and glob
//!   imports.

use crate::gather::Gather as _;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::file_cache;

mod aliases;
mod attribute_macros;
mod declared;
mod file_lines;
mod functions;
mod import_namespace;
mod inline_chain;
mod module_items;
mod reexport;
mod reroot;
mod struct_index;
mod tokens;
pub use aliases::{
    Alias, AliasTarget, MAX_ALIAS_DEPTH, MAX_ALIAS_EXPANSIONS, SegmentArgs, TypeAlias,
    type_arguments,
};
use attribute_macros::inert_on_module;
pub(in crate::schema_macro) use attribute_macros::{inert, under_attribute_macro};
use declared::located;
pub use declared::{
    ModuleIndex, declared_module_of, declares_sibling_file, file_index, module_index,
};
#[cfg(test)]
pub use declared::{module_inputs, module_walks};
#[cfg(test)]
pub use file_lines::item_module_chain;
pub use file_lines::{FileLines, inline_chain_at, item_lines_in_chain, item_module_chain_cached};
pub use functions::Found;
pub use inline_chain::{InlineChains, inline_chain_in};
use module_items::ModuleNames;
pub(in crate::schema_macro) use reexport::readable_through;
#[cfg(test)]
pub use struct_index::struct_in_items;
pub use struct_index::{definition_counts, file_struct, module_struct, unique_nested_struct};
mod visibility;
pub(in crate::schema_macro) use visibility::{
    Namespace, first_unreadable_segment, path_readable_from, readable_from,
};

/// The file a `path = ".."` meta names (`None` for another meta or a value
/// that is not a string literal).
fn path_value(meta: &syn::Meta) -> Option<String> {
    let syn::Meta::NameValue(nv) = meta else {
        return None;
    };
    if !nv.path.is_ident("path") {
        return None;
    }
    match &nv.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Some(lit.value()),
        _ => None,
    }
}

/// The `#[path]` of a module: a literal `#[path = ".."]`, else the one of a
/// `#[cfg_attr(p, path = "..")]` whose `p` is statically true (R71-MR1-L1).
fn path_attr(attrs: &[syn::Attribute]) -> Option<String> {
    attrs
        .iter()
        .find_map(|attr| path_value(&attr.meta))
        .or_else(|| {
            super::cfg_eval::cfg_attr_metas(attrs)
                .into_iter()
                .filter(|(predicate, _)| super::cfg_eval::statically_active(predicate))
                .find_map(|(_, meta)| path_value(&meta))
        })
}

/// Whether a `#[cfg_attr(p, path = ..)]` of `attrs` has a `p` the macro cannot
/// decide: the module may or may not be redirected, so it is not read
/// (R71-MR1-L1).
fn path_undecided(attrs: &[syn::Attribute]) -> bool {
    super::cfg_eval::cfg_attr_metas(attrs)
        .iter()
        .any(|(predicate, meta)| {
            matches!(meta, syn::Meta::NameValue(nv) if nv.path.is_ident("path"))
                && !super::cfg_eval::statically_active(predicate)
                && !super::cfg_eval::statically_false(predicate)
        })
}

fn ident_name(ident: &syn::Ident) -> String {
    crate::parser::strip_raw_prefix_owned(ident.to_string())
}

/// Module segments below the crate root (`crate::a::b` -> `[a, b]`), or
/// `None` for relative (`self` / `super`) paths and for an external
/// `::krate::..` path (its leading empty segment, R22-SM3-02: `Path::join`
/// would probe a rooted `/entities/..` file instead of the crate's `src`).
fn crate_relative(module_path: &[String]) -> Option<&[String]> {
    let rest = match module_path.first().map(String::as_str) {
        Some("crate") => &module_path[1..],
        _ => module_path,
    };
    (!rest
        .iter()
        .any(|s| s.is_empty() || s == "self" || s == "super" || s == "crate"))
    .then_some(rest)
}

/// Whether `src/a/b.rs` (below `src`) can stand for the module
/// `crate::a::b` (`segments`): no parent module file on disk (the crate
/// roots `roots` for `a`, `src/a.rs` / `src/a/mod.rs` for `b`) declares a
/// segment with a `#[path]` redirect (or one `#[cfg]` twin of it) or as an
/// inline `mod b { .. }` — the module then lives elsewhere and only the
/// declaration-aware tree walk finds it. A parent that is not on disk
/// keeps the fast path (trees without a crate root).
pub fn fast_path_is_plain<S: AsRef<str>>(src: &Path, roots: &[PathBuf], segments: &[S]) -> bool {
    segments.iter().enumerate().all(|(level, segment)| {
        let segment = segment.as_ref();
        let parents: Vec<PathBuf> = if level == 0 {
            roots.to_vec()
        } else {
            let joined: Vec<&str> = segments[..level].iter().map(AsRef::as_ref).into_list();
            let joined = joined.join("/");
            vec![
                src.join(format!("{joined}.rs")),
                src.join(joined).join("mod.rs"),
            ]
        };
        !parents.iter().any(|parent| redirected(parent, segment))
    })
}

/// Whether `file` declares `segment` inline or with `#[path]` (or an undecided
/// `cfg_attr` path), cfg twins included; `false` for a file that does not
/// parse. Read off the file's cached index ([`file_index`]).
fn redirected(file: &Path, segment: &str) -> bool {
    file_index(file).is_some_and(|index| {
        index.mods.iter().any(|module| {
            module.name == segment
                && (module.inline.is_some() || module.path.is_some() || module.undecided)
        })
    })
}

/// The items of the module at `module_path` (`crate::a::b` or `a::b`): a full
/// parse of the file it is in, what the module's index is held against. Nothing a
/// macro asks reads them: the index has it, or where it is written ([`module_struct`],
/// [`dto_input`]).
#[cfg(test)]
pub fn module_items(module_path: &[String]) -> Option<Vec<syn::Item>> {
    let module = located(module_path)?;
    let file = file_cache::get_parsed_file(&module.file)?;
    // The inline modules around it in that file, as the walk that found it went
    // through them: the first one of each name the build keeps.
    let inline = &module_path[module_path.len() - module.inline.len()..];
    inline.iter().try_fold(file.items, |items, name| {
        let mut modules = items.into_iter().filter_map(|item| match item {
            syn::Item::Mod(module) if ident_name(&module.ident) == *name => Some(module),
            _ => None,
        });
        let module = modules.find(|module| !super::cfg_eval::compiled_out(&module.attrs))?;
        module.content.map(|(_, items)| items)
    })
}

/// The absolute module (`crate::..`) of `file` in the crate being compiled
/// (`None` without a crate layout).
pub fn file_module(file: &Path) -> Option<Vec<String>> {
    Some(super::crate_layout::crate_layout()?.module_path_of(file))
}

/// What a name of a module's value namespace is: an identifier pattern names
/// a constant or a unit struct, and binds over a function (`garde_paths`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::schema_macro) enum ValueKind {
    Const,
    Static,
    Fn,
    UnitStruct,
    TupleStruct,
}

impl ValueKind {
    /// The value-namespace kind of `item` (`None` for a braced struct and
    /// every other item that names no value).
    fn of(item: &syn::Item) -> Option<Self> {
        match item {
            syn::Item::Const(_) => Some(Self::Const),
            syn::Item::Static(_) => Some(Self::Static),
            syn::Item::Fn(_) => Some(Self::Fn),
            syn::Item::Struct(item) => match item.fields {
                syn::Fields::Unit => Some(Self::UnitStruct),
                syn::Fields::Unnamed(_) => Some(Self::TupleStruct),
                syn::Fields::Named(_) => None,
            },
            _ => None,
        }
    }
}

/// The names visible inside one module.
pub struct ModuleScope {
    /// The module (`crate::..`).
    path: Vec<String>,
    /// `use` imports: local name -> the normalized path of every import of that
    /// name, in source order. One name may import a struct and a fn (or a
    /// module and a fn), one per namespace (R72-SM4-L1); [`Self::import_in`]
    /// picks the one a namespace uses. The chained-import rerooting and the
    /// glob heads read the last import of a name, so a name imported twice
    /// through another import's head keeps the last one (a documented limit).
    pub imports: HashMap<String, Vec<Vec<String>>>,
    /// Normalized bases of `use base::*` imports, in source order.
    pub globs: Vec<Vec<String>>,
    /// What the module's file has of it: its items ([`ModuleNames`]), and what
    /// each import and glob is read at and under (R87-SM3-B3-L1, R98-SM3-L1).
    index: Arc<ModuleIndex>,
}

impl ModuleScope {
    /// The scope of the module at `module_path`, whose items are in `index`.
    fn build(index: &Arc<ModuleIndex>, module_path: &[String]) -> Self {
        let names = &index.names;
        let mut imports = HashMap::<String, Vec<Vec<String>>>::new();
        for import in &names.imports {
            let paths = imports.entry(import.name.clone()).or_default();
            paths.push(import.path_in(module_path, names));
        }
        let globs = names.globs.iter();
        let mut scope = Self {
            path: module_path.to_vec(),
            imports,
            globs: globs
                .map(|glob| glob.path_in(module_path, names))
                .into_list(),
            index: Arc::clone(index),
        };
        scope.reroot_chained_imports();
        scope
    }

    /// The names the module's items define and import, as written.
    fn names(&self) -> &ModuleNames {
        &self.index.names
    }

    /// Whether this module defines `name` in the namespace `ns` (R71-SM3-L1): a
    /// fn does not stand in for a type of the same name, or the reverse.
    pub(in crate::schema_macro) fn defines(&self, name: &str, ns: Namespace) -> bool {
        self.names().items(ns).contains_key(name) || ns == Namespace::Type && self.generates(name)
    }

    /// Whether a `schema_type!` of this module writes the type `name` beside its
    /// DTO: an inline relation type, or a `relation_adapters` wrapper.
    fn generates(&self, name: &str) -> bool {
        let generated = &self.names().generated;
        name.contains('_')
            && generated
                .iter()
                .any(|dto| name.starts_with(&dto.inline_types) || name.starts_with("__Vespera"))
    }

    /// The crate-wide path of `name`, named in `ns`, when this module (at
    /// `module_path`) imports it or defines it in that namespace. A local
    /// definition in `ns` beats an import whose target does not define `name`
    /// there, or whose target cannot be read: an explicit import and a local
    /// item never share a namespace in valid Rust (E0255), so such an import
    /// is the other namespace's item (`use super::Status;` a struct beside a
    /// local `fn Status`, R89-SM3-L1; `use other_crate::Foo;` a braced struct
    /// beside a local `fn Foo`, R92-SM3-L1). Glob imports are not in
    /// `imports`, so a local item already beats them.
    fn lookup(&self, name: &str, module_path: &[String], ns: Namespace) -> Option<Vec<String>> {
        let local = self.defines(name, ns);
        if let Some(import) = self.import_in(name, ns)
            && (!local || import_namespace::target_defines(import, ns) == Some(true))
        {
            return Some(import.clone());
        }
        local.then(|| {
            module_path
                .iter()
                .cloned()
                .chain([name.to_string()])
                .into_list()
        })
    }

    /// The crate-wide path of the type `name` when this module imports it by
    /// name or defines it ([`Self::lookup`]).
    pub fn type_path(&self, name: &str) -> Option<Vec<String>> {
        self.lookup(name, &self.path, Namespace::Type)
    }

    /// What the value `name` the module defines is (`None`: it defines no
    /// value of that name).
    pub(in crate::schema_macro) fn value_kind(&self, name: &str) -> Option<ValueKind> {
        self.names().value_kinds.get(name).copied()
    }

    /// The glob imports of this module a name used in `importer` comes
    /// through (a private glob re-exports nothing outside its scope), each
    /// with its `#[cfg(..)]` conditions (as text).
    pub(in crate::schema_macro) fn globs_readable_from<'a>(
        &'a self,
        importer: &'a [String],
    ) -> impl Iterator<Item = (&'a Vec<String>, &'a [String])> {
        self.globs_with_cfgs()
            .enumerate()
            .filter(|(index, _)| self.glob_admits(*index, importer))
            .map(|(_, glob)| glob)
    }

    /// Every glob import of this module with its `#[cfg(..)]` conditions (as
    /// text).
    pub(in crate::schema_macro) fn globs_with_cfgs(
        &self,
    ) -> impl Iterator<Item = (&Vec<String>, &[String])> {
        let written = self.names().globs.iter();
        self.globs
            .iter()
            .zip(written.map(|glob| glob.cfgs.as_slice()))
    }

    /// Whether the module defines an enum `name`.
    pub(in crate::schema_macro) fn is_enum(&self, name: &str) -> bool {
        self.names().enum_variants.contains_key(name)
    }

    /// The variants of the enum `enum_name` the module defines (none when it
    /// defines no such enum).
    pub(in crate::schema_macro) fn variants(&self, enum_name: &str) -> &[String] {
        let variants = self.names().enum_variants.get(enum_name);
        variants.map_or(&[], Vec::as_slice)
    }

    /// Whether the module defines the enum `enum_name` with a variant `variant`.
    pub fn has_variant(&self, enum_name: &str, variant: &str) -> bool {
        self.variants(enum_name).iter().any(|name| name == variant)
    }

    /// Whether the module glob-imports a `sea_orm` prelude (`DateTime`,
    /// `Date`, `Time`, `Json`, ... are then SeaORM's aliases).
    pub fn has_sea_orm_glob(&self) -> bool {
        self.globs.iter().any(|glob| {
            glob.iter()
                .find(|s| !s.is_empty())
                .is_some_and(|s| s == "sea_orm")
        })
    }
}

/// The module the leading `self` / `super` run of `path` names, written inside
/// `module`, and what follows the run. `self` is the module itself
/// (`self::super::x` is `super::x`), each `super` its parent, the crate root
/// at the least.
pub fn relative_base<'a>(path: &'a [String], module: &'a [String]) -> (&'a [String], &'a [String]) {
    let mut run = path.iter();
    let length = run
        .position(|s| s != "self" && s != "super")
        .unwrap_or(path.len());
    let (run, rest) = path.split_at(length);
    let supers = run.iter().filter(|s| *s == "super").count();
    let keep = module.len().saturating_sub(supers).max(1);
    (&module[..keep.min(module.len())], rest)
}

/// Module path (`crate::..`) -> its scope, per crate layout.
type ScopeCache = file_cache::PerLayout<Vec<String>, Option<Arc<ModuleScope>>>;

thread_local! {
    static SCOPES: RefCell<ScopeCache> = const { RefCell::new(file_cache::PerLayout::new()) };
}

/// A scope shared across threads: crate layout, module path, feature set.
type SharedScopeKey = (
    Option<super::crate_layout::CrateLayout>,
    Vec<String>,
    Option<Vec<String>>,
);

/// The scope of the module at `module_path` (absolute, `crate::..`). `None`
/// when the module is not found.
///
/// A scope holds only `String`s, so it is kept across macro invocations
/// while every file its lookup opened — or probed and found missing — is
/// unchanged (`file_cache::Tracked`, re-checked once per invocation). It reads
/// nothing but the index of the module's file: a glob's target is opened when
/// a name is resolved through it.
pub fn module_scope(module_path: &[String]) -> Option<Arc<ModuleScope>> {
    // Another thread may have built it already (`file_cache::Shared`); the
    // feature set `#[cfg]`s are read with is part of that key.
    static SHARED: file_cache::Shared<SharedScopeKey, Option<Arc<ModuleScope>>> =
        file_cache::Shared::new();
    if module_path.first().is_none_or(|first| first != "crate") {
        return None;
    }
    let layout = super::crate_layout::crate_layout();
    let layout = layout.as_ref();
    let cached = SCOPES.with(|scopes| scopes.borrow_mut().get(layout, module_path));
    if let Some(scope) = cached {
        return scope;
    }
    let features = super::cfg_eval::feature_set();
    let shared_key = (layout.cloned(), module_path.to_vec(), features);
    let entry = file_cache::Tracked::compute(|| {
        SHARED.get_or_compute(shared_key, || {
            let module = located(module_path)?;
            Some(Arc::new(ModuleScope::build(&module.index, module_path)))
        })
    });
    let scope = entry.peek().clone();
    SCOPES.with(|scopes| {
        let mut scopes = scopes.borrow_mut();
        scopes.insert(layout, module_path.to_vec(), entry);
    });
    scope
}

/// `module_path` (`crate::a::b` or `a::b`) written from the crate root, one key per
/// module; `None` for a path that names no module of the crate.
fn from_crate_root(module_path: &[String]) -> Option<std::borrow::Cow<'_, [String]>> {
    let segments = crate_relative(module_path)?;
    Some(if segments.len() < module_path.len() {
        module_path.into()
    } else {
        let root = std::iter::once("crate".to_string());
        std::borrow::Cow::Owned(root.chain(segments.iter().cloned()).into_list())
    })
}

/// The input of the `schema_type!` item that writes the type `name` into the module at
/// `module_path` (`crate::a::b` or `a::b`), as its file has it: the first one the
/// build keeps. `None` for a type nothing in the file shows to be made by one.
pub fn dto_input(module_path: &[String], name: &str) -> Option<String> {
    let module = located(module_path)?;
    let name = name.strip_prefix("r#").unwrap_or(name);
    let mut dtos = module.index.names.generated.iter();
    let input = dtos.find(|dto| dto.name == name)?.input.clone();
    let content = file_cache::get_file_content(&module.file)?;
    content.get(input).map(str::to_owned)
}

/// The target of the `type name = ..;` alias of the module at `module`
/// (`crate::a::b` or `a::b`), read off its cached scope. `None` when the module cannot
/// be found or declares no such alias.
pub fn type_alias(module: &[String], name: &str) -> Option<AliasTarget> {
    let scope = module_scope(&from_crate_root(module)?)?;
    scope.names().type_aliases.get(name).cloned()
}

/// What the `type` alias `name` (without a raw prefix) of the module at `module` stands
/// for, read like [`type_alias`].
pub fn alias(module: &[String], name: &str) -> Option<Alias> {
    let scope = module_scope(&from_crate_root(module)?)?;
    scope.names().aliases.get(name).cloned()
}

/// The name of the DTO the `schema_type!` item `item` writes into its module.
pub fn generated_name(item: &syn::Item) -> Option<String> {
    module_items::generated_dto(item, 0).map(|dto| dto.name)
}

/// What a name written inside a module refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// A path usable from anywhere in the crate.
    Path(Vec<String>),
    /// Nothing in the module's scope names it (prelude / unknown).
    Unknown,
}

/// Resolve the path `segments`, written inside the module `module_path`.
///
/// `Unknown` is returned for single names the module neither defines nor
/// imports explicitly (std prelude types, glob imports that cannot be
/// pinned down) and for every name when the module cannot be located.
pub fn resolve_name(segments: &[String], module_path: &[String]) -> Resolved {
    resolve_name_in(segments, module_path, Namespace::Type)
}

/// [`resolve_name`] for a path whose last segment is a value (a serde
/// `default` / `with` path): a glob import brings in the value of that name,
/// so a glob's private type of the same name does not hide a later glob's
/// value (R70-SM3-L1).
pub fn resolve_value_name(segments: &[String], module_path: &[String]) -> Resolved {
    resolve_name_in(segments, module_path, Namespace::Value)
}

/// [`resolve_name`] with the namespace of the path's last segment (`ns`); the
/// segments before it are modules or types.
fn resolve_name_in(segments: &[String], module_path: &[String], ns: Namespace) -> Resolved {
    let Some(first) = segments.first() else {
        return Resolved::Unknown;
    };
    match first.as_str() {
        "crate" | "" => return Resolved::Path(segments.to_vec()),
        "self" | "super" if module_path.first().is_some_and(|s| s == "crate") => {
            return Resolved::Path(relative_path(segments, module_path, ns));
        }
        _ => {}
    }
    let Some(scope) = module_scope(module_path) else {
        return Resolved::Unknown;
    };
    let rest = segments[1..].iter().cloned();
    // `first` is the last segment only for a one-segment path.
    let first_ns = if segments.len() == 1 {
        ns
    } else {
        Namespace::Type
    };
    if let Some(mut path) = scope.lookup(first, module_path, first_ns) {
        // `use enums::Status;` where `enums` came in through a glob.
        let head_ns = if path.len() == 1 {
            first_ns
        } else {
            Namespace::Type
        };
        if let Some(head) = path.first().filter(|head| !is_path_root(head))
            && !scope.imports.contains_key(head)
            && !scope.defines(head, Namespace::Type)
            && let Some(base) = glob_lookup(&scope, head, module_path, head_ns)
        {
            path = base.into_iter().chain(path.into_iter().skip(1)).into_list();
        }
        return Resolved::Path(path.into_iter().chain(rest).into_list());
    }
    // Crate-internal glob imports: the first glob module naming `first`
    // (`kinds::Kind` through `use super::*;` too).
    glob_lookup(&scope, first, module_path, first_ns).map_or(Resolved::Unknown, |path| {
        Resolved::Path(path.into_iter().chain(rest).into_list())
    })
}

/// `self::X` / `super::X..` written inside `module_path`: the module the
/// relative prefix names, then `X` as that module's own scope sees it. An
/// import there resolves to its use target (`self::Status` for a private
/// `use super::enums::Status;` is `crate::models::enums::Status`, the path
/// `memo::Status` would be E0603); a local item, or a name the module does
/// not know, keeps the normalized module path.
fn relative_path(segments: &[String], module_path: &[String], ns: Namespace) -> Vec<String> {
    let (target, rest) = relative_base(segments, module_path);
    let Some((name, tail)) = rest.split_first() else {
        return target.to_vec();
    };
    // Only the last segment is named in `ns`; the ones before it are modules.
    let name_ns = if tail.is_empty() { ns } else { Namespace::Type };
    module_scope(target)
        // A glob import of the target names it too (R30-SM3-L1): `self::X`
        // is the target's own scope, globs included, as `resolve_name` sees it.
        .and_then(|scope| {
            scope
                .lookup(name, target, name_ns)
                .or_else(|| glob_lookup(&scope, name, target, name_ns))
        })
        .unwrap_or_else(|| target.iter().chain([name]).cloned().into_list())
        .into_iter()
        .chain(tail.iter().cloned())
        .into_list()
}

/// A path root that never names an import.
fn is_path_root(segment: &str) -> bool {
    matches!(segment, "crate" | "" | "self" | "super")
}

/// `name` through the crate-internal glob imports of `scope` (the module at
/// `module_path`): the first glob module that imports or defines it, skipping
/// a name the importer cannot read (a glob import only brings in the names
/// visible to the importer: private, `pub(self)`, narrower `pub(in ..)`).
fn glob_lookup(
    scope: &ModuleScope,
    name: &str,
    module_path: &[String],
    ns: Namespace,
) -> Option<Vec<String>> {
    glob_lookup_through(scope, name, module_path, ns, &mut Vec::new())
}

/// [`glob_lookup`] with the glob modules searched so far (`searched`): a
/// glob target that itself glob-re-exports the name (`pub use self::types::*;`
/// in the target, R23-SM3-01) is searched one level further, each module once.
///
/// A module met again needs no second search: the answer depends on the name
/// and the importer, so one whose search has ended found nothing, and one still
/// being searched goes on when this one returns. Modules that glob-import each
/// other end that way too. (Skipping only the modules still being searched
/// walked every path through the globs: 8.9 million modules for a name that ten
/// of them, each importing all the others, do not define.)
fn glob_lookup_through(
    scope: &ModuleScope,
    name: &str,
    module_path: &[String],
    ns: Namespace,
    searched: &mut Vec<Vec<String>>,
) -> Option<Vec<String>> {
    let nested = !searched.is_empty();
    for (index, glob) in scope.globs.iter().enumerate() {
        // A glob reached through another glob is only followed when the
        // importer can read that glob (R87-SM3-B3-L1).
        let unreadable = nested && !scope.glob_admits(index, module_path);
        if glob.first().is_none_or(|s| s != "crate") || unreadable || searched.contains(glob) {
            continue;
        }
        let Some(target) = module_scope(glob) else {
            continue;
        };
        // Any item or import the importer cannot read (private, `pub(self)`,
        // a narrower `pub(in ..)` / `pub(super)`) in the namespace the name is
        // used in is not brought in (R68-SM3-L1, R70-SM3-L1).
        if !target.item_readable_in(name, ns, Some(module_path)) {
            continue;
        }
        let found = target.lookup(name, glob, ns).or_else(|| {
            searched.push(glob.clone());
            glob_lookup_through(&target, name, module_path, ns, searched)
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

pub use tokens::{path_tokens, segment_ident};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_generated;
#[cfg(test)]
mod tests_globs;
#[cfg(test)]
mod tests_path_heads;
#[cfg(test)]
mod tests_round12;
#[cfg(test)]
mod tests_round71;
#[cfg(test)]
mod tests_round72;
#[cfg(test)]
mod tests_round87;
#[cfg(test)]
mod tests_round92;
#[cfg(test)]
mod tests_round98;
