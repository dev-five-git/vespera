//! B2: compile-time validation that request/query extractors reference
//! `Schema`-backed types.
//!
//! `Query<T>` / `OptionalQuery<T>`, `Json<T>`, `Form<T>`, `TypedMultipart<T>`
//! (also `TypedMultipartWithLimits<T, ..>`)
//! and `Path<T>` describe `T` in the generated OpenAPI only when `T` is known to
//! Vespera (i.e. it derives `Schema`).
//! When `T` is a struct or enum that does **not** derive `Schema`, Vespera
//! silently drops the body / query type: `Query<T>` yields no parameters and
//! `Json<T>` falls back to an unconstrained `{}` (any value) schema. `Path<T>`
//! is not dropped: each path segment falls back to a `string` placeholder
//! instead of the real type. Either way the spec lies about the route.
//!
//! This pass turns that silent footgun into a hard compile error, scoped to the
//! cases the macro can prove: a struct or enum **declared in the handler's own
//! file**, or one imported (`crate::` / `self::` / `super::` path, `as` renames
//! included) from **another route file** that declares it, whose own
//! declaration does not derive `Schema` (read from its attributes, see
//! [`declaration`]; a `Schema` type of the same name elsewhere does not count).
//! Primitives, containers, maps, types outside the route folder, and
//! `Schema`-deriving types are never flagged — the macro cannot prove `Schema`
//! for types it cannot name-resolve, and a false positive there would be worse
//! than the residual false negative (e.g. a type declared in a route-folder file
//! with no `#[route]` handler). Test-only routes
//! (`CollectedMetadata::test_only_routes`) are never documented, so they are
//! not checked either.
//!
//! Explicit limit: a glob import (`use crate::routes::other::*;`) brings route
//! types into scope without naming them, so its types are not checked. Globs
//! stay lenient on purpose; name the type in the `use` to have it checked.

use crate::gather::Gather as _;
use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
};

use proc_macro2::{Span, TokenTree};
use syn::{Type, ext::IdentExt};

use super::extractors::request_extractor;
use crate::collector::test_scope::attrs_test_only;
use crate::metadata::CollectedMetadata;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::type_utils::option_inner;

mod declaration;
mod qualified;
mod settled;

use declaration::{non_schema_type_names, undecided_import_names};
use qualified::{collect_qualified_route_types, module_aliases};

/// Per file: the local non-`Schema` types, the imported non-`Schema` route types,
/// and the route-module aliases (see `qualified::module_aliases`).
type FileAnalysis = (
    Rc<HashSet<String>>,
    HashSet<String>,
    HashMap<String, Vec<String>>,
);

/// Request/query extractors whose generic argument must be a documented type.
const REQUEST_EXTRACTORS: [&str; 7] = [
    "Query",
    "OptionalQuery",
    "Json",
    "Form",
    "TypedMultipart",
    "TypedMultipartWithLimits",
    "Path",
];

/// Validate every route handler's request/query extractors against the set of
/// `Schema`-backed type names. Returns a `compile_error!`-ready `syn::Error` on
/// the first provably non-`Schema` struct/enum (same-file, or imported from
/// another route file) used in such an extractor. Test-only routes are
/// skipped: they are mounted but never documented.
///
/// Runs on every metadata cache miss (`vespera!` / `export_app!`); a cache
/// hit means the source is byte-identical to a build that already passed, so
/// re-validation is unnecessary. `file_cache` holds the ASTs route collection
/// already parsed; a route file it lacks (the collector's `#[route]` fast
/// path stores no AST) is parsed here, unless `route_storage` and the stored
/// types already show that its handlers break no rule ([`settled`]).
pub fn validate_schema_backed_extractors_with_cache(
    metadata: &CollectedMetadata,
    file_cache: &HashMap<String, syn::File>,
    route_storage: &[StoredRouteInfo],
) -> syn::Result<()> {
    let modules = route_module_files(metadata);
    let routes = metadata.routes.iter().chain(&metadata.documented_twins);
    let files = RouteFiles {
        collected: file_cache,
        parsed: routes
            .map(|route| (route.file_path.as_str(), OnceCell::new()))
            .collect(),
        settled: settled::settled_files(metadata, route_storage, &modules),
        non_schema: RefCell::default(),
    };
    check_extractors(metadata, &files)
}

