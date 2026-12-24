//! Build `PathItem`s from collected route metadata.
//!
//! This module owns the parallel fan-out infrastructure used during
//! OpenAPI generation:
//!
//! * [`PARALLEL_THRESHOLD`] / [`parallel_filter_map`] — `filter_map`
//!   across worker threads, with a sequential fast-path below
//!   `PARALLEL_THRESHOLD`.
//! * [`FallbackGuard`] — forces proc-macro2's thread-safe fallback
//!   implementation while workers parse `syn` source strings.
//! * [`run_route_jobs_parallel`] — convenience wrapper around
//!   `parallel_filter_map` for [`RouteJob`] → [`BuiltOperation`].
//!
//! Both `build_path_items` (route signatures) and
//! `parse_component_schemas` (struct definitions) drive worker pools
//! through `parallel_filter_map`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use vespera_core::route::{HttpMethod, PathItem};

use super::{component_schemas::shared_idents::SharedIdents, route_claims::spelling};
use crate::{
    file_utils::normalize_path_key,
    metadata::CollectedMetadata,
    parser::{
        OperationRouteConfig, build_operation_from_function, check_declared_success_status,
        openapi_path_template,
        schema::{generic_instances, request_view},
    },
    route_impl::StoredRouteInfo,
};

/// Per route file (normalized path): its top-level functions by name, where a
/// name declared more than once is `None` (ambiguous, see `function_index_by_name`).
type FnIndex<'a> = HashMap<String, HashMap<String, Option<&'a syn::ItemFn>>>;
type StorageFnSigs<'a> = HashMap<(Option<String>, &'a str), Option<&'a str>>;

/// An AST-backed route job: route index, metadata, signature, and the AST of
/// the file that declares it (for same-file alias lookup).
type AstJob<'a> = (
    usize,
    &'a crate::metadata::RouteMetadata,
    &'a syn::Signature,
    Option<&'a syn::File>,
);

/// `sig` with its return-type alias expanded (borrowed when nothing changed).
/// `file_path` is the route's own file (`file_ast`'s), empty when unknown.
fn expanded_signature<'a>(
    sig: &'a syn::Signature,
    file_path: &str,
    file_ast: Option<&syn::File>,
    src_dir: Option<&std::path::Path>,
) -> std::borrow::Cow<'a, syn::Signature> {
    // Nothing in the return type can name an alias: no clone, no lookup (the
    // same gate `#[route]` applies to the stored signature).
    if !crate::parser::needs_alias_expansion(sig) {
        return std::borrow::Cow::Borrowed(sig);
    }
    let mut expanded = sig.clone();
    let file_path =
        Some(std::path::Path::new(file_path)).filter(|path| !path.as_os_str().is_empty());
    // The route's stored signature is already expanded from the handler's own
    // module by `#[route]`; a signature still naming an alias is looked up here.
    if crate::parser::expand_return_type_alias(&mut expanded, file_path, file_ast, src_dir) {
        std::borrow::Cow::Owned(expanded)
    } else {
        std::borrow::Cow::Borrowed(sig)
    }
}

/// The per-file function index of the route fns (see `build_path_items`). In a
/// file that declares a test-only route (`test_only_files`, normalized), a
/// test-only fn of the same name is not the route's handler: the document
/// describes the production twin, so the index resolves that one instead of
/// calling the name ambiguous (R96-MR0-M2). Every other file keeps the
/// ambiguity rule.
fn route_fn_index<'a>(
    file_cache: &'a HashMap<String, syn::File>,
    test_only_files: &HashSet<String>,
    cwd: &std::path::Path,
) -> FnIndex<'a> {
    file_cache
        .iter()
        .map(|(path, ast)| {
            let key = normalize_path_key(path, cwd);
            let index = if test_only_files.contains(&key) {
                super::defaults::function_index_where(ast, |fn_item| {
                    !crate::collector::test_scope::fn_test_only(&fn_item.attrs)
                })
            } else {
                super::defaults::function_index_by_name(ast)
            };
            (key, index)
        })
        .collect()
}

/// The path items of a document and every tag its operations carry.
pub(super) type BuiltPaths = (BTreeMap<String, PathItem>, BTreeSet<String>);

