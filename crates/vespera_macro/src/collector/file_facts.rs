//! Everything the collector reads off one source file, from ONE parse per
//! content version (`file_cache::derived`).
//!
//! A `vespera!` cache miss used to parse each route file up to seven times
//! through separate readers that shared no AST: its inner attributes, the
//! `mod`s the module table walks, the test-gated `mod`s, the `#[path]`
//! declarations, its `#[route]` handlers (inline ones included), its fns for
//! the test-only twin match and its `not(test)` routes. They all read plain
//! data off [`FileFacts`] now.
//!
//! The parse skips the bodies of top-level fns (`file_cache::parse_content_shallow`).
//! Every reader takes only the file's inner attributes, its items' attributes,
//! idents and fn signatures, and the contents of inline `mod { .. }` blocks
//! (which the shallow parse keeps in full) — never a top-level fn body: a
//! `mod` / `#[route]` fn written inside a fn body was never one of them
//! either. The one observable difference is a file whose only syntax error
//! sits inside a top-level fn body: it now yields its facts instead of none
//! (rustc rejects such a file anyway).

use std::{path::Path, rc::Rc};

use syn::{Item, punctuated::Punctuated};

use super::{module_scope, module_tree, test_scope};
use crate::{metadata::RouteMetadata, schema_macro::file_cache};

/// The plain data the collector reads off one file (see the module docs).
/// Everything is empty (and `routes` `None`) for a file that does not parse.
#[derive(Default)]
pub(super) struct FileFacts {
    /// The file's own inner `#![cfg(..)]` predicates.
    pub(super) inner_cfgs: Vec<String>,
    /// Whether an inner `#![cfg(test)]` makes the whole file test-only.
    pub(super) inner_test_only: bool,
    /// The `mod`s it declares (`module_tree`), its inner cfgs applied.
    pub(super) declared: Vec<module_tree::DeclaredMod>,
    /// Its `mod`s loaded by their own name, by test gate (`test_scope`).
    pub(super) gated: test_scope::GatedMods,
    /// Its `mod` declarations for the `#[path]` resolver (`path_tree`).
    pub(super) mod_decls: test_scope::path_tree::ModDecls,
    /// Its `#[route]` handlers (`module_scope`); `None` when it does not parse.
    pub(super) routes: Option<module_scope::FileRoutes>,
    /// Its top-level fns, in source order.
    pub(super) fns: Vec<FnDefinition>,
    /// Its top-level `#[route]` fns that are no test harness.
    pub(super) route_fns: Vec<RouteFn>,
}

/// The [`FileFacts`] of `file`; `None` when it cannot be read.
pub(super) fn of(file: &Path) -> Option<Rc<FileFacts>> {
    file_cache::derived(file, |content| {
        file_cache::parse_content_shallow(content)
            .map_or_else(FileFacts::default, |ast| facts_of(&ast))
    })
}

/// The facts of a file's parsed `ast`.
fn facts_of(ast: &syn::File) -> FileFacts {
    let inner_cfgs = module_scope::cfg_predicates(&ast.attrs);
    let inner_test_only = test_scope::attrs_test_only(&ast.attrs);
    let mut declared = module_tree::declared_items(&ast.items);
    for module in &mut declared {
        module.cfgs.extend(inner_cfgs.iter().cloned());
    }
    let mut gated = test_scope::GatedMods::default();
    gated.inner_test_only = inner_test_only;
    test_scope::gated_mod_paths(&ast.items, "", inner_test_only, &mut gated);
    FileFacts {
        inner_cfgs,
        inner_test_only,
        declared,
        gated,
        mod_decls: test_scope::path_tree::mod_decls_of(&ast.items, inner_test_only),
        routes: Some(module_scope::file_routes_of(&ast.items)),
        fns: fn_definitions_of(ast),
        route_fns: ast
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Fn(function) => RouteFn::of(function),
                _ => None,
            })
            .collect(),
    }
}