/// The file of each route module, by its module path.
fn route_module_files(metadata: &CollectedMetadata) -> HashMap<&str, &str> {
    let routes = metadata.routes.iter().chain(&metadata.documented_twins);
    routes
        .map(|route| (route.module_path.as_str(), route.file_path.as_str()))
        .collect()
}

/// Route-file ASTs by file path, and the non-`Schema` type names of each.
trait AstLookup {
    fn ast(&self, path: &str) -> Option<&syn::File>;

    /// Whether no handler of the route file at `path` needs a check.
    fn settled(&self, _path: &str) -> bool {
        false
    }

    /// The non-`Schema` struct and enum names of the route file at `path`.
    fn non_schema(&self, path: &str) -> Option<Rc<HashSet<String>>> {
        self.ast(path)
            .map(|ast| Rc::new(non_schema_type_names(ast)))
    }
}

impl AstLookup for HashMap<String, syn::File> {
    fn ast(&self, path: &str) -> Option<&syn::File> {
        self.get(path)
    }
}

/// The route files of one validation.
struct RouteFiles<'a> {
    /// The collector's ASTs.
    collected: &'a HashMap<String, syn::File>,
    /// The other route files, parsed when a check asks for one. Only names, `use`
    /// trees and signatures are read: handler bodies and type fields are left
    /// out (`collector::route_file`).
    parsed: HashMap<&'a str, OnceCell<Option<syn::File>>>,
    /// Those that need no check.
    settled: HashSet<&'a str>,
    /// The non-`Schema` names of a file, once computed: an import from a file is
    /// checked against them, so the file is scanned once per validation, not
    /// once per imported name.
    non_schema: RefCell<HashMap<String, Rc<HashSet<String>>>>,
}

impl AstLookup for RouteFiles<'_> {
    fn ast(&self, path: &str) -> Option<&syn::File> {
        self.collected.get(path).or_else(|| {
            let parse = || crate::collector::route_file(Path::new(path));
            self.parsed.get(path)?.get_or_init(parse).as_ref()
        })
    }

    fn settled(&self, path: &str) -> bool {
        self.settled.contains(path)
    }

    fn non_schema(&self, path: &str) -> Option<Rc<HashSet<String>>> {
        if let Some(names) = self.non_schema.borrow().get(path) {
            return Some(Rc::clone(names));
        }
        let names = Rc::new(non_schema_type_names(self.ast(path)?));
        self.non_schema
            .borrow_mut()
            .insert(path.to_owned(), Rc::clone(&names));
        Some(names)
    }
}