/// Build path items and collect tags from route metadata.
///
/// Uses `route_storage` (from `#[route]` macro) as the primary source for function
/// signatures. Falls back to pre-built `file_cache` when ROUTE_STORAGE doesn't
/// have an entry (e.g., during tests or for routes added without the attribute).
/// `shared` holds the type names a handler's module has to resolve.
pub(super) fn build_path_items(
    metadata: &CollectedMetadata,
    known_schema_names: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    file_cache: &HashMap<String, syn::File>,
    route_storage: &[StoredRouteInfo],
    shared: &SharedIdents,
) -> syn::Result<BuiltPaths> {
    let mut paths = BTreeMap::new();
    let mut all_tags = BTreeSet::new();

    // Compute once: `cwd` anchors every path normalization below so the
    // three path sources — `file_cache` keys (collector), route metadata
    // spans, and ROUTE_STORAGE `#[route]` spans — compare in one canonical
    // space (separator/relativity/case can differ, especially on Windows).
    let cwd = std::env::current_dir().unwrap_or_default();

    // Build the file-AST function index FIRST so the storage path below can
    // leave a production twin to its file's AST (see `build_storage_fn_sigs`).
    //
    // Keyed by the NORMALIZED path so the `already_in_ast` storage check
    // and the main-loop AST lookup match regardless of path format — a raw
    // key misses when the `#[route]` span path differs from the collector's
    // `file_cache` key, needlessly re-parsing the signature on a worker.
    let test_only_files: HashSet<String> = metadata
        .test_only_routes
        .iter()
        .map(|test_only| normalize_path_key(&test_only.file_path, &cwd))
        .collect();
    let fn_index = route_fn_index(file_cache, &test_only_files, &cwd);
    let file_by_key: HashMap<String, &syn::File> = file_cache
        .iter()
        .map(|(path, ast)| (normalize_path_key(path, &cwd), ast))
        .collect();

    // ROUTE_STORAGE-backed function signatures.  These are plain *strings*,
    // so the expensive `syn::parse_str` + operation build runs on worker
    // threads below; `syn` ASTs are not `Send`, which is also why
    // fn_index-backed routes stay on this thread.
    let storage_fn_sigs = build_storage_fn_sigs(route_storage, &fn_index, &test_only_files, &cwd);

    // Split routes by signature source. `idx` preserves the original
    // route order so PathItem operations are applied deterministically
    // regardless of which thread produced them.
    let mut parallel_jobs: Vec<(usize, &crate::metadata::RouteMetadata, &str)> = Vec::new();
    let mut ast_jobs: Vec<AstJob<'_>> = Vec::new();
    // A `(None, name)` storage entry does not name its file, so it is only
    // trusted for the sole route of its name (see the legacy branch below).
    let routes_per_name = routes_per_name(metadata);
    for (idx, route_meta) in metadata.routes.iter().enumerate() {
        // ROUTE_STORAGE first (avoids file_cache dependency for known
        // routes) — same priority order as the previous sequential code.
        //
        // `normalize_path_key` canonicalises the path (allocates + folds
        // `.`/`..` components + display-renders + Windows case-folds), so
        // compute it ONCE per route and reuse the owned key: the storage
        // lookup takes it by reference, and on a storage miss the `fn_index`
        // fallback MOVES the same `String` out of `storage_key.0` instead of
        // recomputing it.  The prior code ran the full normalization twice
        // per route.
        let storage_key = (
            Some(normalize_path_key(&route_meta.file_path, &cwd)),
            route_meta.function_name.as_str(),
        );
        let legacy_storage_key = (None, route_meta.function_name.as_str());
        // The route's own file (stored, then parsed) wins over a stored
        // entry without a file path: that `(None, name)` entry may be a
        // same-named handler of another file (`users::list` vs `posts::list`).
        let own_ast = storage_key
            .0
            .as_ref()
            .and_then(|norm_key| fn_index.get(norm_key))
            .and_then(|fns| fns.get(&route_meta.function_name).copied().flatten());
        if let Some(fn_sig_str) = storage_fn_sigs.get(&storage_key).copied().flatten() {
            parallel_jobs.push((idx, route_meta, fn_sig_str));
        } else if let Some(fn_item) = own_ast
            && let Some(norm_key) = storage_key.0
        {
            ast_jobs.push((
                idx,
                route_meta,
                &fn_item.sig,
                file_by_key.get(&norm_key).copied(),
            ));
        } else if routes_per_name.get(route_meta.function_name.as_str()) == Some(&1)
            && let Some(fn_sig_str) = storage_fn_sigs.get(&legacy_storage_key).copied().flatten()
        {
            parallel_jobs.push((idx, route_meta, fn_sig_str));
        }
    }

    let build_one = |route_meta: &crate::metadata::RouteMetadata,
                     fn_sig: &syn::Signature|
     -> syn::Result<Option<(HttpMethod, vespera_core::route::Operation)>> {
        let Ok(method) = HttpMethod::try_from(route_meta.method.as_str()) else {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                crate::method::unsupported_method_message(&route_meta.path, &route_meta.method),
            ));
        };
        let (fn_sig, typed_responses) = &shared_names(shared, route_meta, fn_sig)?;
        check_route_status(route_meta, fn_sig, known_schema_names, struct_definitions)?;
        let mut operation = build_operation_from_function(
            fn_sig,
            &route_meta.path,
            known_schema_names,
            struct_definitions,
            OperationRouteConfig {
                error_status: route_meta.error_status.as_deref(),
                typed_responses: typed_responses.as_deref(),
                success_status: route_meta.success_status,
                tags: route_meta.tags.as_deref(),
                security: route_meta.security.as_deref(),
                headers: Some(&route_meta.headers),
                operation_id: route_meta.operation_id.as_deref(),
                summary: route_meta.summary.as_deref(),
                request_example: route_meta.request_example.as_ref(),
                response_example: route_meta.response_example.as_ref(),
                deprecated: route_meta.deprecated,
                form_in_query: matches!(method, HttpMethod::Get | HttpMethod::Head),
            },
        );
        operation.description.clone_from(&route_meta.description);
        Ok(Some((method, operation)))
    };

    // Parse + build string-backed routes on worker threads.  Workers
    // produce only `Send` data (`Operation` is plain `vespera_core`
    // data); `syn` parsing inside a worker uses proc-macro2's fallback
    // implementation, which is thread-safe.
    let mut results: Vec<(usize, HttpMethod, vespera_core::route::Operation)> =
        run_route_jobs_parallel(&parallel_jobs, &build_one)?;

    // `#[route]` already expanded return-type aliases in the stored
    // signatures; AST-backed signatures get the same expansion here.
    let src_dir = crate::schema_macro::file_cache::get_manifest_dir()
        .map(|dir| std::path::PathBuf::from(dir).join("src"));
    // The alias resolutions of every AST-backed route share one parse of each
    // `src/` file; only plain `Operation`s leave the memo's scope.
    crate::parser::with_parse_memo(|| {
        for (idx, route_meta, fn_sig, file_ast) in ast_jobs {
            let fn_sig =
                expanded_signature(fn_sig, &route_meta.file_path, file_ast, src_dir.as_deref());
            let built = with_own_instances(|| build_one(route_meta, &fn_sig));
            if let Some((method, operation)) =
                built.map_err(|error| handler_error(&error, route_meta))?
            {
                results.push((idx, method, operation));
            }
        }
        syn::Result::Ok(())
    })?;

    // Deterministic assembly in original route order.
    results.sort_unstable_by_key(|(idx, _, _)| *idx);
    assemble_path_items(results, metadata, &mut paths, &mut all_tags)?;

    Ok((paths, all_tags))
}

