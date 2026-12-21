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
//! pays one pass over its struct names and nothing else. A use the scope
//! cannot pin down (a glob import, a re-export) stays bare and keeps the
//! lookup by name.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use syn::visit_mut::VisitMut;

use super::rust_scope;
use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::parser::ident_text;
use crate::schema_macro::module_scope::{Resolved, resolve_name, segment_ident};

/// The Rust idents more than one declaration shares, and the crate paths of
/// those declarations (`crate::b::Page`) with the schema name of each.
#[derive(Default)]
pub struct SharedIdents {
    idents: HashSet<String>,
    paths: HashMap<String, String>,
}

/// The Rust ident a struct was declared with: its recorded one (a renamed
/// type), else the one its source identity (`file::Ident@line:column`) names.
fn declared_ident(meta: &StructMetadata) -> Option<&str> {
    meta.rust_ident.as_deref().or_else(|| {
        let (base, _) = meta.source_identity.as_deref()?.rsplit_once('@')?;
        Some(base.rsplit_once("::")?.1.trim_start_matches("r#"))
    })
}

/// The module (`["crate", ..]`) a struct is declared in, from its source
/// identity.
fn declaring_module(meta: &StructMetadata) -> Option<Vec<String>> {
    let (modules, _) = rust_scope::crate_path(meta.source_identity.as_deref()?)?;
    Some(
        std::iter::once("crate".to_string())
            .chain(modules)
            .collect(),
    )
}

