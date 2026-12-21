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
//! module's import named by `super::Page`) down to the declaration. A use the
//! scope cannot pin down (an external crate's item, a macro-made import) stays
//! as written and keeps the lookup by name.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use syn::visit_mut::VisitMut;

use super::rust_scope;
use crate::metadata::{CollectedMetadata, StructMetadata};
use crate::parser::ident_text;
use crate::schema_macro::module_scope::{Resolved, resolve_name, segment_ident};

/// How many `use`s a name is followed through to its declaration
/// ([`SharedIdents::declaration_of`]): a re-export chain is a few links, and
/// two `use`s naming each other (which rustc rejects) must not loop.
const MAX_USE_HOPS: usize = 8;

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
        let mut idents = structs.iter().filter_map(|meta| declared_ident(meta));
        if idents.all(|ident| seen.insert(ident)) {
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

    /// The crate path of the declaration of a shared ident that the path
    /// `segments`, written in `module` (`["crate", ..]`), names. The path is
    /// resolved in the module's scope, then followed through the `use`s that
    /// only pass the name on: `crate::api::Page` for a `pub use
    /// crate::b::Page;` in `api`, or a parent's private import named by
    /// `super::Page`, is what that module means by `Page`. `None` when the
    /// path leads to no such declaration within [`MAX_USE_HOPS`].
    fn declaration_of(&self, segments: &[String], module: &[String]) -> Option<Vec<String>> {
        let Resolved::Path(mut path) = resolve_name(segments, module) else {
            return None;
        };
        for _ in 0..MAX_USE_HOPS {
            if self.paths.contains_key(&path.join("::")) {
                return Some(path);
            }
            let (name, owner) = path.split_last()?;
            match resolve_name(std::slice::from_ref(name), owner) {
                Resolved::Path(next) if next != path => path = next,
                _ => return None,
            }
        }
        None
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
        let target = shared
            .declaration_of(std::slice::from_ref(ident), module)
            .map_or_else(String::new, |path| path.join("::"));
        format!("{}\u{0}{ident}\u{0}{target}", module.join("::"))
    };
    modules
        .iter()
        .flat_map(|module| idents.iter().map(move |ident| resolution(module, ident)))
        .collect()
}

/// The stored signature and `responses = [..]` types of each of `routes` that
/// change once their shared idents are resolved in the handler's module
/// (`module_of` its file), as resolved, sorted: for the route-cache key. A
/// signature may name a shared ident by a path (`m::Page`, `super::Page`)
/// that [`resolutions_in`] does not ask about, and the files such a path is
/// followed through are inputs of the tracked computation that asks here.
pub fn stored_resolutions(
    shared: &SharedIdents,
    routes: &[crate::route_impl::StoredRouteInfo],
    module_of: impl Fn(&std::path::Path) -> Vec<String>,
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
        let module = module_of(std::path::Path::new(file));
        let signature = syn::parse_str::<syn::Signature>(&route.fn_sig_str)
            .ok()
            .and_then(|sig| shared.qualify_signature(&sig, &module))
            .map(|sig| quote::ToTokens::to_token_stream(&sig).to_string());
        let types = responses.filter_map(|(_, ty)| shared.qualify_type(ty, &module));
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

    /// The path the conversion reads the declaration the path `segments`
    /// (ending in a shared ident) names in the module by, when it is a
    /// declaration of that ident: its
    /// crate path (`crate::b::Page`, a module-scoped key), or for a
    /// declaration at the crate root, which has no such key, its schema name
    /// (`RootPage`, looked up as the component of that name) when that is an
    /// identifier of its own. A root declaration that kept the shared name is
    /// what the bare ident already means. `None` too for a path that is
    /// already the declaration's.
    fn declaration(&self, segments: &[String]) -> Option<Vec<String>> {
        // The item's own type parameter (`T`, `T::Page`) is no import.
        if self.parameters.contains(segments.first()?) {
            return None;
        }
        let path = self.shared.declaration_of(segments, self.module)?;
        if path.len() > 2 {
            return (path != segments).then_some(path);
        }
        let name = &self.shared.paths[&path.join("::")];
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
        let segments = &mut node.path.segments;
        // Only a plain path whose last segment is a shared ident names a
        // declaration: `m::Page<T>`, never `<T as Trait>::Page`,
        // `::krate::Page` or `Wrapper<T>::Page`.
        let shared = |segment: &syn::PathSegment| {
            let ident = ident_text(&segment.ident);
            self.shared.idents.contains(&ident)
        };
        if !segments.last().is_some_and(shared)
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
        let written: Vec<String> = segments.iter().map(|s| ident_text(&s.ident)).collect();
        let Some(path) = self.declaration(&written) else {
            return;
        };
        // The generic arguments stay with the type: on the last segment.
        let tail = segments
            .last_mut()
            .map(|tail| std::mem::take(&mut tail.arguments));
        let mut arguments = tail.unwrap_or_default();
        let last = path.len() - 1;
        *segments = path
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