/// How many routes each handler name has (a storage entry without a file is
/// trusted only for the sole route of its name).
fn routes_per_name(metadata: &CollectedMetadata) -> HashMap<&str, usize> {
    let mut routes_per_name: HashMap<&str, usize> = HashMap::new();
    for route in &metadata.routes {
        *routes_per_name
            .entry(route.function_name.as_str())
            .or_default() += 1;
    }
    routes_per_name
}

/// A route's signature and `responses = [..]` types, as [`shared_names`]
/// gives them.
type NamedRoute<'a> = (
    std::borrow::Cow<'a, syn::Signature>,
    Option<std::borrow::Cow<'a, [(u16, String)]>>,
);

/// The signature and the `responses = [..]` types of `route_meta` with every
/// type name several documented types declare resolved through the imports of
/// the handler's module (`shared_idents`), or the error for one that could be
/// any of them. Borrowed as they are in the usual crate, where no name is
/// shared.
fn shared_names<'a>(
    shared: &SharedIdents,
    route_meta: &'a crate::metadata::RouteMetadata,
    fn_sig: &'a syn::Signature,
) -> syn::Result<NamedRoute<'a>> {
    use std::borrow::Cow;
    let declared = route_meta.typed_responses.as_deref().map(Cow::Borrowed);
    if shared.is_empty() {
        return Ok((Cow::Borrowed(fn_sig), declared));
    }
    let module: Vec<String> = std::iter::once("crate")
        .chain(route_meta.module_path.split("::"))
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let mut responses = declared;
    for (index, (_, ty)) in route_meta.typed_responses.iter().flatten().enumerate() {
        if let Some(resolved) = shared.qualify_type(ty, &module)?
            && let Some(responses) = &mut responses
        {
            responses.to_mut()[index].1 = resolved;
        }
    }
    let sig = shared.qualify_signature(fn_sig, &module)?;
    Ok((sig.map_or(Cow::Borrowed(fn_sig), Cow::Owned), responses))
}