fn check_extractors(metadata: &CollectedMetadata, file_cache: &dyn AstLookup) -> syn::Result<()> {
    // Map each route file's module path → its file path so an absolute
    // `crate::<route-module>::Type` import can be resolved back to the route file
    // and checked: a path that resolves *inside* the route folder names a route
    // type, while `crate::models::…` (outside the folder) is not in this map and
    // stays skipped.
    let route_module_files = route_module_files(metadata);

    // Per-file analysis cache: the local type set and the imported non-`Schema`
    // route-type set depend only on the file (every route in a file shares one
    // module path), so compute them ONCE per file and reuse them for every
    // route in that file. The previous code recomputed both per route — scanning
    // the file's items and re-resolving its imports `routes_in_file` times
    // (O(routes_in_file x items_in_file) on every cache-miss build). Routes are
    // still visited in declaration order, so the first reported violation is
    // deterministic.
    let mut file_analysis: HashMap<&str, FileAnalysis> = HashMap::new();

    // The documented production twins of stored `cfg(test)` routes are read
    // from the file (`documented_twins`), not from `routes`, and are never
    // test-only themselves, so they are checked with no `is_test_only` filter:
    // a `Json<T>` the document describes must name a `Schema` type.
    for route in metadata
        .routes
        .iter()
        .filter(|route| !is_test_only(metadata, route))
        .chain(&metadata.documented_twins)
        .filter(|route| !file_cache.settled(&route.file_path))
    {
        let Some(ast) = file_cache.ast(&route.file_path) else {
            continue;
        };

        let (local_types, imported_route_types, aliases) = &*file_analysis
            .entry(route.file_path.as_str())
            .or_insert_with(|| {
                // Non-`Schema` types physically declared in this route file.
                let local_types = file_cache.non_schema(&route.file_path).unwrap_or_default();
                // Non-`Schema` types imported from another route file via a
                // `crate`/`self`/`super` path (resolved against this file's module).
                let mut imported_route_types = HashSet::new();
                collect_imported_route_types(
                    ast,
                    &route.module_path,
                    &route_module_files,
                    file_cache,
                    &mut imported_route_types,
                );
                // A name the file binds undecidedly (cfg-gated, or bound twice)
                // is no proof of a non-`Schema` import: it is left alone, for
                // the imports and the module aliases alike.
                let undecided = undecided_import_names(ast);
                imported_route_types.retain(|ident| !undecided.contains(ident));
                // Route-module aliases (`use crate::routes::other;`) for the
                // qualified `other::Bar` paths of the handler signatures.
                let mut aliases = module_aliases(ast, &route.module_path, &route_module_files);
                aliases.retain(|name, _| !undecided.contains(name));
                (local_types, imported_route_types, aliases)
            });

        let Some(fn_item) = handler_fn(ast, route) else {
            continue;
        };
        let generics: HashSet<String> = fn_item
            .sig
            .generics
            .type_params()
            .map(|param| param.ident.unraw().to_string())
            .chain(
                fn_item
                    .sig
                    .generics
                    .const_params()
                    .map(|param| param.ident.unraw().to_string()),
            )
            .collect();

        for input in &fn_item.sig.inputs {
            let syn::FnArg::Typed(syn::PatType { ty, .. }) = input else {
                continue;
            };
            // `Option<E>` documents `E` (as optional), so it is checked too.
            let unwrapped = request_extractor(ty.as_ref());
            let unwrapped = option_inner(unwrapped).map_or(unwrapped, request_extractor);
            let Some((extractor, inner)) = request_extractor_inner(unwrapped) else {
                continue;
            };

            let mut idents = Vec::new();
            collect_custom_type_idents(inner, &route.module_path, &mut idents);
            // A generic parameter of the handler shadows a same-named item of
            // its module (`fn create<Body: DeserializeOwned>(Json(b): Json<Body>)`).
            idents.retain(|ident| !generics.contains(ident));
            for ident in idents {
                if local_types.contains(&ident) || imported_route_types.contains(&ident) {
                    return Err(non_schema_extractor_error(
                        &route.function_name,
                        extractor,
                        &ident,
                    ));
                }
            }
            // `crate::routes::other::Bar` / `super::other::Bar` written inline.
            let mut qualified = Vec::new();
            collect_qualified_route_types(
                inner,
                &route.module_path,
                &route_module_files,
                file_cache,
                aliases,
                &mut qualified,
            );
            if let Some(ident) = qualified.first() {
                return Err(non_schema_extractor_error(
                    &route.function_name,
                    extractor,
                    ident,
                ));
            }
        }
    }

    Ok(())
}

