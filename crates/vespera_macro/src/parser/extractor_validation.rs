//! B2: compile-time validation that request/query extractors reference
//! `Schema`-backed types.
//!
//! `Query<T>` / `OptionalQuery<T>`, `Json<T>`, `Form<T>`, `TypedMultipart<T>`
//! (also `TypedMultipartWithLimits<T, ..>`)
//! and `Path<T>` only appear in the generated OpenAPI when `T` is known to
//! Vespera (i.e. it derives `Schema`).
//! When `T` is a struct or enum that does **not** derive `Schema`, Vespera
//! silently drops it — `Query<T>` yields no parameters and `Json<T>` falls back
//! to an unconstrained `{}` (any value) schema — so the spec lies about the
//! route.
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

use std::collections::{HashMap, HashSet};

use proc_macro2::Span;
use syn::{Type, punctuated::Punctuated};

use super::extractors::request_extractor;
use crate::collector::test_scope::attrs_test_only;
use crate::metadata::CollectedMetadata;
use crate::schema_macro::type_utils::option_inner;

mod declaration;
mod qualified;

use declaration::non_schema_type_names;
use qualified::collect_qualified_route_types;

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
/// path stores no AST) is parsed here through the memoized
/// `schema_macro::file_cache`.
pub fn validate_schema_backed_extractors_with_cache(
    metadata: &CollectedMetadata,
    file_cache: &HashMap<String, syn::File>,
) -> syn::Result<()> {
    // Only names, `use` trees and signatures are read: handler bodies are
    // skipped (`get_shallow_parsed_file`), and the collector's ASTs are
    // looked up in place instead of deep-cloned into one map.
    let mut missing: HashMap<String, syn::File> = HashMap::new();
    for route in &metadata.routes {
        if !file_cache.contains_key(&route.file_path)
            && !missing.contains_key(&route.file_path)
            && let Some(ast) = crate::schema_macro::file_cache::get_shallow_parsed_file(
                std::path::Path::new(&route.file_path),
            )
        {
            missing.insert(route.file_path.clone(), ast);
        }
    }
    check_extractors(metadata, &Both(file_cache, &missing))
}

/// Route-file ASTs by file path.
trait AstLookup {
    fn ast(&self, path: &str) -> Option<&syn::File>;
}

impl AstLookup for HashMap<String, syn::File> {
    fn ast(&self, path: &str) -> Option<&syn::File> {
        self.get(path)
    }
}

/// The collector's ASTs, then the ones parsed here.
struct Both<'a>(
    &'a HashMap<String, syn::File>,
    &'a HashMap<String, syn::File>,
);

impl AstLookup for Both<'_> {
    fn ast(&self, path: &str) -> Option<&syn::File> {
        self.0.get(path).or_else(|| self.1.get(path))
    }
}

