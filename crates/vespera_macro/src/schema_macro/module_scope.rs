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

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use quote::quote;

use super::file_cache;

mod aliases;
mod attribute_macros;
mod declared;
mod file_lines;
mod import_namespace;
mod inline_chain;
mod module_items;
mod reroot;
mod struct_index;
mod tokens;
pub use aliases::{AliasTarget, SegmentArgs};
use attribute_macros::inert_on_module;
pub(in crate::schema_macro) use attribute_macros::{inert, under_attribute_macro};
pub use declared::{declared_module_of, declares_sibling_file};
#[cfg(test)]
pub use file_lines::item_module_chain;
pub use file_lines::{
    FileLines, inline_chain_at, item_lines_in_chain, item_module_chain_cached, renamed_imports,
};
use file_lines::{InlineMod, file_lines};
pub use inline_chain::inline_chain_in;
use module_items::{extern_crate_import, item_attrs, item_ident};
#[cfg(test)]
pub use struct_index::{index_builds, struct_in_items};
pub use struct_index::{module_struct, retained as retained_struct_indexes};
mod visibility;
pub(in crate::schema_macro) use visibility::{
    Namespace, first_unreadable_segment, path_readable_from, readable_from,
};

/// Items of one module plus the location state needed to descend further.
#[derive(Clone)]
struct Cursor {
    items: Vec<syn::Item>,
    /// Directory of the file the items come from.
    file_dir: PathBuf,
    /// `lib.rs` / `main.rs` / `mod.rs` / `#[path]`-loaded file.
    mod_rs: bool,
    /// File stem of a non-mod-rs file (`b` for `a/b.rs`).
    stem: String,
    /// Inline `mod x { .. }` components walked inside the current file.
    inline: Vec<String>,
}

fn open_file(path: &Path, force_mod_rs: bool) -> Option<Cursor> {
    let file = file_cache::get_parsed_file(path)?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    // A `lib.rs` / `main.rs` below the crate root is an ordinary module
    // file (rustc reads its children from `<dir>/main/`); the roots are
    // opened with `force_mod_rs`.
    let mod_rs = force_mod_rs || stem == "mod";
    Some(Cursor {
        items: file.items,
        file_dir: path.parent()?.to_path_buf(),
        mod_rs,
        stem,
        inline: Vec::new(),
    })
}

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

