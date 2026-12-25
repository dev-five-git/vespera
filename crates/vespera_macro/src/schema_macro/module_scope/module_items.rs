//! What the items of one module say about names, as they are written: the part
//! of a [`super::ModuleScope`] that does not depend on where the module sits in
//! the crate. It is read off the one fallback parse of the module's file with
//! the rest of its index (`declared::ModuleIndex`), so a scope costs no parse
//! of its own.

use crate::gather::Gather as _;
use std::collections::HashMap;
use std::ops::Range;

use proc_macro2::TokenTree;
use quote::quote;

use super::super::inline_types::inline_type_prefix;
use super::aliases::{Alias, AliasTarget, alias_targets, aliases};
use super::visibility::Vis;
use super::{Namespace, ValueKind, ident_name, relative_base};
use crate::schema_macro::{cfg_eval, field_attrs};

/// The names the items of a module define and import (of the items the build
/// keeps: one the compiler drops by `#[cfg]` names nothing).
#[derive(Debug, Default)]
pub(super) struct ModuleNames {
    /// The items a type / module path segment names (every item but the value
    /// ones below), each with its visibility.
    types: HashMap<String, Vis>,
    /// The items a value path names: `fn` / `const` / `static` (R71-SM3-L1). A
    /// name here never decides a module or type of the same name, or its
    /// visibility (R69-SM3-L1).
    values: HashMap<String, Vis>,
    /// The names `use` and `extern crate .. as ..` items import, in source
    /// order.
    pub(super) imports: Vec<Import>,
    /// The glob imports, in source order.
    pub(super) globs: Vec<Glob>,
    /// The `type` aliases with a path target (`aliases.rs`).
    pub(super) type_aliases: HashMap<String, AliasTarget>,
    /// Every `type` alias, as what it stands for (`aliases.rs`).
    pub(super) aliases: HashMap<String, Alias>,
    /// The variant names of each enum (a glob import of the enum names them;
    /// `garde_paths` reads them from the module's cached scope).
    pub(super) enum_variants: HashMap<String, Vec<String>>,
    /// What each value-namespace name is.
    pub(super) value_kinds: HashMap<String, ValueKind>,
    /// The DTOs the `schema_type!` items write into the module, in source order.
    pub(super) generated: Vec<GeneratedDto>,
}

/// The `pub struct Dto` a `schema_type!(Dto from ..)` item writes into its module.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct GeneratedDto {
    /// Its name, without a raw prefix.
    pub(super) name: String,
    /// What the names of its inline relation types start with (`Dto_<Field>`, or
    /// `Name_<Field>` with `name = "Name"`).
    pub(super) inline_types: String,
    /// The bytes of the macro's input in the text of the file.
    pub(super) input: Range<usize>,
}

impl ModuleNames {
    /// The names of `items`, whose spans count the bytes of the file's text from
    /// `base`.
    pub(super) fn of(items: &[syn::Item], base: usize) -> Self {
        let items: Vec<&syn::Item> = items
            .iter()
            .filter(|item| !cfg_eval::compiled_out(item_attrs(item)))
            .into_list();
        let mut names = Self {
            type_aliases: alias_targets(&items),
            aliases: aliases(&items),
            ..Self::default()
        };
        for item in items {
            match item {
                syn::Item::Use(item) => names.add_use(item),
                syn::Item::ExternCrate(item) => names.imports.extend(extern_crate_import(item)),
                _ => names.add_item(item, base),
            }
        }
        names
    }

    fn add_item(&mut self, item: &syn::Item, base: usize) {
        let Some((ident, vis)) = item_ident(item) else {
            if let Some(dto) = generated_dto(item, base) {
                self.types.insert(dto.name.clone(), Vis::Public);
                self.generated.push(dto);
            }
            return;
        };
        let name = ident_name(ident);
        if let Some(kind) = ValueKind::of(item) {
            self.value_kinds.insert(name.clone(), kind);
        }
        if let syn::Item::Enum(item) = item {
            let variants = item.variants.iter();
            let variants = variants
                .map(|variant| ident_name(&variant.ident))
                .into_list();
            self.enum_variants.insert(name.clone(), variants);
        }
        // A `fn` / `const` / `static` lives in the value namespace, apart from
        // the types and modules a path segment names: its visibility must not
        // overwrite a same-named `mod` / type entry (R69-SM3-L1).
        let names = match item {
            syn::Item::Fn(_) | syn::Item::Const(_) | syn::Item::Static(_) => &mut self.values,
            _ => &mut self.types,
        };
        names.insert(name, Vis::of(vis));
    }