/// The error for `extractor<ident>` in route `fn_name` when `ident` (a
/// non-`Schema` struct or enum) is the extractor's document type.
fn non_schema_extractor_error(fn_name: &str, extractor: &str, ident: &str) -> syn::Error {
    syn::Error::new(
        Span::call_site(),
        format!(
            "vespera! macro: route `{fn_name}` uses `{extractor}<{ident}>`, but \
             `{ident}` does not derive `Schema`. Vespera cannot document a \
             non-`Schema` type and would silently drop it from the OpenAPI spec. \
             Add `#[derive(vespera::Schema)]` to `{ident}`.",
        ),
    )
}

/// Whether `route` only exists in `cfg(test)` builds: such a route is mounted
/// but never documented (`collector::test_scope::documented_view`), so a
/// non-`Schema` extractor type cannot make the spec lie about it.
fn is_test_only(metadata: &CollectedMetadata, route: &crate::metadata::RouteMetadata) -> bool {
    // The same predicate `documented_view` uses: a `cfg(test)` twin of another
    // method (`#[cfg(test)] #[route(get)] fn list` beside a production
    // `#[route(post)] fn list`) does not make the production route test-only.
    metadata.test_only_routes.iter().any(|test_only| {
        test_only.file_path == route.file_path
            && test_only.function_name == route.function_name
            && (test_only.method.is_empty() || test_only.method.eq_ignore_ascii_case(&route.method))
    })
}

/// The top-level fn `route` is registered from: among the same-named fns of
/// `ast`, the one not gated by a test-only `cfg` whose `#[route(<method>)]`
/// is the route's method. A `#[cfg(test)]` twin, or a same-named fn of
/// another method, is never the handler, so its extractors are not checked
/// against the route. A fn carrying such a `#[route]` wins over an
/// attribute-less same-named fn (a `cfg`-gated variant of the handler, which
/// is not a route of its own); the attribute-less fn is the fallback only when
/// no routed twin exists. `None` when no such fn exists (nothing to check).
fn handler_fn<'a>(
    ast: &'a syn::File,
    route: &crate::metadata::RouteMetadata,
) -> Option<&'a syn::ItemFn> {
    let mut fallback = None;
    for item in &ast.items {
        let syn::Item::Fn(f) = item else {
            continue;
        };
        // `route.function_name` keeps the `r#` of a raw-identifier handler
        // (`route_impl` stores `ident.to_string()`), so it is compared unraw.
        if f.sig.ident.unraw() != route.function_name.trim_start_matches("r#")
            || attrs_test_only(&f.attrs)
            || !is_handler_of(f, &route.method)
        {
            continue;
        }
        if f.attrs
            .iter()
            .any(|attr| crate::route::check_route_by_meta(&attr.meta))
        {
            return Some(f);
        }
        fallback.get_or_insert(f);
    }
    fallback
}

/// Whether `f` can be the handler of a `method` route: its `#[route(..)]`
/// names that method (a bare `#[route]` is a GET). A fn with no `#[route]`
/// attribute at all matches any method, since nothing tells it apart.
fn is_handler_of(f: &syn::ItemFn, method: &str) -> bool {
    let mut declared = f
        .attrs
        .iter()
        .filter(|attr| crate::route::check_route_by_meta(&attr.meta))
        .peekable();
    if declared.peek().is_none() {
        return true;
    }
    declared.any(|attr| route_attr_method(attr).eq_ignore_ascii_case(method))
}

/// The method a `#[route(..)]` attribute names, lower case (`get` for a bare
/// `#[route]`, as the collector reads it). Only the list form counts: the
/// name-value form (`#[route = "post"]`) is no route (R56-MR3-L1).
fn route_attr_method(attr: &syn::Attribute) -> String {
    attr.meta
        .require_list()
        .ok()
        .and_then(|list| first_method_entry(list.tokens.clone()))
        .unwrap_or_else(|| "get".to_owned())
}