/// Apply built operations to their `PathItem`s in route order, rejecting a
/// duplicate `(method, path)` with a compile error that names BOTH conflicting
/// handlers.  Previously `set_operation` silently discarded the earlier
/// operation — dropping a route from the generated spec with no diagnostic.
/// axum itself panics on a duplicate method+path at runtime, so surfacing it at
/// compile time is strictly better than the silent loss.
fn assemble_path_items(
    mut results: Vec<(usize, HttpMethod, vespera_core::route::Operation)>,
    metadata: &CollectedMetadata,
    paths: &mut BTreeMap<String, PathItem>,
    all_tags: &mut BTreeSet<String>,
) -> syn::Result<()> {
    resolve_operation_ids(&mut results, metadata)?;
    // Borrows from `metadata`, which outlives this loop — the map is only ever
    // read inside the duplicate-route error branch below, so cloning the path
    // and handler name for every route was two wasted allocations per route.
    let mut claimed: HashMap<(String, HttpMethod), (&str, &str)> = HashMap::new();
    // The first spelling of each template (R95-MR3-L1).
    let mut first_spelling: HashMap<String, (&str, &str)> = HashMap::new();
    for (idx, method, operation) in results {
        let route_meta = &metadata.routes[idx];
        if let Some(tags) = &route_meta.tags {
            for tag in tags {
                all_tags.insert(tag.clone());
            }
        }
        // Keyed by the OpenAPI template (the `PathItem` key), so `{*rest}`
        // and `{rest}` spellings of one entry name the earlier handler.
        let template = openapi_path_template(&route_meta.path);
        let (path, current) = (route_meta.path.as_str(), route_meta.function_name.as_str());
        // A different spelling of the template collides under any method: the
        // merged entry would otherwise carry the other spelling's operations.
        let first = *first_spelling
            .entry(template.clone())
            .or_insert((current, path));
        let path_item = paths.entry(template.clone()).or_default();
        let other_spelling = spelling(first.1) != spelling(path);
        if other_spelling || path_item.try_set_operation(method, operation).is_some() {
            let (previous, previous_path) = if other_spelling {
                first
            } else {
                claimed
                    .get(&(template.clone(), method))
                    .copied()
                    .unwrap_or(("<unknown>", "<unknown>"))
            };
            // Two spellings of one template (`{{x}}` next to `%7Bx%7D`) are two
            // routes axum serves, but one OpenAPI entry: name that collision.
            let message = if previous_path == path {
                format!(
                    "duplicate route: `{method} {path}` is defined by both `{previous}` and \
                     `{current}` — each (method, path) pair must map to exactly one handler"
                )
            } else {
                format!(
                    "OpenAPI path collision: `{path}` (`{current}`) and `{previous_path}` \
                     (`{previous}`) are both documented as `{template}` — axum serves them as \
                     two paths, but an OpenAPI document has one entry per path; give one of \
                     them another path"
                )
            };
            return Err(syn::Error::new(proc_macro2::Span::call_site(), message));
        }
        claimed.insert(
            (template, method),
            (route_meta.function_name.as_str(), route_meta.path.as_str()),
        );
    }
    Ok(())
}

/// Refuses a route's declared `status = N` that its success response cannot
/// carry (`check_declared_success_status`), spanned at the return type.
fn check_route_status(
    route_meta: &crate::metadata::RouteMetadata,
    fn_sig: &syn::Signature,
    known_schema_names: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> syn::Result<()> {
    check_declared_success_status(
        fn_sig,
        route_meta.success_status,
        known_schema_names,
        struct_definitions,
    )
}

/// Make every operationId unique (OpenAPI: "operationId MUST be unique").
///
/// The id defaults to the handler's fn ident, and file-based routing routinely
/// produces `routes/users.rs::list` + `routes/posts.rs::list`.  When DEFAULT
/// ids collide, every colliding default is qualified with its module path
/// (relative to the routes folder) joined by `_` — `users_list`, `posts_list`,
/// `admin_users_list`.  Non-colliding defaults stay untouched so existing specs
/// do not churn.  An explicit `operation_id = "..."` is never rewritten: a clash
/// involving one (or a clash that survives qualification) is a compile error
/// naming both handlers.
fn resolve_operation_ids(
    results: &mut [BuiltOperation],
    metadata: &CollectedMetadata,
) -> syn::Result<()> {
    let is_default = |idx: usize| metadata.routes[idx].operation_id.is_none();
    let mut default_counts: HashMap<&str, usize> = HashMap::new();
    for (idx, _, operation) in results.iter() {
        if is_default(*idx)
            && let Some(id) = operation.operation_id.as_deref()
        {
            *default_counts.entry(id).or_default() += 1;
        }
    }
    let colliding: HashSet<String> = default_counts
        .into_iter()
        .filter(|&(_, count)| count > 1)
        .map(|(id, _)| id.to_owned())
        .collect();
    if !colliding.is_empty() {
        let common = common_module_prefix_len(&metadata.routes);
        for (idx, _, operation) in results.iter_mut() {
            if is_default(*idx)
                && let Some(id) = operation.operation_id.as_mut()
                && colliding.contains(id.as_str())
            {
                *id = qualified_operation_id(&metadata.routes[*idx], id, common);
            }
        }
    }

    let mut claimed: HashMap<&str, usize> = HashMap::new();
    // `build_operation` always sets an id (explicit or the fn name); an
    // operation without one simply has nothing to claim.
    let with_ids = results.iter().filter_map(|(idx, method, operation)| {
        Some((idx, method, operation.operation_id.as_deref()?))
    });
    for (idx, method, operation_id) in with_ids {
        if let Some(&previous_idx) = claimed.get(operation_id) {
            let previous = &metadata.routes[previous_idx];
            let route_meta = &metadata.routes[*idx];
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!(
                    "duplicate operationId `{operation_id}`: used by both `{prev_handler}` \
                     (`{prev_method} {prev_path}`) and `{handler}` (`{method} {path}`) — \
                     operationIds must be unique; set one explicitly with \
                     `#[vespera::route(..., operation_id = \"...\")]`",
                    prev_handler = handler_display(previous),
                    prev_method = previous.method.to_ascii_uppercase(),
                    prev_path = previous.path,
                    handler = handler_display(route_meta),
                    path = route_meta.path,
                ),
            ));
        }
        claimed.insert(operation_id, *idx);
    }
    Ok(())
}