/// A top-level fn of a route file, with what tells the `#[route]` storage
/// entry of one apart from a same-named fn behind another `cfg`.
#[derive(Clone)]
pub struct FnDefinition {
    pub(super) name: String,
    /// The `#[route(<method>)]` method, `get` for a bare `#[route]`.
    pub(super) method: String,
    /// `quote!(#sig)` of the alias-expanded signature: the text
    /// `StoredRouteInfo::fn_sig_str` keeps. Only a fn whose name another
    /// top-level fn of the file shares gets one (empty otherwise): the
    /// signature only ever tells same-named twins apart
    /// (`test_scope::route_test_only`), and the alias expansion behind it is
    /// the costly part.
    pub(super) signature: String,
    pub(super) test_only: bool,
}

/// The top-level fns of a route file as [`fn_definitions`] hands them out
/// (empty when the file cannot be read or does not parse).
pub struct FnDefinitions(Defs);

enum Defs {
    /// No two fns share a name: the facts' own (unsigned) list.
    Facts(Option<Rc<FileFacts>>),
    /// Some fns share a name: the list with their signatures.
    Signed(Rc<SignedFns>),
}

/// [`FileFacts::fns`] with the signatures of the same-named fns filled in,
/// and the environment their alias expansion was computed under (L4): the
/// expansion reads the manifest directory, the binary and package being built
/// and the working directory, none of which is a file the cache tracks.
struct SignedFns {
    stamp: crate::route_impl::EnvStamp,
    fns: Vec<FnDefinition>,
}

impl SignedFns {
    fn of(file: &Path, facts: &FileFacts, content: &str) -> Self {
        Self {
            stamp: crate::route_impl::env_stamp(),
            fns: file_cache::parse_content_shallow(content).map_or_else(
                || facts.fns.clone(),
                |ast| signed_fns(file, &ast, facts.fns.clone()),
            ),
        }
    }
}

impl std::ops::Deref for FnDefinitions {
    type Target = [FnDefinition];

    fn deref(&self) -> &[FnDefinition] {
        match &self.0 {
            Defs::Facts(facts) => facts.as_deref().map_or(&[], |facts| facts.fns.as_slice()),
            Defs::Signed(signed) => &signed.fns,
        }
    }
}

/// The top-level fns of `file` (kept while the file is unchanged; empty when
/// it does not parse).
///
/// The signatures of same-named fns are a value of their own, not part of
/// [`FileFacts`]: their alias expansion classifies files as test-only, which
/// reads the facts of the declaring files (this one included), so computing
/// it inside the facts would recurse into them.
pub fn fn_definitions(file: &Path) -> FnDefinitions {
    let facts = of(file);
    let Some(shared) = facts.as_ref().filter(|facts| has_shared_names(&facts.fns)) else {
        return FnDefinitions(Defs::Facts(facts));
    };
    let cached = file_cache::derived(file, |content| SignedFns::of(file, shared, content));
    // A value computed under another environment (a long-lived host serving
    // another build of the same file) is not this build's: computed again,
    // uncached, as `route_impl::signatures` does for its own stamp.
    let signed = cached.and_then(|signed| {
        if signed.stamp == crate::route_impl::env_stamp() {
            return Some(signed);
        }
        let content = file_cache::get_file_content(file)?;
        Some(Rc::new(SignedFns::of(file, shared, &content)))
    });
    signed.map_or(FnDefinitions(Defs::Facts(None)), |signed| {
        FnDefinitions(Defs::Signed(signed))
    })
}

/// Whether two of `fns` share a name.
fn has_shared_names(fns: &[FnDefinition]) -> bool {
    fns.iter()
        .enumerate()
        .any(|(index, def)| fns[..index].iter().any(|other| other.name == def.name))
}