fn check_extractors(metadata: &CollectedMetadata, file_cache: &dyn AstLookup) -> syn::Result<()> {
    // Map each route file's module path → its file path so an absolute
    // `crate::<route-module>::Type` import can be resolved back to the route file
    // and checked: a path that resolves *inside* the route folder names a route
    // type, while `crate::models::…` (outside the folder) is not in this map and
    // stays skipped.
    let route_module_files: HashMap<&str, &str> = metadata
        .routes
        .iter()
        .map(|r| (r.module_path.as_str(), r.file_path.as_str()))
        .collect();

    // Per-file analysis cache: the local type set and the imported non-`Schema`
    // route-type set depend only on the file (every route in a file shares one
    // module path), so compute them ONCE per file and reuse them for every
    // route in that file. The previous code recomputed both per route — scanning
    // the file's items and re-resolving its imports `routes_in_file` times
    // (O(routes_in_file x items_in_file) on every cache-miss build). Routes are
    // still visited in declaration order, so the first reported violation is
    // deterministic.
    let mut file_analysis: HashMap<&str, (HashSet<String>, HashSet<String>)> = HashMap::new();

    for route in metadata
        .routes
        .iter()
        .filter(|route| !is_test_only(metadata, route))
    {
        let Some(ast) = file_cache.ast(&route.file_path) else {
            continue;
        };

        let (local_types, imported_route_types) = &*file_analysis
            .entry(route.file_path.as_str())
            .or_insert_with(|| {
                // Non-`Schema` types physically declared in this route file.
                let local_types = non_schema_type_names(ast);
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
                (local_types, imported_route_types)
            });

        let Some(fn_item) = handler_fn(ast, route) else {
            continue;
        };
        let generics: HashSet<String> = fn_item
            .sig
            .generics
            .type_params()
            .map(|param| param.ident.to_string())
            .chain(
                fn_item
                    .sig
                    .generics
                    .const_params()
                    .map(|param| param.ident.to_string()),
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
        if f.sig.ident != route.function_name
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
/// `#[route]`, as the collector reads it). The list form (`#[route(post)]`)
/// and the name-value form (`#[route = "post"]`) both count.
fn route_attr_method(attr: &syn::Attribute) -> String {
    if let syn::Meta::NameValue(meta_nv) = &attr.meta
        && let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit_str),
            ..
        }) = &meta_nv.value
    {
        return lit_str.value().to_lowercase();
    }
    attr.meta
        .require_list()
        .ok()
        .and_then(|list| {
            list.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .ok()
        })
        .into_iter()
        .flatten()
        .find_map(|meta| {
            let method = meta.path().get_ident()?.to_string().to_ascii_lowercase();
            crate::http::is_http_method(&method).then_some(method)
        })
        .unwrap_or_else(|| "get".to_owned())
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
        .find(|name| segment.ident == name)?;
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
                    out.push(segment.ident.to_string());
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
        .map(|segment| segment.ident.to_string())
        .collect();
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
    let current: Vec<&str> = current_module.split("::").collect();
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
    match first.ident.to_string().as_str() {
        "crate" => Some((Vec::new(), first.tree.as_ref())),
        "self" => Some((
            current.iter().map(|s| (*s).to_string()).collect(),
            first.tree.as_ref(),
        )),
        "super" => {
            let mut supers = 1usize;
            let mut node: &syn::UseTree = first.tree.as_ref();
            while let syn::UseTree::Path(next) = node {
                if next.ident == "super" {
                    supers += 1;
                    node = next.tree.as_ref();
                } else {
                    break;
                }
            }
            let kept = current.len().checked_sub(supers)?;
            Some((
                current[..kept].iter().map(|s| (*s).to_string()).collect(),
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
            module_segments.push(path.ident.to_string());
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
        && let Some(file_ast) = file_cache.ast(file_path)
        && non_schema_type_names(file_ast).contains(&declared.to_string())
    {
        out.insert(bound.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::{CollectedMetadata, RouteMetadata, StructMetadata};

    fn route(function_name: &str, file_path: &str) -> RouteMetadata {
        RouteMetadata {
            method: "get".to_string(),
            path: "/x".to_string(),
            function_name: function_name.to_string(),
            module_path: "routes::x".to_string(),
            file_path: file_path.to_string(),
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            success_status: None,
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            description: None,
        }
    }

    fn run(src: &str, fn_name: &str) -> syn::Result<()> {
        run_route(src, route(fn_name, "f.rs"))
    }

    fn run_route(src: &str, route: RouteMetadata) -> syn::Result<()> {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(route);
        let ast: syn::File = syn::parse_str(src).expect("source parses");
        let mut file_cache = HashMap::new();
        file_cache.insert("f.rs".to_string(), ast);
        check_extractors(&metadata, &file_cache)
    }

    #[test]
    fn local_struct_without_schema_in_query_errors() {
        let src = r"
            pub struct Local { pub a: i32 }
            pub fn handler(Query(q): Query<Local>) -> String { String::new() }
        ";
        let err = run(src, "handler").expect_err("should error");
        let msg = err.to_string();
        assert!(msg.contains("Local"), "got: {msg}");
        assert!(msg.contains("Query<Local>"), "got: {msg}");
        assert!(msg.contains("does not derive `Schema`"), "got: {msg}");
    }

    #[rstest::rstest]
    #[case::get("get", "#[route(get)]")]
    #[case::trace("trace", "#[route(trace)]")]
    #[case::trace_name_value("trace", "#[route = \"trace\"]")]
    fn non_schema_extractor_is_checked_for_every_route_method(
        #[case] method: &str,
        #[case] attr: &str,
    ) {
        // `trace` is a `HttpMethod::ALL` method: its handler is found and the
        // non-`Schema` body type is flagged like any other method.
        let src = format!(
            "{attr} pub fn handler(Json(b): Json<Local>) -> String {{ String::new() }}
             pub struct Local {{ pub a: i32 }}"
        );
        let mut route = route("handler", "f.rs");
        route.method = method.to_string();
        let err = run_route(&src, route).expect_err("should error");
        assert!(
            err.to_string().contains("does not derive `Schema`"),
            "got: {err}"
        );
    }

    #[test]
    fn local_struct_with_schema_is_ok() {
        // `Local` derives Schema in its own declaration ⇒ not flagged.
        let src = r"
            #[derive(Schema)] pub struct Local { pub a: i32 }
            pub fn handler(Query(q): Query<Local>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_ok());
    }

    #[test]
    fn external_non_local_type_is_not_flagged() {
        // `External` is not declared as a struct in this file ⇒ skipped.
        let src = r"
            pub fn handler(Query(q): Query<External>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_ok());
    }

    #[test]
    fn validated_json_unwraps_and_flags_inner_local_struct() {
        let src = r"
            pub struct Local { pub a: i32 }
            pub fn handler(Validated(Json(b)): Validated<Json<Local>>) -> String { String::new() }
        ";
        let err = run(src, "handler").expect_err("should error");
        assert!(err.to_string().contains("Json<Local>"), "{err}");
    }

    #[test]
    fn result_and_option_wrapped_extractors_flag_inner_local_struct() {
        for arg in [
            "b: Result<Json<Local>, JsonRejection>",
            "b: std::result::Result<Query<Local>, QueryRejection>",
            "b: Option<Form<Local>>",
            "b: Cached<Validated<Json<Local>>>",
            "b: TypedMultipartWithLimits<Local, 1024, 8>",
        ] {
            let src = format!(
                "pub struct Local {{ pub a: i32 }} pub fn handler({arg}) -> String {{ String::new() }}"
            );
            let err = run(&src, "handler").expect_err(arg);
            assert!(err.to_string().contains("<Local>"), "{arg}: {err}");
        }
    }

    #[test]
    fn nested_container_inner_local_struct_is_flagged() {
        let src = r"
            pub struct Local { pub a: i32 }
            pub fn handler(Json(b): Json<Vec<Local>>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_err());
    }

    #[test]
    fn primitive_query_is_ok() {
        let src = r"
            pub fn handler(Query(q): Query<String>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_ok());
    }

    #[test]
    fn same_file_enum_without_schema_is_flagged() {
        // Same-file enums are documentable too — a non-`Schema` enum in a body
        // extractor is the same footgun as a struct.
        let src = r"
            pub enum Kind { A, B }
            pub fn handler(Json(b): Json<Kind>) -> String { String::new() }
        ";
        let err = run(src, "handler").expect_err("should error");
        assert!(err.to_string().contains("Kind"), "{err}");
    }

    #[test]
    fn relative_super_import_non_schema_type_is_flagged() {
        // `use super::other::Bar` from `routes::handler` resolves to sibling route
        // file `other` (`super` → `routes`); lacking Schema it must be flagged.
        let err = run_with_route_sibling(
            "use super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "pub struct Bar { pub a: i32 }",
        )
        .expect_err("should flag relative route import");
        assert!(err.to_string().contains("Bar"), "{err}");
    }

    #[test]
    fn relative_super_import_schema_type_is_ok() {
        // Same relative import, but `Bar` derives Schema in its declaration ⇒ not flagged.
        assert!(
            run_with_route_sibling(
                "use super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
                "routes::other",
                "#[derive(Schema)] pub struct Bar { pub a: i32 }",
            )
            .is_ok()
        );
    }

    #[test]
    fn absolute_crate_import_outside_routes_is_not_flagged() {
        // `crate::models::…` resolves outside the route folder, so it is not in
        // the route module map → conservatively skipped (no false positive).
        let src = r"
            use crate::models::Bar;
            pub fn handler(Json(b): Json<Bar>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_ok());
    }

    /// Two-file metadata: a `handler` route plus a sibling route module `other`.
    fn run_with_route_sibling(
        handler_src: &str,
        sibling_module: &str,
        sibling_src: &str,
    ) -> syn::Result<()> {
        check_siblings(handler_src, sibling_module, sibling_src, &[])
    }

    /// [`run_with_route_sibling`] plus `crate_schema_names`: `Schema` structs the
    /// crate documents elsewhere (a `models` file, say). They are registered in
    /// the metadata, and must not change the verdict for the sibling's own
    /// declaration of the same name.
    fn check_siblings(
        handler_src: &str,
        sibling_module: &str,
        sibling_src: &str,
        crate_schema_names: &[&str],
    ) -> syn::Result<()> {
        let mut metadata = CollectedMetadata::new();
        let mut handler = route("handler", "handler.rs");
        handler.module_path = "routes::handler".to_string();
        metadata.routes.push(handler);
        let sibling_file = format!("{}.rs", sibling_module.rsplit("::").next().unwrap());
        let mut sibling = route("sibling", &sibling_file);
        sibling.module_path = sibling_module.to_string();
        metadata.routes.push(sibling);
        for name in crate_schema_names {
            metadata
                .structs
                .push(StructMetadata::new((*name).to_string(), String::new()));
        }
        let mut file_cache = HashMap::new();
        file_cache.insert(
            "handler.rs".to_string(),
            syn::parse_str(handler_src).expect("handler parses"),
        );
        file_cache.insert(
            sibling_file,
            syn::parse_str(sibling_src).expect("sibling parses"),
        );
        check_extractors(&metadata, &file_cache)
    }

    #[test]
    fn absolute_crate_import_into_routes_is_flagged() {
        // `use crate::routes::other::Bar` resolves to the route file `other`,
        // which declares a non-Schema `Bar` → flagged despite the absolute path.
        let err = run_with_route_sibling(
            "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "pub struct Bar { pub a: i32 }",
        )
        .expect_err("should flag absolute route import");
        assert!(err.to_string().contains("Bar"), "{err}");
    }

    #[test]
    fn absolute_crate_import_into_routes_with_schema_is_ok() {
        // Same absolute import, but `Bar` derives Schema in its declaration → not flagged.
        assert!(
            run_with_route_sibling(
                "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
                "routes::other",
                "#[derive(Schema)] pub struct Bar { pub a: i32 }",
            )
            .is_ok()
        );
    }

    #[test]
    fn absolute_crate_import_to_non_type_is_not_flagged() {
        // The sibling route module exists but declares no `Bar` type (only a
        // re-export / fn) → no non-`Schema` declaration of `Bar` → not flagged.
        assert!(
            run_with_route_sibling(
                "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
                "routes::other",
                "pub fn helper() {}",
            )
            .is_ok()
        );
    }

    #[test]
    fn aliased_schema_type_import_is_not_flagged() {
        // Aliasing a Schema-deriving type (`use … as X`) must NOT be flagged: the
        // Schema check uses the declared name, not the alias. (Regression for the
        // alias false positive.)
        assert!(
            run_with_route_sibling(
                "use crate::routes::other::Bar as B; pub fn handler(Query(q): Query<B>) -> String { String::new() }",
                "routes::other",
                "#[derive(Schema)] pub struct Bar { pub a: i32 }",
            )
            .is_ok()
        );
    }

    #[test]
    fn aliased_non_schema_type_import_is_flagged() {
        // Aliasing a non-Schema route type is still flagged, under the alias name.
        let err = run_with_route_sibling(
            "use crate::routes::other::Bar as B; pub fn handler(Query(q): Query<B>) -> String { String::new() }",
            "routes::other",
            "pub struct Bar { pub a: i32 }",
        )
        .expect_err("should flag aliased non-Schema import");
        assert!(err.to_string().contains("`Query<B>`"), "{err}");
    }

    #[test]
    fn multi_super_into_routes_is_flagged() {
        // From a nested module, `super::super` rises to `routes`, so
        // `super::super::other::Bar` resolves to the route file `other`.
        let mut metadata = CollectedMetadata::new();
        let mut handler = route("handler", "stats.rs");
        handler.module_path = "routes::admin::stats".to_string();
        metadata.routes.push(handler);
        let mut other = route("other_handler", "other.rs");
        other.module_path = "routes::other".to_string();
        metadata.routes.push(other);

        let mut file_cache = HashMap::new();
        file_cache.insert(
            "stats.rs".to_string(),
            syn::parse_str(
                "use super::super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            )
            .unwrap(),
        );
        file_cache.insert(
            "other.rs".to_string(),
            syn::parse_str("pub struct Bar { pub a: i32 }").unwrap(),
        );

        assert!(check_extractors(&metadata, &file_cache).is_err());
    }

    #[test]
    fn multi_super_escaping_routes_is_not_flagged() {
        // `super::super` from a top-level route file rises to the crate root, so
        // `super::super::models::Bar` resolves to `models` — outside the route
        // folder → not flagged (no false positive).
        let src = r"
            use super::super::models::Bar;
            pub fn handler(Json(b): Json<Bar>) -> String { String::new() }
        ";
        assert!(run(src, "handler").is_ok());
    }

    #[test]
    fn missing_ast_receiver_and_non_extractor_are_skipped() {
        let mut metadata = CollectedMetadata::new();
        metadata.routes.push(route("handler", "missing.rs"));
        assert!(check_extractors(&metadata, &HashMap::new()).is_ok());

        let src = "struct Local; fn handler(&self, value: Local) {}";
        assert!(run(src, "handler").is_ok());
    }

    #[test]
    fn request_extractor_inner_rejects_non_path_bare_and_lifetime_arguments() {
        let reference: Type = syn::parse_quote!(&Json<Local>);
        assert!(request_extractor_inner(&reference).is_none());
        let bare: Type = syn::parse_quote!(Json);
        assert!(request_extractor_inner(&bare).is_none());
        let lifetime: Type = syn::parse_quote!(Json<'static>);
        assert!(request_extractor_inner(&lifetime).is_none());
    }

    #[test]
    fn custom_type_collection_recurses_references_and_tuples() {
        let mut idents = Vec::new();
        collect_custom_type_idents(&syn::parse_quote!(&Vec<Local>), "routes::x", &mut idents);
        assert_eq!(idents, ["Vec", "Local"]);
        collect_custom_type_idents(&syn::parse_quote!((Local,)), "routes::x", &mut idents);
        assert_eq!(idents, ["Vec", "Local", "Local"]);
        collect_custom_type_idents(&syn::parse_quote!(fn()), "routes::x", &mut idents);
        assert_eq!(idents, ["Vec", "Local", "Local"]);
    }

    #[test]
    fn resolve_use_prefix_handles_self_and_rejects_invalid_prefixes() {
        let self_use: syn::ItemUse = syn::parse_quote!(
            use self::types::Local;
        );
        let (resolved_base, _) = resolve_use_prefix(&self_use.tree, &["routes", "handler"])
            .expect("self prefix resolves");
        assert_eq!(resolved_base, ["routes", "handler"]);

        let bare_import: syn::ItemUse = syn::parse_quote!(
            use Local;
        );
        assert!(resolve_use_prefix(&bare_import.tree, &["routes"]).is_none());
        let external: syn::ItemUse = syn::parse_quote!(
            use external::Local;
        );
        assert!(resolve_use_prefix(&external.tree, &["routes"]).is_none());
        let too_many_supers: syn::ItemUse = syn::parse_quote!(
            use super::super::Local;
        );
        assert!(resolve_use_prefix(&too_many_supers.tree, &["routes"]).is_none());
    }

    #[test]
    fn grouped_renamed_and_glob_route_imports_are_walked() {
        let ast: syn::File = syn::parse_quote! {
            use crate::routes::other::{Bar, Baz as B, *};
        };
        let sibling: syn::File = syn::parse_quote! {
            pub struct Bar;
            pub enum Baz { Value }
        };
        let route_module_files = HashMap::from([("routes::other", "other.rs")]);
        let file_cache = HashMap::from([("other.rs".to_string(), sibling)]);
        let mut out = HashSet::new();
        collect_imported_route_types(
            &ast,
            "routes::handler",
            &route_module_files,
            &file_cache,
            &mut out,
        );
        assert_eq!(out, HashSet::from(["Bar".to_string(), "B".to_string()]));
    }

    #[test]
    fn unresolved_route_file_import_is_ignored() {
        let ast: syn::File = syn::parse_quote! {
            use crate::routes::missing::Bar;
        };
        let route_module_files = HashMap::from([("routes::missing", "missing.rs")]);
        let file_cache = HashMap::new();
        let mut out = HashSet::new();

        collect_imported_route_types(
            &ast,
            "routes::handler",
            &route_module_files,
            &file_cache,
            &mut out,
        );

        assert!(out.is_empty());
    }

    #[test]
    fn schema_type_of_the_same_name_elsewhere_does_not_hide_an_import() {
        // `models` documents a `Schema` `Bar`, but the route file `other` declares
        // its own non-`Schema` `Bar`, which the handler imports: still flagged.
        let err = check_siblings(
            "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "pub struct Bar { pub a: i32 }",
            &["Bar"],
        )
        .expect_err("a crate-wide `Schema` `Bar` must not hide the non-`Schema` import");
        assert!(err.to_string().contains("Bar"), "{err}");
    }
}

#[cfg(test)]
mod tests_scope;