/// Non-empty `::` segments of a route's module path.
fn module_segments(route: &crate::metadata::RouteMetadata) -> Vec<&str> {
    route
        .module_path
        .split("::")
        .filter(|segment| !segment.is_empty())
        .collect()
}

/// Number of leading module segments shared by EVERY route — normally the
/// routes folder name the collector prepends (`routes::users` → `routes`).
fn common_module_prefix_len(routes: &[crate::metadata::RouteMetadata]) -> usize {
    let mut all = routes.iter().map(module_segments);
    // No routes → no shared prefix (callers only ask when ids collide, i.e.
    // with at least two routes, but `0` is the honest answer regardless).
    all.next().map_or(0, |first| {
        all.fold(first.len(), |common, segments| {
            first
                .iter()
                .zip(&segments)
                .take(common)
                .take_while(|(a, b)| a == b)
                .count()
        })
    })
}

/// `{module segments after the routes folder}_{default id}`.  The collector
/// prefixes every module path with the routes folder name (`routes::admin::users`),
/// so one leading segment is dropped when ALL routes share it.  At least one
/// module segment is always kept so a qualified id never degrades back to the
/// bare fn name; non-identifier characters become `_`.
fn qualified_operation_id(
    route: &crate::metadata::RouteMetadata,
    default_id: &str,
    common: usize,
) -> String {
    let segments = module_segments(route);
    let skip = common.min(1).min(segments.len().saturating_sub(1));
    let mut qualified = String::new();
    for segment in &segments[skip..] {
        qualified.extend(segment.chars().map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        }));
        qualified.push('_');
    }
    qualified.push_str(default_id);
    qualified
}

/// `module::path::handler` for diagnostics (just `handler` at the crate root).
fn handler_display(route: &crate::metadata::RouteMetadata) -> String {
    if route.module_path.is_empty() {
        route.function_name.clone()
    } else {
        format!("{}::{}", route.module_path, route.function_name)
    }
}

/// Reject two handlers mapped to one `(method, path)`, and one path shape
/// spelled with different parameter names (see [`super::route_claims`]).
///
/// Runs on every `vespera!` / `export_app!` expansion — not only when an
/// OpenAPI document is generated — because axum panics on the overlap the
/// moment the router is built, so a spec-less app would otherwise compile.
/// `#[cfg]`-gated routes are left out: their predicates may be exclusive.
pub fn check_duplicate_routes(metadata: &CollectedMetadata) -> Result<(), String> {
    let mut claims = super::route_claims::RouteClaims::default();
    for route in &metadata.routes {
        let handler = handler_display(route);
        claims
            .claim(&route.method, &route.path, &handler)
            .map_err(|conflict| conflict.message(&route.path, &handler))?;
    }
    Ok(())
}