/// `fns` (the top-level fns of `ast`, the parse of `file`) with the
/// alias-expanded signature of every fn whose name another one shares.
fn signed_fns(file: &Path, ast: &syn::File, mut fns: Vec<FnDefinition>) -> Vec<FnDefinition> {
    let functions = ast.items.iter().filter_map(|item| match item {
        Item::Fn(function) => Some(function),
        _ => None,
    });
    let names: Vec<String> = fns.iter().map(|def| def.name.clone()).collect();
    // One parse of each `src/` file the alias resolutions of its fns read.
    crate::parser::with_parse_memo(|| {
        for (def, function) in fns.iter_mut().zip(functions) {
            if names.iter().filter(|name| **name == def.name).count() > 1 {
                // The storage form of the signature (alias-expanded, see
                // `stored_signature`), so both sides of the match agree.
                let sig =
                    crate::route_impl::stored_signature_in(&function.sig, Some(file), Some(ast));
                def.signature = quote::quote!(#sig).to_string();
            }
        }
    });
    fns
}

/// The [`FnDefinition`]s of `ast`'s top-level fns, without signatures (see
/// [`fn_definitions`]).
fn fn_definitions_of(ast: &syn::File) -> Vec<FnDefinition> {
    ast.items
        .iter()
        .filter_map(|item| match item {
            Item::Fn(function) => Some(FnDefinition {
                name: function
                    .sig
                    .ident
                    .to_string()
                    .trim_start_matches("r#")
                    .to_owned(),
                method: route_method(&function.attrs),
                signature: String::new(),
                test_only: test_scope::fn_test_only(&function.attrs),
            }),
            _ => None,
        })
        .collect()
}

/// The `#[route]` method of `attrs`, lower case (`get` when none is named).
/// Both spellings count: `#[route(..)]` and `#[vespera::route(..)]`.
fn route_method(attrs: &[syn::Attribute]) -> String {
    attrs
        .iter()
        .filter(|attr| crate::route::check_route_by_meta(&attr.meta))
        .find_map(|attr| method_of_meta(&attr.meta))
        .unwrap_or_else(|| "get".to_owned())
}

/// The HTTP method one `#[route]` attribute names, lower case: a bare method
/// in the list (`#[route(post)]`). A bare `#[route]` and the name-value form
/// (`#[route = "post"]`, no route) name none.
fn method_of_meta(meta: &syn::Meta) -> Option<String> {
    let candidates: Vec<String> = match meta {
        syn::Meta::List(list) => list
            .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
            .ok()?
            .iter()
            .filter_map(|meta| match meta {
                syn::Meta::Path(path) => path.get_ident().map(ToString::to_string),
                _ => None,
            })
            .collect(),
        // `#[route = "post"]` is no route (R56-MR3-L1); `check_route_by_meta`
        // already drops it before this is called.
        syn::Meta::Path(_) | syn::Meta::NameValue(_) => return None,
    };
    // The method set is `HttpMethod::ALL` (via `is_http_method`), so `trace`
    // is named like the others.
    candidates
        .into_iter()
        .map(|method| method.to_ascii_lowercase())
        .find(|method| crate::http::is_http_method(method))
}

/// A top-level `#[route]` fn that is no test harness, as the `not(test)`
/// route reader (`collector::not_test_twin_routes`) needs it.
pub(super) struct RouteFn {
    /// The fn ident as written (`r#match` keeps its `r#`).
    pub(super) name: String,
    /// Its own `#[cfg(..)]` predicates.
    pub(super) own_cfg: Vec<String>,
    /// Whether it is test-only (`#[cfg(test)]` and the like, see
    /// [`test_scope::fn_test_only`]).
    pub(super) test_only: bool,
    /// The `#[route(path = ..)]` suffix.
    pub(super) custom_path: Option<String>,
    /// Its route metadata, `path` / `module_path` / `file_path` left empty.
    pub(super) route: RouteMetadata,
}

impl RouteFn {
    /// The [`RouteFn`] of `function`: `None` for a fn without `#[route]` and
    /// for a test harness fn (never a handler).
    pub(super) fn of(function: &syn::ItemFn) -> Option<Self> {
        if test_scope::attrs_test_harness(&function.attrs) {
            return None;
        }
        let mut route_info = crate::route::conditional_route_info(&function.attrs)?;
        let custom_path = route_info.path.take();
        Some(Self {
            name: function.sig.ident.to_string(),
            own_cfg: module_scope::cfg_predicates(&function.attrs),
            test_only: test_scope::fn_test_only(&function.attrs),
            custom_path,
            route: super::parsed_route_metadata(
                function,
                route_info,
                String::new(),
                String::new(),
                String::new(),
            ),
        })
    }
}