    fn add_use(&mut self, item: &syn::ItemUse) {
        let mut prefix = Vec::new();
        if item.leading_colon.is_some() {
            prefix.push(String::new());
        }
        let first = self.globs.len();
        self.add_tree(&item.tree, &mut prefix, &Vis::of(&item.vis));
        if first < self.globs.len() {
            let cfgs = field_attrs::field_cfgs(&item.attrs);
            let cfgs: Vec<String> = cfgs.iter().map(|cfg| quote!(#cfg).to_string()).into_list();
            for glob in &mut self.globs[first..] {
                glob.cfgs.clone_from(&cfgs);
            }
        }
    }

    /// Adds what `tree` imports, written below the path `prefix`.
    fn add_tree(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>, vis: &Vis) {
        let (item, name) = match tree {
            syn::UseTree::Path(path) => {
                prefix.push(ident_name(&path.ident));
                self.add_tree(&path.tree, prefix, vis);
                prefix.pop();
                return;
            }
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.add_tree(tree, prefix, vis);
                }
                return;
            }
            syn::UseTree::Glob(_) => {
                self.globs.push(Glob {
                    path: prefix.clone(),
                    vis: vis.clone(),
                    cfgs: Vec::new(),
                });
                return;
            }
            syn::UseTree::Name(name) => (ident_name(&name.ident), None),
            syn::UseTree::Rename(name) => (ident_name(&name.ident), Some(ident_name(&name.rename))),
        };
        let mut path = prefix.clone();
        let target = if item == "self" {
            Target::Scope
        } else {
            path.push(item);
            Target::Item
        };
        // `use a::b;` and `use a::b::{self};` name `b`.
        if let Some(name) = name.or_else(|| path.last().cloned())
            && name != "_"
        {
            self.imports.push(Import {
                name,
                path,
                target,
                vis: vis.clone(),
            });
        }
    }

    /// The items named in `ns`: a fn does not stand in for a type of the same
    /// name, or the reverse (R71-SM3-L1).
    pub(super) fn items(&self, ns: Namespace) -> &HashMap<String, Vis> {
        match ns {
            Namespace::Type => &self.types,
            Namespace::Value => &self.values,
        }
    }
}

/// One name a module imports.
#[derive(Debug)]
pub(super) struct Import {
    pub(super) name: String,
    /// The path as written (`""` first: a leading `::`), without the `self` of
    /// `use a::b::{self};`.
    path: Vec<String>,
    target: Target,
    pub(super) vis: Vis,
}

/// What an [`Import`]'s path ends in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// An item, imported from every namespace.
    Item,
    /// A module or a type: `{self}`.
    Scope,
    /// A crate: `extern crate .. as ..`.
    Crate,
}

/// One glob a module imports.
#[derive(Debug)]
pub(super) struct Glob {
    path: Vec<String>,
    pub(super) vis: Vis,
    /// The `#[cfg(..)]` conditions it is imported under, as text: written out
    /// again elsewhere (`garde_paths`), the glob keeps the conditions the
    /// compiler reads it under.
    pub(super) cfgs: Vec<String>,
}

impl Import {
    /// The path from the crate root for the module at `module`, whose names are
    /// `names` (see [`from_root`]).
    ///
    /// Whatever goes on after the first segment names a module or a type there:
    /// beside `pub async fn uuid()`, `use uuid::Uuid;` is the crate's. Only a
    /// lone name is imported from every namespace.
    pub(super) fn path_in(&self, module: &[String], names: &ModuleNames) -> Vec<String> {
        let lone = self.target == Target::Item && self.path.len() == 1;
        let local = |head: &String| {
            names.types.contains_key(head) || lone && names.values.contains_key(head)
        };
        let local = self.target != Target::Crate && self.path.first().is_some_and(local);
        from_root(&self.path, module, local)
    }
}