/// Find the first `operationId` shared by two operations across `paths`.
///
/// Used after merging child-app specs (`merge = [...]`), where only the
/// serialized documents — not handler names — are available. Returns
/// `(operation_id, first "METHOD /path", second "METHOD /path")`.
pub fn find_duplicate_operation_id(
    paths: &BTreeMap<String, PathItem>,
) -> Option<(String, String, String)> {
    // The locations are spelled only for the duplicate that is reported.
    let mut seen: HashMap<&str, (HttpMethod, &str)> = HashMap::new();
    for (path, item) in paths {
        for (method, operation) in item.operations() {
            let Some(operation_id) = operation.operation_id.as_deref() else {
                continue;
            };
            if let Some((previous_method, previous_path)) = seen.get(operation_id) {
                return Some((
                    operation_id.to_string(),
                    format!("{previous_method} {previous_path}"),
                    format!("{method} {path}"),
                ));
            }
            seen.insert(operation_id, (method, path));
        }
    }
    None
}

/// The stored signature of each `#[route]` handler, by file and fn name
/// (`None` for a name stored twice).
///
/// A handler of a file that declares a test-only route (`test_only_files`) is
/// left to the file's AST when `fn_index` resolves its name: the stored entry
/// may be the test-only twin, and the document describes the production one
/// (R96-MR0-M1). In every other file the stored entry is the fn the AST shows
/// under that name, so its signature is used even when the collector kept the
/// AST (a file with a handler behind a `#[cfg(..)]` the build cannot count on
/// is read whole): it is alias-expanded already and its operation is built on
/// a worker. Building those from the AST instead ran every route of such a
/// file on the calling thread, alias lookup included (500 routes: 66 ms
/// against 11 ms).
fn build_storage_fn_sigs<'a>(
    route_storage: &'a [StoredRouteInfo],
    fn_index: &FnIndex<'_>,
    test_only_files: &HashSet<String>,
    cwd: &std::path::Path,
) -> StorageFnSigs<'a> {
    let mut storage = HashMap::with_capacity(route_storage.len());
    for s in route_storage {
        // Canonicalise the stored path ONCE per route (it allocates + folds
        // path components + display-renders) and reuse it for both the
        // `already_in_ast` skip check (by reference) and the storage key (by
        // move) — the prior code ran the full normalization twice per route.
        let norm_fp = s.file_path.as_deref().map(|fp| normalize_path_key(fp, cwd));
        let already_in_ast = norm_fp
            .as_ref()
            .filter(|fp| test_only_files.contains(*fp))
            .and_then(|fp| fn_index.get(fp))
            .is_some_and(|fns| fns.get(&s.fn_name).is_some_and(Option::is_some));
        if already_in_ast {
            continue;
        }
        let key = (norm_fp, s.fn_name.as_str());
        storage
            .entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(s.fn_sig_str.as_str()));
    }
    storage
}

/// Run string-backed route-operation builds across worker threads.
///
/// Sequential below [`PARALLEL_THRESHOLD`] jobs — thread spawn overhead
/// dominates tiny projects.  Chunked `std::thread::scope` otherwise
/// (zero new dependencies).
pub(super) const PARALLEL_THRESHOLD: usize = 16;

/// `(original route index, route metadata, fn signature source)` job input.
pub(super) type RouteJob<'a> = (usize, &'a crate::metadata::RouteMetadata, &'a str);

/// `(original route index, resolved method, built operation)` result.
pub(super) type BuiltOperation = (usize, HttpMethod, vespera_core::route::Operation);

/// Builds one operation from a route's resolved fn signature.
pub(super) type OperationBuilder<'a> = dyn Fn(
        &crate::metadata::RouteMetadata,
        &syn::Signature,
    ) -> syn::Result<Option<(HttpMethod, vespera_core::route::Operation)>>
    + Sync
    + 'a;

/// RAII hold on proc-macro2's fallback mode for a parallel section. The hold
/// is counted process-wide (`file_cache::force_fallback`), so a worker's own
/// nested hold never releases the force this section still needs; the force
/// is released even when a worker panics.
struct FallbackGuard {
    _hold: crate::schema_macro::file_cache::Forced,
}