/// Step from `cursor` into its child module `segment` (a cfg twin the
/// compiler drops is skipped: `#[cfg(feature = "pg")] #[path = ..] mod m;`).
fn descend(cursor: Cursor, segment: &str) -> Option<Cursor> {
    let module = cursor.items.iter().find_map(|item| match item {
        syn::Item::Mod(module)
            if ident_name(&module.ident) == segment
                && !super::cfg_eval::compiled_out(&module.attrs) =>
        {
            Some(module)
        }
        _ => None,
    })?;
    let custom_path = path_attr(&module.attrs);
    if custom_path.is_none() && path_undecided(&module.attrs) {
        return None;
    }
    if let Some((_, items)) = &module.content {
        let mut inline = cursor.inline.clone();
        inline.push(custom_path.unwrap_or_else(|| segment.to_string()));
        return Some(Cursor {
            items: items.clone(),
            inline,
            ..cursor
        });
    }
    let mut base = if cursor.mod_rs {
        cursor.file_dir.clone()
    } else {
        cursor.file_dir.join(&cursor.stem)
    };
    base.extend(&cursor.inline);
    if let Some(custom) = custom_path {
        let file = if cursor.inline.is_empty() {
            cursor.file_dir.join(custom)
        } else {
            base.join(custom)
        };
        return open_file(&file, true);
    }
    open_file(&base.join(format!("{segment}.rs")), false)
        .or_else(|| open_file(&base.join(segment).join("mod.rs"), true))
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
            let joined: Vec<&str> = segments[..level].iter().map(AsRef::as_ref).collect();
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
/// parse. Read off the file's cached `mod` index ([`FileLines::decls`]).
fn redirected(file: &Path, segment: &str) -> bool {
    file_lines(file).is_some_and(|lines| {
        lines.decls.iter().any(|module| {
            module.name == segment
                && (module.inline.is_some() || module.path.is_some() || module.undecided)
        })
    })
}

/// The items of the module at `module_path` (`crate::a::b` or `a::b`).
pub fn module_items(module_path: &[String]) -> Option<Vec<syn::Item>> {
    let segments = crate_relative(module_path)?;
    let layout = super::crate_layout::crate_layout()?;
    let src = &layout.module_dir;
    // Fast path: the longest prefix that is a module file of its own, then
    // inline / nested modules below it. Works for trees without a crate root
    // and costs no root walk for the common `src/a/b.rs` layout. A prefix a
    // parent declares with `#[path]` / inline is no file of its own.
    for split in (1..=segments.len()).rev() {
        if !fast_path_is_plain(src, &layout.roots, &segments[..split]) {
            continue;
        }
        let joined = segments[..split].join("/");
        let file = open_file(&src.join(format!("{joined}.rs")), false)
            .or_else(|| open_file(&src.join(&joined).join("mod.rs"), true));
        if let Some(cursor) = file {
            if let Some(found) = descend_all(cursor, &segments[split..]) {
                return Some(found.items);
            }
            break;
        }
    }
    layout
        .roots
        .iter()
        .find_map(|root| descend_all(open_file(root, true)?, segments))
        .map(|cursor| cursor.items)
}

/// The absolute module (`crate::..`) of `file` in the crate being compiled
/// (`None` without a crate layout).
pub fn file_module(file: &Path) -> Option<Vec<String>> {
    Some(super::crate_layout::crate_layout()?.module_path_of(file))
}

fn descend_all(mut cursor: Cursor, segments: &[String]) -> Option<Cursor> {
    for segment in segments {
        cursor = descend(cursor, segment)?;
    }
    Some(cursor)
}

/// The struct `name` defined anywhere in `items` (inline modules included)
/// when exactly one such struct exists, with the inline module chain.
/// Structs and inline modules the compiler drops by `#[cfg]` do not count.
pub fn unique_nested_struct(items: &[syn::Item], name: &str) -> Option<(String, Vec<String>)> {
    fn walk(
        items: &[syn::Item],
        name: &str,
        chain: &mut Vec<String>,
        found: &mut Vec<(String, Vec<String>)>,
    ) {
        for item in items {
            match item {
                syn::Item::Struct(item)
                    if ident_name(&item.ident) == name
                        && !super::cfg_eval::compiled_out(&item.attrs) =>
                {
                    found.push((quote!(#item).to_string(), chain.clone()));
                }
                syn::Item::Mod(module) if !super::cfg_eval::compiled_out(&module.attrs) => {
                    if let Some((_, inner)) = &module.content {
                        chain.push(ident_name(&module.ident));
                        walk(inner, name, chain, found);
                        chain.pop();
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    walk(items, name, &mut Vec::new(), &mut found);
    if found.len() == 1 { found.pop() } else { None }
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
#[derive(Debug, Default)]
#[cfg_attr(test, derive(PartialEq))]
pub struct ModuleScope {
    /// `use` imports: local name -> the normalized path of every import of that
    /// name, in source order. One name may import a struct and a fn (or a
    /// module and a fn), one per namespace (R72-SM4-L1); [`Self::import_in`]
    /// picks the one a namespace uses. The chained-import rerooting and the
    /// glob heads read the last import of a name, so a name imported twice
    /// through another import's head keeps the last one (a documented limit).
    pub imports: HashMap<String, Vec<Vec<String>>>,
    /// Items defined in the module (types, fns, consts, statics, traits, mods).
    pub locals: HashSet<String>,
    /// The items a type / module path segment names (every item but the value
    /// ones below).
    type_locals: HashSet<String>,
    /// The items a value path names: `fn` / `const` / `static` (R71-SM3-L1).
    value_locals: HashSet<String>,
    /// Normalized bases of `use base::*` imports.
    pub globs: Vec<Vec<String>>,
    /// Each glob's readable scope (`visibility.rs`), index-aligned with
    /// `globs`: a private glob import brings nothing into a module outside
    /// its scope, so a name re-exported through it is not followed there
    /// (R87-SM3-B3-L1).
    glob_read_scopes: Vec<Option<Vec<String>>>,
    /// Each glob's `#[cfg(..)]` conditions as text, index-aligned with
    /// `globs`: a glob import written out again elsewhere (`garde_paths`)
    /// keeps the conditions the compiler reads it under.
    glob_cfgs: Vec<Vec<String>>,
    /// Each type / module item's readable scope (`visibility.rs`): `None` for a
    /// `pub` item. An import keeps its own in `import_read_scopes`.
    read_scopes: HashMap<String, Option<Vec<String>>>,
    /// Each import's readable scope, index-aligned with `imports[name]`: a name
    /// imported in two namespaces (a `pub` fn beside a private struct) reads
    /// each namespace at its own import's visibility (R98-SM3-L1).
    import_read_scopes: HashMap<String, Vec<Option<Vec<String>>>>,
    /// The same for the value namespace (`fn` / `const` / `static`): a name
    /// there never decides a module or type segment of the same name
    /// (R69-SM3-L1).
    value_read_scopes: HashMap<String, Option<Vec<String>>>,
    /// The module's `type` aliases with a path target (`aliases.rs`).
    type_aliases: HashMap<String, AliasTarget>,
    /// The variant names of each enum the module defines (a glob import of
    /// the enum names them; `garde_paths` reads them from this cached scope).
    enum_variants: HashMap<String, Vec<String>>,
    /// What each value-namespace name the module defines is.
    value_kinds: HashMap<String, ValueKind>,
}

impl ModuleScope {
    fn build(items: &[syn::Item], module_path: &[String]) -> Self {
        let mut scope = Self::default();
        // Items and imports the compiler drops by `#[cfg]` name nothing.
        let items: Vec<&syn::Item> = items
            .iter()
            .filter(|item| !super::cfg_eval::compiled_out(item_attrs(item)))
            .collect();
        scope.type_aliases = aliases::alias_targets(&items);
        for item in &items {
            let Some((ident, vis)) = item_ident(item) else {
                continue;
            };
            let name = ident_name(ident);
            if let Some(kind) = ValueKind::of(item) {
                scope.value_kinds.insert(name.clone(), kind);
            }
            if let syn::Item::Enum(item_enum) = item {
                let variants = item_enum
                    .variants
                    .iter()
                    .map(|variant| ident_name(&variant.ident))
                    .collect();
                scope.enum_variants.insert(name.clone(), variants);
            }
            // A `fn` / `const` / `static` lives in the value namespace, apart
            // from the types and modules a path segment names: its visibility
            // must not overwrite a same-named `mod` / type entry (R69-SM3-L1).
            let (read_scopes, names) = if matches!(
                item,
                syn::Item::Fn(_) | syn::Item::Const(_) | syn::Item::Static(_)
            ) {
                (&mut scope.value_read_scopes, &mut scope.value_locals)
            } else {
                (&mut scope.read_scopes, &mut scope.type_locals)
            };
            read_scopes.insert(name.clone(), visibility::read_scope(vis, module_path));
            names.insert(name.clone());
            scope.locals.insert(name);
        }
        for item in &items {
            let (added, vis) = match item {
                syn::Item::Use(item_use) => {
                    let mut prefix = Vec::new();
                    if item_use.leading_colon.is_some() {
                        prefix.push(String::new());
                    }
                    // Collect this `use` into an empty map (`collect_use` never
                    // reads the imports so far), then fold it in: the names it
                    // newly adds are known without cloning every earlier key.
                    let earlier = std::mem::take(&mut scope.imports);
                    let globs_before = scope.globs.len();
                    scope.collect_use(&item_use.tree, &mut prefix, module_path);
                    // The globs this `use` added read at its own visibility
                    // (R87-SM3-B3-L1).
                    let glob_scope = visibility::read_scope(&item_use.vis, module_path);
                    let added = scope.globs.len() - globs_before;
                    scope
                        .glob_read_scopes
                        .extend(std::iter::repeat_n(glob_scope, added));
                    let cfgs: Vec<String> = super::field_attrs::field_cfgs(&item_use.attrs)
                        .iter()
                        .map(|cfg| quote!(#cfg).to_string())
                        .collect();
                    scope.glob_cfgs.extend(std::iter::repeat_n(cfgs, added));
                    (
                        std::mem::replace(&mut scope.imports, earlier),
                        &item_use.vis,
                    )
                }
                syn::Item::ExternCrate(item_crate) => {
                    (extern_crate_import(item_crate), &item_crate.vis)
                }
                _ => continue,
            };
            for (key, paths) in added {
                // A private import is not nameable from outside its module
                // either (`crate::models::Status` through `use enums::Status;`).
                let read_scope = visibility::read_scope(vis, module_path);
                scope
                    .import_read_scopes
                    .entry(key.clone())
                    .or_default()
                    .extend(std::iter::repeat_n(read_scope, paths.len()));
                scope.imports.entry(key).or_default().extend(paths);
            }
        }
        scope.reroot_chained_imports();
        scope
    }

    /// Records one import of `name`: a name may be imported more than once, in
    /// different namespaces (R72-SM4-L1).
    fn add_import(&mut self, name: String, path: Vec<String>) {
        self.imports.entry(name).or_default().push(path);
    }

    fn collect_use(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>, module: &[String]) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(ident_name(&path.ident));
                self.collect_use(&path.tree, prefix, module);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let ident = ident_name(&name.ident);
                if ident == "self" {
                    if let Some(last) = prefix.last().cloned() {
                        let path = normalize_use_path(prefix, module, &self.type_locals);
                        self.add_import(last, path);
                    }
                } else {
                    let path = self.item_path(prefix, ident.clone(), module);
                    self.add_import(ident, path);
                }
            }
            syn::UseTree::Rename(rename) => {
                let alias = ident_name(&rename.rename);
                if alias != "_" {
                    let ident = ident_name(&rename.ident);
                    let path = if ident == "self" {
                        normalize_use_path(prefix, module, &self.type_locals)
                    } else {
                        self.item_path(prefix, ident, module)
                    };
                    self.add_import(alias, path);
                }
            }
            syn::UseTree::Glob(_) => {
                self.globs
                    .push(normalize_use_path(prefix, module, &self.type_locals));
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.collect_use(item, prefix, module);
                }
            }
        }
    }

    /// The path of the item `name` a `use prefix::name;` of `module` imports.
    /// Whatever goes on after its first segment, or globs it, names a module or a
    /// type there: beside `pub async fn uuid()`, `use uuid::Uuid;` is the
    /// crate's. Only a lone name is imported from every namespace.
    fn item_path(&self, prefix: &mut Vec<String>, name: String, module: &[String]) -> Vec<String> {
        let heads = if prefix.is_empty() {
            &self.locals
        } else {
            &self.type_locals
        };
        prefix.push(name);
        let path = normalize_use_path(prefix, module, heads);
        prefix.pop();
        path
    }

    /// Whether this module defines `name` in the namespace `ns` (R71-SM3-L1): a
    /// fn does not stand in for a type of the same name, or the reverse.
    pub(in crate::schema_macro) fn defines(&self, name: &str, ns: Namespace) -> bool {
        match ns {
            Namespace::Type => self.type_locals.contains(name),
            Namespace::Value => self.value_locals.contains(name),
        }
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
                .collect()
        })
    }

    /// What the value `name` the module defines is (`None`: it defines no
    /// value of that name).
    pub(in crate::schema_macro) fn value_kind(&self, name: &str) -> Option<ValueKind> {
        self.value_kinds.get(name).copied()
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
        let cfgs = self.glob_cfgs.iter().map(Vec::as_slice);
        self.globs.iter().zip(cfgs)
    }

    /// Whether the module defines an enum `name`.
    pub(in crate::schema_macro) fn is_enum(&self, name: &str) -> bool {
        self.enum_variants.contains_key(name)
    }

    /// The variants of the enum `enum_name` the module defines (none when it
    /// defines no such enum).
    pub(in crate::schema_macro) fn variants(&self, enum_name: &str) -> &[String] {
        self.enum_variants.get(enum_name).map_or(&[], Vec::as_slice)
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

/// Re-root a path written inside `module` (absolute `crate::..` segments) so
/// it resolves from anywhere in the crate. External crate paths stay as
/// written; a leading `::` is kept as an empty first segment.
fn normalize_use_path(path: &[String], module: &[String], locals: &HashSet<String>) -> Vec<String> {
    match path.first().map(String::as_str) {
        Some("crate" | "") | None => path.to_vec(),
        Some("self" | "super") => {
            let (base, rest) = relative_base(path, module);
            base.iter().chain(rest).cloned().collect()
        }
        Some(first) if locals.contains(first) && !module.is_empty() => {
            module.iter().chain(path).cloned().collect()
        }
        Some(_) => path.to_vec(),
    }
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
/// unchanged (`file_cache::Tracked`, re-checked once per invocation): each
/// `schema_type!` otherwise re-parsed its source model's file, one more per
/// relation and one per glob target.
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
            module_items(module_path).map(|items| Arc::new(ModuleScope::build(&items, module_path)))
        })
    });
    let scope = entry.peek().clone();
    SCOPES.with(|scopes| {
        let mut scopes = scopes.borrow_mut();
        scopes.insert(layout, module_path.to_vec(), entry);
    });
    scope
}

/// The scope of the module at `module_path` (`crate::a::b`) built from
/// `items`, its items, when this thread keeps none for it: [`struct_index`]
/// parses a module for its struct definitions, and the lookup that asked wants
/// the module's scope next. `None` when the thread has the scope.
fn scope_from(module_path: &[String], items: &[syn::Item]) -> Option<Arc<ModuleScope>> {
    let layout = super::crate_layout::crate_layout();
    let kept = SCOPES.with(|scopes| scopes.borrow_mut().get(layout.as_ref(), module_path));
    kept.is_none()
        .then(|| Arc::new(ModuleScope::build(items, module_path)))
}

/// Keeps a scope of [`scope_from`], computed from the inputs `deps`.
fn keep_scope(module_path: &[String], scope: Arc<ModuleScope>, deps: file_cache::Deps) {
    let layout = super::crate_layout::crate_layout();
    let entry = file_cache::Tracked::of(Some(scope), deps);
    SCOPES.with(|scopes| {
        let mut scopes = scopes.borrow_mut();
        scopes.insert(layout.as_ref(), module_path.to_vec(), entry);
    });
}

/// `module_path` (`crate::a::b` or `a::b`, as [`module_items`] reads both)
/// written from the crate root, one key per module; `None` for a path that
/// names no module of the crate.
fn from_crate_root(module_path: &[String]) -> Option<std::borrow::Cow<'_, [String]>> {
    let segments = crate_relative(module_path)?;
    Some(if segments.len() < module_path.len() {
        module_path.into()
    } else {
        let root = std::iter::once("crate".to_string());
        root.chain(segments.iter().cloned()).collect()
    })
}

/// The target of the `type name = ..;` alias of the module at `module` (as
/// [`module_items`] reads it: `crate::a::b` or `a::b`), read off its cached
/// scope. `None` when the module cannot be found or declares no such alias.
pub fn type_alias(module: &[String], name: &str) -> Option<AliasTarget> {
    let scope = module_scope(&from_crate_root(module)?)?;
    scope.type_aliases.get(name).cloned()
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
            && !scope.type_locals.contains(head)
            && let Some(base) = glob_lookup(&scope, head, module_path, head_ns)
        {
            path = base.into_iter().chain(path.into_iter().skip(1)).collect();
        }
        return Resolved::Path(path.into_iter().chain(rest).collect());
    }
    // Crate-internal glob imports: the first glob module naming `first`
    // (`kinds::Kind` through `use super::*;` too).
    glob_lookup(&scope, first, module_path, first_ns).map_or(Resolved::Unknown, |path| {
        Resolved::Path(path.into_iter().chain(rest).collect())
    })
}

/// `self::X` / `super::X..` written inside `module_path`: the module the
/// relative prefix names, then `X` as that module's own scope sees it. An
/// import there resolves to its use target (`self::Status` for a private
/// `use super::enums::Status;` is `crate::models::enums::Status`, the path
/// `memo::Status` would be E0603); a local item, or a name the module does
/// not know, keeps the normalized module path.
fn relative_path(segments: &[String], module_path: &[String], ns: Namespace) -> Vec<String> {
    let prefix = segments
        .iter()
        .take_while(|s| *s == "self" || *s == "super")
        .count();
    let target = normalize_use_path(&segments[..prefix], module_path, &HashSet::new());
    let Some((name, tail)) = segments[prefix..].split_first() else {
        return target;
    };
    // Only the last segment is named in `ns`; the ones before it are modules.
    let name_ns = if tail.is_empty() { ns } else { Namespace::Type };
    module_scope(&target)
        // A glob import of the target names it too (R30-SM3-L1): `self::X`
        // is the target's own scope, globs included, as `resolve_name` sees it.
        .and_then(|scope| {
            scope
                .lookup(name, &target, name_ns)
                .or_else(|| glob_lookup(&scope, name, &target, name_ns))
        })
        .unwrap_or_else(|| target.iter().chain([name]).cloned().collect())
        .into_iter()
        .chain(tail.iter().cloned())
        .collect()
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