/// The first comma-separated entry of a `#[route(..)]` argument list that is
/// a lone HTTP method ident. The split happens at top-level commas only: a
/// bracket or brace group (`headers = [{ name = "X", required = true }]`) is
/// one token tree, so its inner commas do not split it. The argument list
/// need not parse as `Meta`s, so a documented brace-form argument cannot make
/// the method unreadable.
fn first_method_entry(tokens: proc_macro2::TokenStream) -> Option<String> {
    let tokens: Vec<TokenTree> = tokens.into_iter().into_list();
    tokens
        .split(|tree| matches!(tree, TokenTree::Punct(punct) if punct.as_char() == ','))
        .find_map(|entry| match entry {
            [TokenTree::Ident(ident)] => {
                let method = ident.to_string().to_ascii_lowercase();
                crate::http::is_http_method(&method).then_some(method)
            }
            _ => None,
        })
}

/// If `ty` is one of the request/query extractors, return its name and the
/// first generic type argument.
fn request_extractor_inner(ty: &Type) -> Option<(&'static str, &Type)> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    let extractor = REQUEST_EXTRACTORS
        .into_iter()
        .find(|name| segment.ident.unraw() == name)?;
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let syn::GenericArgument::Type(inner) = args.args.first()? else {
        return None;
    };
    Some((extractor, inner))
}

/// Collect the identifier of every path in `ty` (recursing through generic
/// arguments, references, tuples, arrays and slices) that names an item of the route's own module
/// `module_path` — see [`names_module_item`]. A path into another module
/// (`serde_json::Value`, `crate::models::User`) is never collected, even when
/// its last segment matches a local type's name. Container idents (`Vec`,
/// `Option`, ...) and primitives are harmlessly collected too — they are
/// filtered out later by the `local_types` / imported-route-type membership
/// test, so no explicit allow/deny list is needed.
fn collect_custom_type_idents(ty: &Type, module_path: &str, out: &mut Vec<String>) {
    match ty {
        Type::Path(type_path) => {
            if let Some(segment) = type_path.path.segments.last() {
                if type_path.qself.is_none() && names_module_item(&type_path.path, module_path) {
                    out.push(segment.ident.unraw().to_string());
                }
                if let syn::PathArguments::AngleBracketed(args) = &segment.arguments {
                    for arg in &args.args {
                        if let syn::GenericArgument::Type(inner) = arg {
                            collect_custom_type_idents(inner, module_path, out);
                        }
                    }
                }
            }
        }
        Type::Reference(syn::TypeReference { elem, .. })
        | Type::Array(syn::TypeArray { elem, .. })
        | Type::Slice(syn::TypeSlice { elem, .. })
        | Type::Paren(syn::TypeParen { elem, .. })
        | Type::Group(syn::TypeGroup { elem, .. }) => {
            collect_custom_type_idents(elem, module_path, out);
        }
        // `Path<(Value, u32)>` deserializes every element.
        Type::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_custom_type_idents(elem, module_path, out);
            }
        }
        _ => {}
    }
}

/// Whether `path` names an item in scope of the module `module_path` itself:
/// a bare `Ident`, `self::Ident`, or `crate::<module_path>::Ident`.
fn names_module_item(path: &syn::Path, module_path: &str) -> bool {
    let segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .into_list();
    match segments.as_slice() {
        [_] => path.leading_colon.is_none(),
        [first, _] if first == "self" => true,
        [first, module @ .., _] if first == "crate" => module.join("::") == module_path,
        _ => false,
    }
}

/// Collect the in-scope idents of every `use` import that resolves, inside the
/// route folder, to a route file declaring a non-`Schema` struct/enum — the
/// cross-file footgun. `crate`, `self`, and `super` (any depth) prefixes are
/// resolved against `current_module` (the importing file's own module path);
/// imports that climb above the crate root, land outside the route folder (not
/// in `route_module_files`), or whose *declared* type derives `Schema` are left
/// untouched — so aliasing (`as`) never produces a false positive.
///
/// Residual: a type declared in a route-folder file that has no `#[route]`
/// handler is absent from `route_module_files`, so such an import is not flagged
/// (a safe false negative, never a false positive).
fn collect_imported_route_types(
    ast: &syn::File,
    current_module: &str,
    route_module_files: &HashMap<&str, &str>,
    file_cache: &dyn AstLookup,
    out: &mut HashSet<String>,
) {
    let current: Vec<&str> = current_module.split("::").into_list();
    for item in &ast.items {
        if let syn::Item::Use(item_use) = item
            && let Some((mut base, rest)) = resolve_use_prefix(&item_use.tree, &current)
        {
            walk_module_path(rest, &mut base, route_module_files, file_cache, out);
        }
    }
}