impl Glob {
    /// The path of what is globbed, a module or a type, as [`Import::path_in`]
    /// gives it.
    pub(super) fn path_in(&self, module: &[String], names: &ModuleNames) -> Vec<String> {
        let head = self.path.first();
        let local = head.is_some_and(|head| names.types.contains_key(head));
        from_root(&self.path, module, local)
    }
}

/// `path`, written in the module at `module` (absolute `crate::..` segments),
/// so that it resolves from anywhere in the crate; `local` is whether its first
/// segment is an item of the module. External crate paths stay as written; a
/// leading `::` is kept as an empty first segment.
fn from_root(path: &[String], module: &[String], local: bool) -> Vec<String> {
    let (base, rest) = match path.first().map(String::as_str) {
        Some("self" | "super") => relative_base(path, module),
        _ if local => (module, path),
        _ => (&[][..], path),
    };
    base.iter().chain(rest).cloned().into_list()
}

/// The ident an item defines in its module's type / value namespace.
fn item_ident(item: &syn::Item) -> Option<(&syn::Ident, &syn::Visibility)> {
    Some(match item {
        syn::Item::Struct(i) => (&i.ident, &i.vis),
        syn::Item::Enum(i) => (&i.ident, &i.vis),
        syn::Item::Union(i) => (&i.ident, &i.vis),
        syn::Item::Type(i) => (&i.ident, &i.vis),
        syn::Item::Trait(i) => (&i.ident, &i.vis),
        syn::Item::Fn(i) => (&i.sig.ident, &i.vis),
        syn::Item::Const(i) => (&i.ident, &i.vis),
        syn::Item::Static(i) => (&i.ident, &i.vis),
        syn::Item::Mod(i) => (&i.ident, &i.vis),
        _ => return None,
    })
}

/// The attributes of an item (empty for the kinds scopes ignore). An
/// `extern crate` item counts too: a `#[cfg]`-disabled alias must not shadow
/// an import of the same name (R51-SM3-01).
fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::Union(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        syn::Item::ExternCrate(i) => &i.attrs,
        syn::Item::Macro(i) => &i.attrs,
        _ => &[],
    }
}

/// What the `schema_type!` item `item` writes into its module. No file shows it,
/// so a field type, a `schema_type!` source or a type of the document naming one
/// found nothing in the module: the name was taken for one of its external glob
/// import (`use sea_orm::*;` gave `sea_orm::Dto`, E0425), or for another module's
/// `Dto`.
pub(super) fn generated_dto(item: &syn::Item, base: usize) -> Option<GeneratedDto> {
    let syn::Item::Macro(syn::ItemMacro { mac, .. }) = item else {
        return None;
    };
    if mac.path.segments.last()?.ident != "schema_type" {
        return None;
    }
    let tokens: Vec<TokenTree> = mac.tokens.clone().into_iter().into_list();
    let Some(TokenTree::Ident(dto)) = tokens.first() else {
        return None;
    };
    let dto = ident_name(dto);
    let named = tokens.windows(3).find_map(|argument| match argument {
        [
            TokenTree::Ident(key),
            TokenTree::Punct(_),
            TokenTree::Literal(name),
        ] if key == "name" => syn::parse_str::<syn::LitStr>(&name.to_string()).ok(),
        _ => None,
    });
    let owner = named.map_or_else(|| dto.clone(), |name| name.value());
    let braces = mac.delimiter.span();
    let (open, close) = (braces.open().byte_range(), braces.close().byte_range());
    Some(GeneratedDto {
        name: dto,
        inline_types: inline_type_prefix(&owner),
        input: base + open.end..base + close.start,
    })
}

/// The import an `extern crate` item gives its module (R50-SM3-L1):
/// `extern crate self as x;` names the crate root, and `extern crate name as x;`
/// names the external crate `name` as written, like `use name as x;` would. A
/// bare `extern crate name;` (or `as _`) adds no name a module needs to import.
fn extern_crate_import(item: &syn::ItemExternCrate) -> Option<Import> {
    let (_, alias) = item.rename.as_ref()?;
    let name = ident_name(alias);
    let named = ident_name(&item.ident);
    let root = if named == "self" {
        "crate".to_string()
    } else {
        named
    };
    (name != "_").then(|| Import {
        name,
        path: vec![root],
        target: Target::Crate,
        vis: Vis::of(&item.vis),
    })
}