impl SharedIdents {
    /// The shared idents among `structs`. A declaring module is looked up
    /// only for an ident at least two structs were declared with.
    pub fn of<'a>(structs: impl IntoIterator<Item = &'a StructMetadata>) -> Self {
        let structs: Vec<&StructMetadata> = structs.into_iter().collect();
        // The usual crate declares each Rust ident once: one pass over borrowed
        // names (this runs on every expansion, cache hits included, for the
        // storage-verdict key) and nothing is grouped or looked up.
        let mut seen: HashSet<&str> = HashSet::with_capacity(structs.len());
        let idents = structs.iter().filter_map(|meta| declared_ident(meta));
        if idents.fold(true, |unique, ident| seen.insert(ident) && unique) {
            return Self::default();
        }
        let mut by_ident: BTreeMap<&str, Vec<&StructMetadata>> = BTreeMap::new();
        for meta in structs {
            if let Some(ident) = declared_ident(meta) {
                by_ident.entry(ident).or_default().push(meta);
            }
        }
        let mut shared = Self::default();
        for (ident, declarations) in by_ident {
            if declarations.len() < 2 {
                continue;
            }
            let paths: BTreeMap<String, String> = declarations
                .iter()
                .filter_map(|meta| Some((declaring_module(meta)?, meta.name.clone())))
                .map(|(module, name)| (format!("{}::{ident}", module.join("::")), name))
                .collect();
            // Declarations sharing one path are `cfg` twins: one type.
            if paths.len() > 1 {
                shared.idents.insert(ident.to_string());
                shared.paths.extend(paths);
            }
        }
        shared
    }

    /// Whether no ident is shared (the usual crate): nothing is ever rewritten.
    pub fn is_empty(&self) -> bool {
        self.idents.is_empty()
    }

    /// Whether `text` may name a shared ident (a substring test: the parse
    /// decides).
    fn may_name(&self, text: &str) -> bool {
        self.idents
            .iter()
            .any(|ident| text.contains(ident.as_str()))
    }

    /// `sig` with every bare shared ident named through the scope of `module`
    /// (`["crate", ..]`), `None` when nothing changes.
    pub fn qualify_signature(
        &self,
        sig: &syn::Signature,
        module: &[String],
    ) -> Option<syn::Signature> {
        if self.is_empty() {
            return None;
        }
        let mut qualified = sig.clone();
        let mut rewrite = Qualify::new(self, module, &sig.generics);
        rewrite.visit_signature_mut(&mut qualified);
        rewrite.changed.then_some(qualified)
    }

    /// The type `text` (a `responses = [..]` entry) with every bare shared
    /// ident named through the scope of `module`; `None` when nothing changes.
    pub fn qualify_type(&self, text: &str, module: &[String]) -> Option<String> {
        if !self.may_name(text) {
            return None;
        }
        let mut ty = syn::parse_str::<syn::Type>(text).ok()?;
        let mut rewrite = Qualify::new(self, module, &syn::Generics::default());
        rewrite.visit_type_mut(&mut ty);
        rewrite
            .changed
            .then(|| quote::ToTokens::to_token_stream(&ty).to_string())
    }

    /// The definition of `meta` with every bare shared ident its fields name
    /// resolved in its own module; `None` when nothing changes.
    fn qualify_definition(&self, meta: &StructMetadata) -> Option<String> {
        if !self.may_name(&meta.definition) {
            return None;
        }
        let module = declaring_module(meta)?;
        let mut item = syn::parse_str::<syn::Item>(&meta.definition).ok()?;
        let generics = match &item {
            syn::Item::Struct(item) => item.generics.clone(),
            syn::Item::Enum(item) => item.generics.clone(),
            _ => return None,
        };
        let mut rewrite = Qualify::new(self, &module, &generics);
        rewrite.visit_item_mut(&mut item);
        rewrite
            .changed
            .then(|| quote::ToTokens::to_token_stream(&item).to_string())
    }

    /// `metadata` with the definitions of [`Self::qualify_definition`]
    /// (borrowed when none changes): every later lookup, memo and comparison of
    /// the generation then reads one consistent text per struct.
    pub fn qualified<'a>(&self, metadata: &'a CollectedMetadata) -> Cow<'a, CollectedMetadata> {
        if self.is_empty() {
            return Cow::Borrowed(metadata);
        }
        let rewritten: Vec<(usize, String)> = metadata
            .structs
            .iter()
            .enumerate()
            .filter_map(|(index, meta)| Some((index, self.qualify_definition(meta)?)))
            .collect();
        if rewritten.is_empty() {
            return Cow::Borrowed(metadata);
        }
        let mut owned = metadata.clone();
        for (index, definition) in rewritten {
            owned.structs[index].definition = definition;
        }
        Cow::Owned(owned)
    }

    /// What the route-cache key must cover of this resolution, sorted: the
    /// declarations of the shared idents, and every struct definition that may
    /// name one. `resolved` gives the definition as it reads once resolved
    /// (its file's imports decide, which the stored text does not show) and
    /// leaves out the ones nothing changes in; otherwise the stored text.
    pub fn key_material<'a>(
        &self,
        structs: impl IntoIterator<Item = &'a StructMetadata>,
        resolved: bool,
    ) -> Vec<String> {
        let mut material: Vec<String> = self
            .paths
            .iter()
            .map(|(path, name)| format!("{path}\u{0}{name}"))
            .collect();
        material.extend(structs.into_iter().filter_map(|meta| {
            let definition = if resolved {
                self.qualify_definition(meta)?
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

/// How each shared ident resolves in each of `modules` (the modules of the
/// route files: a handler signature is resolved in its own), for the
/// route-cache key. The answer follows the module's imports, a glob's target
/// included, so it is asked through the file cache: a tracked computation
/// records every file it read. Empty for a crate without a shared ident.
pub fn resolutions_in(shared: &SharedIdents, modules: &[Vec<String>]) -> Vec<String> {
    let mut idents: Vec<&String> = shared.idents.iter().collect();
    idents.sort_unstable();
    let resolution = |module: &[String], ident: &String| {
        let target = match resolve_name(std::slice::from_ref(ident), module) {
            Resolved::Path(path) => path.join("::"),
            Resolved::Unknown => String::new(),
        };
        format!("{}\u{0}{ident}\u{0}{target}", module.join("::"))
    };
    modules
        .iter()
        .flat_map(|module| idents.iter().map(move |ident| resolution(module, ident)))
        .collect()
}

/// `metadata` with every struct definition's bare shared idents resolved (see
/// [`SharedIdents::qualified`]); borrowed in the usual crate.
pub fn resolved(metadata: &CollectedMetadata) -> Cow<'_, CollectedMetadata> {
    SharedIdents::of(&metadata.structs).qualified(metadata)
}

/// Rewrites the bare shared idents of the types it visits (see the module
/// docs).
struct Qualify<'a> {
    shared: &'a SharedIdents,
    module: &'a [String],
    /// The item's own type parameters: `T` is no import, whatever its name.
    parameters: HashSet<String>,
    changed: bool,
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
            changed: false,
        }
    }

    /// The path the conversion reads the declaration `ident` names in the
    /// module by, when it is a declaration of a shared ident: its crate path
    /// (`crate::b::Page`, a module-scoped key), or for a declaration at the
    /// crate root, which has no such key, its schema name (`RootPage`, looked
    /// up as the component of that name) when that is an identifier of its
    /// own. A root declaration that kept the shared name is what the bare
    /// ident already means.
    fn declaration(&self, ident: &str) -> Option<Vec<String>> {
        if !self.shared.idents.contains(ident) || self.parameters.contains(ident) {
            return None;
        }
        let Resolved::Path(path) = resolve_name(&[ident.to_string()], self.module) else {
            return None;
        };
        let name = self.shared.paths.get(&path.join("::"))?;
        if path.len() > 2 {
            return Some(path);
        }
        let own_name =
            !self.shared.idents.contains(name) && syn::parse_str::<syn::Ident>(name).is_ok();
        own_name.then(|| vec![name.clone()])
    }
}

impl VisitMut for Qualify<'_> {
    // Attributes name no type the document reads here.
    fn visit_attribute_mut(&mut self, _: &mut syn::Attribute) {}

    fn visit_type_path_mut(&mut self, node: &mut syn::TypePath) {
        // The generic arguments first: `Page<Item>` may name two shared idents.
        syn::visit_mut::visit_type_path_mut(self, node);
        if node.qself.is_some()
            || node.path.leading_colon.is_some()
            || node.path.segments.len() != 1
        {
            return;
        }
        let Some(path) = self.declaration(&ident_text(&node.path.segments[0].ident)) else {
            return;
        };
        // The generic arguments stay with the type: on the last segment.
        let mut arguments = std::mem::take(&mut node.path.segments[0].arguments);
        let last = path.len() - 1;
        node.path.segments = path
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let mut segment = syn::PathSegment::from(segment_ident(segment));
                if index == last {
                    segment.arguments = std::mem::take(&mut arguments);
                }
                segment
            })
            .collect();
        self.changed = true;
    }
}

#[cfg(test)]
mod tests;