/// Resolve a use-tree's leading `crate`/`self`/`super…` prefix into the base
/// module-path segments and the remaining subtree. Returns `None` for external
/// crates, bare items, or `super` chains that climb above the crate root.
fn resolve_use_prefix<'a>(
    tree: &'a syn::UseTree,
    current: &[&str],
) -> Option<(Vec<String>, &'a syn::UseTree)> {
    let syn::UseTree::Path(first) = tree else {
        return None;
    };
    match first.ident.unraw().to_string().as_str() {
        "crate" => Some((Vec::new(), first.tree.as_ref())),
        "self" => Some((
            current.iter().map(|s| (*s).to_string()).into_list(),
            first.tree.as_ref(),
        )),
        "super" => {
            let mut supers = 1usize;
            let mut node: &syn::UseTree = first.tree.as_ref();
            while let syn::UseTree::Path(next) = node {
                if next.ident.unraw() == "super" {
                    supers += 1;
                    node = next.tree.as_ref();
                } else {
                    break;
                }
            }
            let kept = current.len().checked_sub(supers)?;
            Some((
                current[..kept].iter().map(|s| (*s).to_string()).into_list(),
                node,
            ))
        }
        _ => None,
    }
}

/// Walk the post-prefix subtree, accumulating module segments, and record every
/// leaf import naming a non-`Schema` type declared in a resolved route file.
fn walk_module_path(
    tree: &syn::UseTree,
    module_segments: &mut Vec<String>,
    route_module_files: &HashMap<&str, &str>,
    file_cache: &dyn AstLookup,
    out: &mut HashSet<String>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            module_segments.push(path.ident.unraw().to_string());
            walk_module_path(
                &path.tree,
                module_segments,
                route_module_files,
                file_cache,
                out,
            );
            module_segments.pop();
        }
        syn::UseTree::Name(name) => {
            record_route_type(
                module_segments,
                &name.ident,
                &name.ident,
                route_module_files,
                file_cache,
                out,
            );
        }
        syn::UseTree::Rename(rename) => {
            // The alias (`rename`) is the in-scope name used in handler
            // signatures; the original (`ident`) is what the source module
            // declares and what determines `Schema` status.
            record_route_type(
                module_segments,
                &rename.ident,
                &rename.rename,
                route_module_files,
                file_cache,
                out,
            );
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                walk_module_path(item, module_segments, route_module_files, file_cache, out);
            }
        }
        syn::UseTree::Glob(_) => {}
    }
}

/// Record `bound` (the in-scope name) when `module_segments` resolves to a route
/// file that declares a struct/enum named `declared` which does not derive
/// `Schema`. The `Schema` check uses the *declared* name, so aliasing a
/// `Schema`-deriving type (`use … as X`) never produces a false positive.
fn record_route_type(
    module_segments: &[String],
    declared: &syn::Ident,
    bound: &syn::Ident,
    route_module_files: &HashMap<&str, &str>,
    file_cache: &dyn AstLookup,
    out: &mut HashSet<String>,
) {
    let module = module_segments.join("::");
    if let Some(&file_path) = route_module_files.get(module.as_str())
        && let Some(names) = file_cache.non_schema(file_path)
        && names.contains(&declared.unraw().to_string())
    {
        out.insert(bound.unraw().to_string());
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_scope;