#[cfg(test)]
thread_local! {
    static FALLBACK_FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl FallbackGuard {
    fn force() -> Self {
        let hold = crate::schema_macro::file_cache::force_fallback();
        #[cfg(test)]
        FALLBACK_FORCED.with(|forced| forced.set(true));
        Self { _hold: hold }
    }

    #[cfg(test)]
    fn is_forced() -> bool {
        FALLBACK_FORCED.with(std::cell::Cell::get)
    }
}

#[cfg(test)]
impl Drop for FallbackGuard {
    fn drop(&mut self) {
        FALLBACK_FORCED.with(|forced| forced.set(false));
    }
}

fn run_route_jobs_parallel(
    jobs: &[RouteJob<'_>],
    build_one: &OperationBuilder<'_>,
) -> syn::Result<Vec<BuiltOperation>> {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    run_route_jobs_parallel_on(jobs, build_one, cores)
}

/// [`run_route_jobs_parallel`] on `cores` available threads (tests pass a
/// fixed count, so a 1-vCPU runner still covers the rebuilt-error path).
fn run_route_jobs_parallel_on(
    jobs: &[RouteJob<'_>],
    build_one: &OperationBuilder<'_>,
    cores: usize,
) -> syn::Result<Vec<BuiltOperation>> {
    parallel_filter_map_on(
        jobs,
        &|&(idx, route_meta, fn_sig_str): &RouteJob<'_>| {
            let fn_sig = syn::parse_str::<syn::Signature>(fn_sig_str).map_err(|err| {
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    format!(
                        "vespera: failed to parse stored signature for route '{}': {err}",
                        route_meta.path
                    ),
                )
            })?;
            let built = with_own_instances(|| build_one(route_meta, &fn_sig))
                .map_err(|error| handler_error(&error, route_meta))?;
            Ok(built.map(|(m, op)| (idx, m, op)))
        },
        cores,
    )
}

/// Runs `build` (one operation, one view of a type) with no recursive generic
/// instance of an earlier one in sight. An instance another job materialised
/// is referenced where this one would inline or name another, so a document
/// depended on which jobs shared a thread: on the number of cores.
pub(super) fn with_own_instances<R>(build: impl FnOnce() -> R) -> R {
    let earlier = generic_instances::take_materialized();
    let result = build();
    let own = generic_instances::take_materialized();
    // The first instance of a name is kept, whichever thread built it: the
    // threads' sets are merged in job order.
    generic_instances::merge_materialized(earlier);
    generic_instances::merge_materialized(own);
    result
}

/// The `error` of building the operation of `route_meta`, naming its handler:
/// it has no span of its own (a worker's loses it when `parallel_filter_map`
/// rebuilds the error).
fn handler_error(error: &syn::Error, route_meta: &crate::metadata::RouteMetadata) -> syn::Error {
    syn::Error::new(
        proc_macro2::Span::call_site(),
        format!(
            "{error} (in handler `{}` of `{}`)",
            route_meta.function_name, route_meta.file_path
        ),
    )
}

/// `filter_map` across worker threads for compile-time job fan-out.
///
/// Sequential below [`PARALLEL_THRESHOLD`] jobs (thread spawn overhead
/// dominates tiny projects); chunked `std::thread::scope` otherwise —
/// zero new dependencies.  `f` typically parses source *strings* with
/// `syn` and must return only plain `Send` data: proc-macro2 caches
/// "the compiler bridge works" in a global once it has been used on
/// the macro thread, and worker threads would then take the
/// real-bridge path and panic ("procedural macro API is used outside
/// of a procedural macro") — so the thread-safe fallback
/// implementation is forced for the duration of the parallel section.
/// Workers only ever create fallback tokens, so no compiler/fallback
/// token mixing can occur; the guard restores normal mode even if a
/// worker panics.
pub(super) fn parallel_filter_map<T: Sync, R: Send>(
    jobs: &[T],
    f: &(dyn Fn(&T) -> syn::Result<Option<R>> + Sync),
) -> syn::Result<Vec<R>> {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    parallel_filter_map_on(jobs, f, cores)
}

/// [`parallel_filter_map`] on `cores` available threads (tests pass a fixed
/// count, so a 1-vCPU runner still covers the parallel path).
fn parallel_filter_map_on<T: Sync, R: Send>(
    jobs: &[T],
    f: &(dyn Fn(&T) -> syn::Result<Option<R>> + Sync),
    cores: usize,
) -> syn::Result<Vec<R>> {
    let workers = cores.min(jobs.len().div_ceil(PARALLEL_THRESHOLD));
    if workers <= 1 || jobs.len() < PARALLEL_THRESHOLD {
        return jobs.iter().filter_map(|job| f(job).transpose()).collect();
    }

    // The panic error is built only once the guard has restored normal
    // mode: a `syn::Error` created on this thread keeps its span, and a
    // fallback span would make `to_compile_error()` (run in compiler mode)
    // panic with "compiler/fallback mismatch", hiding the worker's message.
    // `run_parallel` drops its guard on return, before this error is built.
    match run_parallel(jobs, f, workers) {
        Ok(Ok(results)) => Ok(results),
        // A worker's error was built under the forced fallback, so its span is
        // a fallback span. `run_parallel` has dropped its guard by now: rebuild
        // it on a call-site span that `to_compile_error()` accepts.
        Ok(Err(error)) => Err(worker_error(&error)),
        Err(message) => Err(worker_panic_error(&message)),
    }
}

/// The parallel section of [`parallel_filter_map`]; runs with the fallback
/// forced until it returns. `Err` carries a worker's panic message (no span
/// is created here); `Ok(Err)` a worker's own error, still carrying the
/// fallback span its worker created, for the caller to rebuild after the
/// guard has dropped.
fn run_parallel<T: Sync, R: Send>(
    jobs: &[T],
    f: &(dyn Fn(&T) -> syn::Result<Option<R>> + Sync),
    workers: usize,
) -> Result<syn::Result<Vec<R>>, String> {
    // The call-site module is read on the caller's thread BEFORE the fallback
    // is forced: once forced, `Span::call_site()` is a fallback span with no
    // file, so a snapshot taken afterwards is always `None` and every worker
    // would resolve types at the crate root.
    let call_site = crate::schema_macro::call_site_module_snapshot();
    // So is the call-site FILE the crate layout is derived from: without it a
    // worker resolved every `crate::` path in the `src/lib.rs` layout, whatever
    // target the macro was invoked from.
    let call_site_file = crate::schema_macro::crate_layout::call_site_file();
    let _guard = FallbackGuard::force();
    let chunk_size = jobs.len().div_ceil(workers);
    // Workers do not inherit the caller's thread-locals.
    let input_names = request_view::snapshot();
    let test_env = crate::env_access::test_env::snapshot();
    let stored_defaults = super::snapshot_stored_defaults();
    // The caller's current-epoch file reads (contents, fingerprints, listings).
    let files = crate::schema_macro::file_cache::share::snapshot();
    // The line index of each file: the ones the caller keeps, any other derived
    // once for the whole fan-out (the workers share it; the table is dropped with
    // this call).
    let lines = crate::schema_macro::file_cache::SharedLines::from_this_thread();
    let lines = std::sync::Arc::new(lines);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in jobs.chunks(chunk_size) {
            let input_names = std::sync::Arc::clone(&input_names);
            let test_env = std::sync::Arc::clone(&test_env);
            let stored_defaults = std::sync::Arc::clone(&stored_defaults);
            let files = std::sync::Arc::clone(&files);
            let lines = std::sync::Arc::clone(&lines);
            let call_site = call_site.clone();
            let call_site_file = call_site_file.clone();
            handles.push(scope.spawn(move || {
                request_view::install(input_names);
                crate::env_access::test_env::install(test_env);
                super::install_stored_defaults(stored_defaults);
                crate::schema_macro::install_call_site_module(call_site);
                crate::schema_macro::crate_layout::install_call_site(call_site_file);
                crate::schema_macro::file_cache::share::install(&files);
                crate::schema_macro::file_cache::install_shared(Some(lines));
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let results: syn::Result<Vec<R>> =
                        chunk.iter().filter_map(|job| f(job).transpose()).collect();
                    // Recursive generic components built on this worker
                    // travel back to the calling thread, and so do the
                    // types its conversions stopped at.
                    (
                        results,
                        generic_instances::take_materialized(),
                        crate::parser::schema::take_stopped(),
                    )
                }))
            }));
        }
        let mut results: Vec<R> = Vec::with_capacity(jobs.len());
        for handle in handles {
            let worker_result = handle
                .join()
                .map_err(|panic| panic_message(panic.as_ref()))?;
            let (chunk_results, materialized, stopped) =
                worker_result.map_err(|panic| panic_message(panic.as_ref()))?;
            generic_instances::merge_materialized(materialized);
            crate::parser::schema::merge_stopped(stopped);
            match chunk_results {
                Ok(chunk_results) => results.extend(chunk_results),
                Err(error) => return Ok(Err(error)),
            }
        }
        Ok(Ok(results))
    })
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic.downcast_ref::<&str>().map_or_else(
        || {
            panic.downcast_ref::<String>().map_or_else(
                || "parallel macro worker panicked".to_string(),
                std::clone::Clone::clone,
            )
        },
        |message| (*message).to_string(),
    )
}

/// Must run with the fallback no longer forced (see [`parallel_filter_map`]).
fn worker_panic_error(message: &str) -> syn::Error {
    #[cfg(test)]
    assert!(
        !FallbackGuard::is_forced(),
        "worker panic error built while the fallback is forced"
    );
    syn::Error::new(
        proc_macro2::Span::call_site(),
        format!("vespera: parallel OpenAPI worker failed: {message}"),
    )
}

/// Rebuilds a worker's own error on a call-site span. Must run with the
/// fallback no longer forced: the worker built `error` under the forced
/// fallback, so its span is a fallback span.
fn worker_error(error: &syn::Error) -> syn::Error {
    #[cfg(test)]
    assert!(
        !FallbackGuard::is_forced(),
        "worker error rebuilt while the fallback is forced"
    );
    syn::Error::new(proc_macro2::Span::call_site(), error.to_string())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_call_site;
