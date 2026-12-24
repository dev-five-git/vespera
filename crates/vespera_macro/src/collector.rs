//! Collector for routes and structs

use std::collections::HashMap;
use std::path::Path;

use syn::Item;

mod alias_names;
mod file_facts;
mod item_scan;
mod module_scope;
mod module_tree;
mod path_scan;
pub mod test_scope;
mod unstored;

pub use alias_names::{AliasNames, alias_names};
pub use file_facts::{FileScope, may_name, route_file};
pub use item_scan::{
    Import, Leaf, Outlined, OutlinedItem, derive_names, document_hash, facet_text, job_file,
    leaves, names_modules, outline, placed,
};
pub use path_scan::{fingerprints_from_scan, scan_route_folder};
pub use unstored::{documented_off_file, unstored_handlers};

use crate::{
    error::{MacroResult, err_call_site},
    file_utils::{file_to_segments, normalize_display_path, normalize_path_key},
    metadata::{CfgRoute, CollectedMetadata, RouteMetadata},
    route::{conditional_route_info, doc_summary_and_description, has_deprecated_attr},
    route_impl::StoredRouteInfo,
    schema_macro::cfg_eval::without_and_with_test,
};

/// The `#![cfg(..)]` predicates of a route file's own inner attributes (none
/// for a file that cannot be read or parsed): they gate every route in it, as
/// its declaration's `#[cfg(..)]` does.
fn inner_cfgs(file: &Path) -> Vec<String> {
    file_facts::of(file).map_or_else(Vec::new, |facts| facts.inner_cfgs.clone())
}

/// The compile error of a fast-path `file` whose stored handler is declared
/// inside an inline module (see [`module_scope::stored_routes_inline_module`];
/// `gated` is whether the file's module chain or inner attributes gate it).
fn reject_stored_inline_module(
    file: &Path,
    stored_routes: &[&StoredRouteInfo],
    gated: bool,
) -> MacroResult<()> {
    module_scope::stored_routes_inline_module(file, stored_routes, gated).map_or(Ok(()), |found| {
        Err(err_call_site(module_scope::inline_mod_route_error(
            file, &found,
        )))
    })
}

/// Whether `file` is test-only through its own inner `#![cfg(test)]`.
fn inner_test_only(file: &Path) -> bool {
    file_facts::of(file).is_some_and(|facts| facts.inner_test_only)
}

/// Whether the route file `file` has a production `#[cfg(..)]` gate this build
/// cannot count on: its module declaration chain (`module_cfg`, already reduced
/// by `module_scope::undecided_cfgs`) or a top-level handler's own `#[cfg(..)]`.
///
/// Such a file never takes the stored fast path. The slow path sends every
/// handler behind such a gate to `cfg_routes` (mounted under the gate, never
/// documented), but a stored entry records neither the gate nor the handler's
/// own `cfg`, so the fast path would document a route the slow path leaves
/// out, and the document would depend on whether `#[route]` ran before
/// `vespera!`. A gate known to hold (an enabled feature) is no gate: both paths
/// document the route. Test-only gates keep the fast path (`test_only_routes`
/// and the test-twin rules): a file that is test-only as a whole is never gated
/// here.
///
/// The `cfg(not(test))` twin of a `cfg(test)` handler (the same fn name twice)
/// is documented through the test-twin machinery (`documented_twins`), which
/// reads the stored entries: such a handler does not gate the file. Twins told
/// apart by anything else (`feature = "a"` / `not(feature = "a")`, `unix` /
/// `windows`) do: the slow path collects the one this build is known to
/// compile and mounts the other under its gate.
fn production_gated_route_file(
    file: &Path,
    module_cfg: &[String],
    test_scope: &mut test_scope::TestScope,
) -> bool {
    if test_scope.file_test_only(file) || inner_test_only(file) {
        return false;
    }
    if !module_cfg.is_empty() {
        return true;
    }
    file_facts::of(file).is_some_and(|facts| {
        facts.route_fns.iter().any(|route| {
            let own_cfg = module_scope::undecided_cfgs(route.own_cfg.clone());
            let name = route.name.trim_start_matches("r#");
            let twin = facts.fns.iter().filter(|def| def.name == name).count() > 1;
            !(route.test_only || own_cfg.is_empty() || twin && only_outside_test(&own_cfg))
        })
    })
}

/// The stored routes of `file` for the fast path, or `None` when the slow path
/// reads the file instead: no stored entry, or a production-gated file (see
/// [`production_gated_route_file`]). A stored file's per-file invariants are
/// CLONED for every non-last route and MOVED into the last one's push.
fn fast_path_routes<'a, 'b>(
    storage_by_file: &'a HashMap<String, Vec<&'b StoredRouteInfo>>,
    file: &Path,
    file_key: &str,
    module_cfg: &[String],
    test_scope: &mut test_scope::TestScope,
) -> Option<&'a Vec<&'b StoredRouteInfo>> {
    let stored = storage_by_file.get(file_key)?;
    (!production_gated_route_file(file, module_cfg, test_scope)).then_some(stored)
}

/// Kebab-case a route path for the file-based routing convention
/// (snake_case file / folder segments → kebab-case URL), but PRESERVE the
/// contents of `{...}` path parameters verbatim.  Hyphenating a `{user_id}`
/// parameter to `{user-id}` would corrupt the OpenAPI parameter name and
/// break the match with the handler's `Path` extractor, so underscores
/// inside `{...}` are left untouched.
fn kebab_case_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut in_param = false;
    for ch in path.chars() {
        match ch {
            '{' => {
                in_param = true;
                out.push(ch);
            }
            '}' => {
                in_param = false;
                out.push(ch);
            }
            '_' if !in_param => out.push('-'),
            other => out.push(other),
        }
    }
    out
}

/// Join a file-derived `base_path` with an optional `#[route(path = "...")]`
/// suffix.
///
/// Only the file/module-derived `base_path` is kebab-cased (the file-based
/// routing convention: `user_groups.rs` → `/user-groups`). An explicit
/// `path = "..."` is appended verbatim to that base (not kebab-cased) —
/// `#[route(path = "/my_route")]` in `users.rs` serves `/users/my_route`.
///
/// Both collection paths (the `ROUTE_STORAGE` fast path and the `syn` slow
/// path) MUST produce byte-identical route paths for the same route — a
/// one-sided change would make the OpenAPI document depend on whether the
/// fast path happened to be active.  Keeping the join in exactly one place
/// makes that divergence unrepresentable.
fn build_route_path(base_path: &str, custom_path: Option<&str>) -> String {
    let base = kebab_case_path(base_path);
    match custom_path.map(|custom| custom.trim_start_matches('/')) {
        // `path = "/"` (or `""`) is the file route itself: `users.rs` serves
        // `/users`, not a `/users/` trailing-slash twin.
        None | Some("") => base,
        Some(custom) => format!("{}/{custom}", base.trim_end_matches('/')),
    }
}

/// Yield the per-file invariants (`module_path`, `file_path`) for one route.
///
/// The last route of a file MOVES them out (leaving empty `String`s behind);
/// every earlier route CLONES — refcount-free amortization of two `String`
/// allocations per file.
///
/// Both collection paths (the `ROUTE_STORAGE` fast path and the `syn` slow
/// path) need exactly this behaviour, and it must stay identical between them
/// for the same reason [`build_route_path`] documents: a one-sided change
/// would make the emitted metadata depend on which path happened to run.
#[inline]
fn take_or_clone(
    module_path: &mut String,
    file_path: &mut String,
    is_last: bool,
) -> (String, String) {
    if is_last {
        (std::mem::take(module_path), std::mem::take(file_path))
    } else {
        (module_path.clone(), file_path.clone())
    }
}

/// The `test_only_routes` entries of one route file's stored routes: the
/// ones behind a test-only `#[cfg(..)]`: `verdicts[i]` is the test-only verdict
/// of `stored_routes[i]` (see [`record_test_only_routes`]).
fn stored_test_only_routes(
    file_path: &str,
    stored_routes: &[&StoredRouteInfo],
    verdicts: &[bool],
) -> Vec<crate::metadata::TestOnlyRoute> {
    // `TestOnlyRoute` carries the method too, so a test-only twin that shares
    // its name with a production route of another method is recorded without
    // dropping that production route from the document.
    stored_routes
        .iter()
        .zip(verdicts)
        .filter(|(_, test_only)| **test_only)
        .map(|(stored, _)| crate::metadata::TestOnlyRoute {
            file_path: file_path.to_owned(),
            function_name: stored.fn_name.clone(),
            method: stored
                .method
                .as_deref()
                .unwrap_or("get")
                .to_ascii_lowercase(),
        })
        .collect()
}

/// The test-only side of one file's stored routes: compiled routes behind a
/// test-only `#[cfg(..)]` (a test build registered them) are mounted but never
/// documented, so they are recorded in `test_only_routes`, and the production
/// twin of one (the same fn name, whatever its method or signature) is
/// documented in its place (`documented_twins`, see [`production_twin_routes`]).
fn record_test_only_routes(
    metadata: &mut CollectedMetadata,
    file: &Path,
    (file_path, base_path, module_path): (&str, &str, &str),
    file_test_only: bool,
    stored_routes: &[&StoredRouteInfo],
    module_cfg: &[String],
) {
    let defs = test_scope::fn_definitions(file);
    // One verdict per stored route, shared by the test-only record and the
    // production twins (which need the same split).
    let verdicts: Vec<bool> = stored_routes
        .iter()
        .map(|stored| file_test_only || stored_is_test_only(&defs, stored))
        .collect();
    metadata
        .test_only_routes
        .extend(stored_test_only_routes(file_path, stored_routes, &verdicts));
    // No build has a `not(test)` handler of a test-only file.
    if file_test_only {
        return;
    }
    metadata.documented_twins.extend(production_twin_routes(
        file,
        (file_path, base_path, module_path),
        &defs,
        stored_routes,
        &verdicts,
    ));
    metadata.documented_twins.extend(unstored_not_test_routes(
        file,
        (file_path, base_path, module_path),
        module_cfg,
        stored_routes,
    ));
}

/// Keeps the AST of `file` (keyed by `file_path`) when it contributed documented
/// twins (`has_twins`): the path builder reads a twin's signature off that AST
/// (`openapi_generator/paths.rs`), and a stored entry of the same name must not
/// stand in for it (R96-MR0-M1, R96-MR0-M2).
fn keep_twin_file_ast(
    file_asts: &mut HashMap<String, syn::File>,
    file: &Path,
    file_path: &str,
    has_twins: bool,
) {
    if has_twins && let Some(file_ast) = route_file(file) {
        file_asts.entry(file_path.to_owned()).or_insert(file_ast);
    }
}

/// Pushes the handlers of a file gated by `module_cfg` (see the gated branch of
/// `collect_metadata_from_files`). When they contribute `not(test)` twins the
/// file's AST is kept for them: the path builder reads their signatures off it
/// (R97-MRO-0-M1). The key is cloned first, as the push may move `file_path`.
fn push_gated_file_routes(
    metadata: &mut CollectedMetadata,
    file_asts: &mut HashMap<String, syn::File>,
    file: &Path,
    (base_path, module_path, file_path): (&str, &mut String, &mut String),
    file_ast: &syn::File,
    module_cfg: &[String],
) {
    let twins_key = file_path.clone();
    let twins_before = metadata.documented_twins.len();
    push_parsed_routes(
        metadata,
        base_path,
        module_path,
        file_path,
        file_ast,
        module_cfg,
    );
    let has_twins = metadata.documented_twins.len() > twins_before;
    keep_twin_file_ast(file_asts, file, &twins_key, has_twins);
}

/// Fast path: push one file's routes straight from its `ROUTE_STORAGE`
/// entries, without parsing the route file for route discovery. The caller's
/// test-scope and inner-attribute decisions read plain data kept once per
/// content version (`file_cache::derived`), so they parse the file at most
/// once per content version too.
///
/// `module_path` / `file_path` are the per-file invariants; the last route
/// MOVES them out via [`take_or_clone`], every earlier route clones.
fn push_stored_routes(
    metadata: &mut CollectedMetadata,
    base_path: &str,
    module_path: &mut String,
    file_path: &mut String,
    stored_routes: &[&StoredRouteInfo],
) {
    let n = stored_routes.len();
    for (i, stored) in stored_routes.iter().enumerate() {
        let route_path = build_route_path(base_path, stored.custom_path.as_deref());

        // `#[route]` already resolved the description at expansion
        // time (explicit attribute OR doc comment — see
        // `process_route_attribute`), so `stored.description` is
        // authoritative.  Re-parsing `fn_sig_str` here could never
        // find a doc comment the attribute macro didn't.
        let description = stored.description.clone();

        let (mp, fp) = take_or_clone(module_path, file_path, i + 1 == n);

        metadata.routes.push(RouteMetadata {
            // `#[route]` bare form defaults to GET — mirror the
            // slow path (`route::utils`), which resolves a
            // missing method to "get".  `unwrap_or_default()`
            // produced "" here, silently dropping such routes
            // from the OpenAPI doc when the fast path is active.
            method: stored.method.clone().unwrap_or_else(|| "get".to_string()),
            path: route_path,
            function_name: stored.fn_name.clone(),
            module_path: mp,
            file_path: fp,
            success_status: stored.success_status,
            error_status: stored.error_status.clone(),
            typed_responses: stored.typed_responses.clone(),
            tags: stored.tags.clone(),
            security: stored.security.clone(),
            headers: stored.headers.clone(),
            operation_id: stored.operation_id.clone(),
            summary: stored.summary.clone(),
            request_example: stored.request_example.clone(),
            response_example: stored.response_example.clone(),
            deprecated: stored.deprecated,
            description,
        });
    }
}

/// Slow path: push one file's routes by walking its already-parsed `syn` AST.
///
/// Field-for-field and order-for-order this MUST stay identical to
/// [`push_stored_routes`] — see the invariant documented on
/// [`build_route_path`] and [`take_or_clone`].
///
/// Handlers gated by `module_cfg` (the file's module declaration chain) or
/// by their own `#[cfg(..)]` go to `metadata.cfg_routes` instead — see
/// [`CfgRoute`].
fn push_parsed_routes(
    metadata: &mut CollectedMetadata,
    base_path: &str,
    module_path: &mut String,
    file_path: &mut String,
    file_ast: &syn::File,
    module_cfg: &[String],
) {
    // The `not(test)`-only routes of this file are documented too (see
    // `not_test_twin_routes`). They stay out of `routes`: a build that compiles
    // one in mounts it through `cfg_routes` (gated `cfg(all(not(test)))`), and a
    // test build does not compile it, so it is documented exactly once, here.
    let route_fns: Vec<file_facts::RouteFn> = file_ast
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Fn(fn_item) => file_facts::RouteFn::of(fn_item),
            _ => None,
        })
        .collect();
    metadata.documented_twins.extend(not_test_twin_routes(
        &route_fns,
        (file_path.as_str(), base_path, module_path.as_str()),
        module_cfg,
        &[],
    ));
    // Pre-collect (fn_item, owned RouteInfo) pairs so we can
    //   1. detect the last route up-front (symmetric with fast path),
    //   2. MOVE owned RouteInfo fields (method / error_status / tags /
    //      description) into RouteMetadata instead of re-cloning them.
    let mut route_entries: Vec<(&syn::ItemFn, crate::route::RouteInfo)> = Vec::new();
    for item in &file_ast.items {
        let Item::Fn(fn_item) = item else { continue };
        // A test harness fn is never a handler: `#[route]` refuses it (see
        // `route_impl::validate_route_fn`), so it is not mounted either. Under
        // `--test` `#[tokio::test]` leaves a sync wrapper that axum rejects.
        if test_scope::attrs_test_harness(&fn_item.attrs) {
            continue;
        }
        let Some(route_info) = conditional_route_info(&fn_item.attrs) else {
            continue;
        };
        let mut cfg = module_cfg.to_vec();
        cfg.extend(module_scope::undecided_cfgs(module_scope::cfg_predicates(
            &fn_item.attrs,
        )));
        if cfg.is_empty() {
            route_entries.push((fn_item, route_info));
        } else {
            metadata.cfg_routes.push(CfgRoute {
                cfg,
                path: build_route_path(base_path, route_info.path.as_deref()),
                method: route_info.method,
                module_path: module_path.clone(),
                function_name: fn_item.sig.ident.to_string(),
                file_path: file_path.clone(),
                deprecated: has_deprecated_attr(&fn_item.attrs),
            });
        }
    }

    // Recorded like the stored ones (`stored_test_only_routes`): the entry a
    // test build stored for one must not lend its signature to the production
    // twin the document describes. A twin this build mounts, told apart by a
    // feature (`cfg(not(feature = "mock"))`), stands in `routes`: a record of
    // its name and method would take it out of the document.
    let mounted = |route_fn: &file_facts::RouteFn| {
        route_entries.iter().any(|(fn_item, route_info)| {
            fn_item.sig.ident == route_fn.name && route_info.method == route_fn.route.method
        })
    };
    let test_only = route_fns
        .iter()
        .filter(|route_fn| route_fn.test_only && !mounted(route_fn));
    metadata
        .test_only_routes
        .extend(test_only.map(|route_fn| crate::metadata::TestOnlyRoute {
            file_path: file_path.clone(),
            function_name: route_fn.name.clone(),
            method: route_fn.route.method.clone(),
        }));

    let n = route_entries.len();
    for (i, (fn_item, route_info)) in route_entries.into_iter().enumerate() {
        let route_path = build_route_path(base_path, route_info.path.as_deref());
        let (mp, fp) = take_or_clone(module_path, file_path, i + 1 == n);
        metadata.routes.push(parsed_route_metadata(
            fn_item, route_info, route_path, mp, fp,
        ));
    }
}

/// The `RouteMetadata` of one route read from its parsed fn (the slow path,
/// and the production twins of [`production_twin_routes`]).
fn parsed_route_metadata(
    fn_item: &syn::ItemFn,
    route_info: crate::route::RouteInfo,
    route_path: String,
    module_path: String,
    file_path: String,
) -> RouteMetadata {
    // Summary / description: route attributes > doc comment (first
    // line → summary, rest → description) — same rule as `#[route]`.
    let (summary, description) =
        doc_summary_and_description(route_info.summary, route_info.description, &fn_item.attrs);
    RouteMetadata {
        method: route_info.method,
        path: route_path,
        function_name: fn_item.sig.ident.to_string(),
        module_path,
        file_path,
        success_status: route_info.success_status,
        error_status: route_info.error_status,
        typed_responses: route_info.typed_responses,
        tags: route_info.tags,
        security: route_info.security,
        headers: route_info.headers,
        operation_id: route_info.operation_id,
        summary,
        request_example: route_info.request_example,
        response_example: route_info.response_example,
        deprecated: route_info.deprecated || has_deprecated_attr(&fn_item.attrs),
        description,
    }
}

/// The documented production twins of `file`'s stored test-only routes.
///
/// A `#[cfg(not(test))]` twin of a stored `#[cfg(test)]` route (the same fn
/// name, whatever its method or signature) is compiled out of this build, so no
/// `#[route]` registered it. The document must still describe it (the
/// `cargo build` document does), so its route is read from the parsed file. It
/// goes to `documented_twins`, not `routes`: the router is generated from
/// `routes`, and this build has no such fn to mount. A stored entry without such
/// a twin needs nothing here.
fn production_twin_routes(
    file: &Path,
    (file_path, base_path, module_path): (&str, &str, &str),
    defs: &[test_scope::FnDefinition],
    stored_routes: &[&StoredRouteInfo],
    verdicts: &[bool],
) -> Vec<RouteMetadata> {
    let twins: Vec<&StoredRouteInfo> = stored_routes
        .iter()
        .copied()
        .filter(|stored| stored.own_test_only && has_production_twin(defs, stored))
        .collect();
    if twins.is_empty() {
        return Vec::new();
    }
    // The compiled (non-test-only) stored routes, by the verdicts already taken.
    let compiled: Vec<&StoredRouteInfo> = stored_routes
        .iter()
        .copied()
        .zip(verdicts)
        .filter(|(_, test_only)| !**test_only)
        .map(|(stored, _)| stored)
        .collect();
    route_file(file).map_or_else(Vec::new, |file_ast| {
        twins
            .into_iter()
            .filter_map(|stored| {
                production_route(
                    &file_ast,
                    file,
                    (file_path, base_path, module_path),
                    stored,
                    &compiled,
                )
            })
            .collect()
    })
}

/// Whether the stored route `stored` is test-only in its file: the verdict
/// [`stored_test_only_routes`] records for it.
fn stored_is_test_only(defs: &[test_scope::FnDefinition], stored: &StoredRouteInfo) -> bool {
    test_scope::route_test_only(
        defs,
        stored.fn_name.trim_start_matches("r#"),
        stored.method.as_deref().unwrap_or("get"),
        &stored.fn_sig_str,
        stored.own_test_only,
    )
}

/// The route of the production fn that is `stored`'s twin in `file_ast`
/// (`None` when the file has no such route).
///
/// The candidates are the non-test-only `#[route]` fns of the name. The one
/// with the stored method and signature is the twin; without one, a sole
/// candidate is, unless its own cfg gates it outside every production build
/// (a feature or a platform: this build may not compile it). Several candidates
/// with neither are feature-gated production alternatives this build cannot tell
/// apart: nothing is documented for them (a known gap, see the changepack note).
///
/// `compiled` holds the stored routes that are not test-only: a candidate whose
/// own cfg may leave it out of this build is the twin only when the compiled
/// build registered the same fn (same method and signature) as well.
fn production_route(
    file_ast: &syn::File,
    file: &Path,
    (file_path, base_path, module_path): (&str, &str, &str),
    stored: &StoredRouteInfo,
    compiled: &[&StoredRouteInfo],
) -> Option<RouteMetadata> {
    let name = stored.fn_name.trim_start_matches("r#");
    let method = stored.method.as_deref().unwrap_or("get");
    let mut candidates: Vec<(&syn::ItemFn, crate::route::RouteInfo, bool)> = file_ast
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Fn(fn_item)
                if fn_item.sig.ident.to_string().trim_start_matches("r#") == name
                    && !test_scope::fn_test_only(&fn_item.attrs) =>
            {
                let route_info = conditional_route_info(&fn_item.attrs)?;
                let sig = crate::route_impl::stored_signature_in(
                    &fn_item.sig,
                    Some(file),
                    Some(file_ast),
                );
                let exact = route_info.method.eq_ignore_ascii_case(method)
                    && quote::quote!(#sig).to_string() == stored.fn_sig_str
                    && (own_cfg_is_production(fn_item)
                        || compiled.iter().any(|twin| {
                            twin.fn_name.trim_start_matches("r#") == name
                                && twin
                                    .method
                                    .as_deref()
                                    .unwrap_or("get")
                                    .eq_ignore_ascii_case(method)
                                && twin.fn_sig_str == stored.fn_sig_str
                        }));
                Some((fn_item, route_info, exact))
            }
            _ => None,
        })
        .collect();
    let index = candidates
        .iter()
        .position(|(_, _, exact)| *exact)
        .or_else(|| {
            (candidates.len() == 1 && own_cfg_is_production(candidates[0].0)).then_some(0)
        })?;
    let (fn_item, route_info, _) = candidates.swap_remove(index);
    let route_path = build_route_path(base_path, route_info.path.as_deref());
    Some(parsed_route_metadata(
        fn_item,
        route_info,
        route_path,
        module_path.to_owned(),
        file_path.to_owned(),
    ))
}

/// Whether `defs` holds a production (not test-only) fn of the name of the
/// stored route `stored`: its twin, whatever its method or signature.
fn has_production_twin(defs: &[test_scope::FnDefinition], stored: &StoredRouteInfo) -> bool {
    let name = stored.fn_name.trim_start_matches("r#");
    defs.iter().any(|def| !def.test_only && def.name == name)
}

/// Whether the fn `item` is compiled in every production build by its own
/// attributes: no `cfg` at all, or one `only_outside_test` accepts.
fn own_cfg_is_production(item: &syn::ItemFn) -> bool {
    let cfg = module_scope::undecided_cfgs(module_scope::cfg_predicates(&item.attrs));
    cfg.is_empty() || only_outside_test(&cfg)
}

/// Whether `cfg` (the predicates gating one route, its module chain's and its
/// own) holds in every build but a test build: each predicate is
/// production-only (see [`is_production_only`]). An undecided predicate
/// (`unix`) or a test-only one makes it false.
fn only_outside_test(cfg: &[String]) -> bool {
    !cfg.is_empty() && cfg.iter().all(|predicate| is_production_only(predicate))
}

/// Whether the cfg predicate `predicate` holds in every production build of
/// this feature set and not in every test build: `not(test)`, alone or beside
/// what this build decides (`all(not(test), feature = "on")`,
/// `not(any(test, feature = "off"))`). A predicate a production build is not
/// known to satisfy (`unix`, a disabled feature, a bare `test`, an unparsable
/// one) is not.
fn is_production_only(predicate: &str) -> bool {
    let [production, test] = without_and_with_test(predicate);
    production == Some(true) && test != Some(true)
}

/// The `not(test)`-only routes among `route_fns` (the top-level `#[route]` fns
/// of one file, see [`file_facts::RouteFn`]) that `stored_names` does not name,
/// as documented route metadata. A route behind such a gate is compiled out of
/// the test build, so no stored entry records it, while `cargo build` documents
/// it. A fn named by a stored entry is the twin case (`production_twin_routes`)
/// or a feature-gated alternative (a documented gap), so it is skipped here.
fn not_test_twin_routes(
    route_fns: &[file_facts::RouteFn],
    (file_path, base_path, module_path): (&str, &str, &str),
    module_cfg: &[String],
    stored_names: &[&str],
) -> Vec<RouteMetadata> {
    route_fns
        .iter()
        .filter_map(|route_fn| {
            if stored_names.contains(&route_fn.name.trim_start_matches("r#")) {
                return None;
            }
            let mut cfg = module_cfg.to_vec();
            cfg.extend(module_scope::undecided_cfgs(route_fn.own_cfg.clone()));
            if !only_outside_test(&cfg) {
                return None;
            }
            let mut route = route_fn.route.clone();
            route.path = build_route_path(base_path, route_fn.custom_path.as_deref());
            module_path.clone_into(&mut route.module_path);
            file_path.clone_into(&mut route.file_path);
            Some(route)
        })
        .collect()
}

/// `not_test_twin_routes` of a fast-path `file` (read off its `file_facts`);
/// its stored entries name the routes the test build kept.
fn unstored_not_test_routes(
    file: &Path,
    (file_path, base_path, module_path): (&str, &str, &str),
    module_cfg: &[String],
    stored_routes: &[&StoredRouteInfo],
) -> Vec<RouteMetadata> {
    let stored_names: Vec<&str> = stored_routes
        .iter()
        .map(|stored| stored.fn_name.trim_start_matches("r#"))
        .collect();
    file_facts::of(file).map_or_else(Vec::new, |facts| {
        not_test_twin_routes(
            &facts.route_fns,
            (file_path, base_path, module_path),
            module_cfg,
            &stored_names,
        )
    })
}

/// The compile error of a route file the collector cannot load: an unreadable
/// file (named with its I/O error) or a file that does not parse (with syn's
/// error text and the syntax hint).
fn unloadable_route_file(file: &Path) -> String {
    let display = file.display();
    match std::fs::read_to_string(file) {
        Err(error) => format!(
            "vespera! macro: cannot read '{display}': {error}. Verify the file exists and is readable."
        ),
        Ok(content) => {
            let syntax = syn::parse_file(&content)
                .err()
                .map_or_else(String::new, |error| format!(": {error}"));
            format!(
                "vespera! macro: cannot parse '{display}'{syntax}. Fix the Rust syntax errors in this file."
            )
        }
    }
}

/// The hash of the `mod` table of the route folder `folder_path` (see
/// `ModuleTable::digest`) for the scanned `route_files`, which the route-cache
/// key covers.
pub fn module_table_hash(folder_path: &Path, route_files: &[&Path]) -> u64 {
    module_tree::ModuleTable::shared(folder_path, route_files).digest()
}

/// Collect routes from a folder (structs come from `SCHEMA_STORAGE`, not
/// from this scan).
///
/// When `route_storage` contains entries with `file_path`, files covered by
/// `ROUTE_STORAGE` skip route discovery parsing — route metadata is built
/// directly from the stored data (test-scope checks reuse the file cache).
/// Default values for `serde(default = "fn")` are already extracted by
/// `#[derive(Schema)]` into `SCHEMA_STORAGE.field_defaults`.
///
/// Returns the metadata AND the parsed ASTs of the slow-path files only (a
/// file with a `ROUTE_STORAGE` entry is absent from the map). The map is the
/// `file_cache` argument of `openapi_generator` (fed by
/// `vespera_impl::openapi_io`) and of
/// `parser::validate_schema_backed_extractors_with_cache`. The validator falls
/// back to the file cache for an absent file, so that file is not parsed
/// twice; `openapi_generator` takes an absent route file from `ROUTE_STORAGE`
/// and its defaults from `SCHEMA_STORAGE` instead (round-40 MR0-L1).
// Test-only convenience wrapper: `vespera!` / `export_app!` reach the collector
// through `collect_metadata_from_files` (which reuses the cache's single
// directory walk), so this folder-walking variant exists purely for the unit
// tests that exercise the collector end-to-end. `#[cfg(test)]` keeps it (and its
// `collect_files` dependency) out of the shipped proc-macro entirely.
#[cfg(test)]
pub fn collect_metadata(
    folder_path: &Path,
    folder_name: &str,
    route_storage: &[StoredRouteInfo],
) -> MacroResult<(CollectedMetadata, HashMap<String, syn::File>)> {
    let files = crate::file_utils::collect_files(folder_path).map_err(|e| err_call_site(format!("vespera! macro: failed to scan route folder '{}': {}. Verify the folder exists and is readable.", folder_path.display(), e)))?;
    collect_metadata_from_files(
        files.iter().map(std::path::PathBuf::as_path),
        folder_path,
        folder_name,
        route_storage,
    )
}

/// The ROUTE_STORAGE index key of a route file: its canonical path when the
/// file exists (`file_cache::canonicalize_cached`, memoised per invocation),
/// else the lexical [`normalize_path_key`]. The stored `#[route]` path and the
/// walked path may spell one file differently, so both sides go through here.
pub fn route_file_key(path: &Path, cwd: &Path) -> String {
    let canonical = crate::schema_macro::file_cache::canonicalize_cached(path);
    normalize_path_key(&canonical.as_deref().unwrap_or(path).to_string_lossy(), cwd)
}

/// [`collect_metadata`] over a **pre-scanned** file list — lets
/// `vespera!` reuse the single directory walk it already performed
/// for cache fingerprinting instead of walking the folder twice.
// One loop body holds both paths (fast and slow) of one file: splitting it
// would pass the same per-file state through a dozen parameters.
#[allow(clippy::too_many_lines)]
pub fn collect_metadata_from_files<'a>(
    files: impl IntoIterator<Item = &'a Path>,
    folder_path: &Path,
    folder_name: &str,
    route_storage: &[StoredRouteInfo],
) -> MacroResult<(CollectedMetadata, HashMap<String, syn::File>)> {
    let mut metadata = CollectedMetadata::new();

    // Borrows the caller's path source (slice or pre-scanned `(path, mtime)`
    // pairs) by `&Path`, so neither `vespera!` (cache miss) nor
    // `collect_metadata` needs to clone the path list. `file_asts` only holds
    // slow-path (non-ROUTE_STORAGE) parses, so a default-capacity map is fine.
    let mut file_asts = HashMap::new();

    // Index ROUTE_STORAGE entries by **canonicalized** file path for O(1)
    // lookup.  `#[route]` records `Span::local_file()`, which rustc
    // reports relative to its invocation directory (e.g.
    // `src\routes\users.rs`), while the collector walks
    // `{CARGO_MANIFEST_DIR}/src/{folder}` producing absolute paths with
    // platform separators.  Comparing the raw strings never matches —
    // silently disabling the fast path and re-parsing every route file
    // on each cache miss.  `route_file_key` resolves both sides, so the keys
    // match regardless of cwd-relativity, separator style, or a symlink /
    // junction / short name that spells the same file.
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut storage_by_file: HashMap<String, Vec<&StoredRouteInfo>> = HashMap::new();
    for stored in route_storage {
        if let Some(ref fp) = stored.file_path {
            storage_by_file
                .entry(route_file_key(Path::new(fp), &cwd))
                .or_default()
                .push(stored);
        }
    }

    let folder_module = crate::router_codegen::route_dir_module_path(folder_name);
    // The `mod` chain of every route file of the folder, read off the module
    // tree once (`#[path]` modules of any directory included).
    let files: Vec<&Path> = files.into_iter().collect();
    let modules = module_tree::ModuleTable::shared(folder_path, &files);
    let mut test_scope = test_scope::TestScope::current();
    for file in files {
        if file.extension().is_none_or(|e| e != "rs") {
            continue;
        }

        let mut file_path = normalize_display_path(file);
        // Fast-path lookup key, computed once and reused below.
        let file_key = route_file_key(file, &cwd);

        let segments = file
            .strip_prefix(folder_path)
            .map(|file_stem| file_to_segments(file_stem, folder_path))
            .map_err(|e| {
                err_call_site(format!(
                    "Failed to strip prefix from file: {} (base: {}): {}",
                    file.display(),
                    folder_path.display(),
                    e
                ))
            })?;
        if let Some((first, other)) = modules.name_conflict(&segments) {
            return Err(err_call_site(format!(
                "vespera! macro: route file '{}' is loaded by cfg-disjoint `mod` declarations that name it `{first}` and `{other}`; give them one name so its call path is the same on every platform",
                file.display()
            )));
        }

        // The route dir's own `mod.rs` has no segments: its module is the
        // route dir itself (`routes`, never `routes::`). The call path names
        // the modules as declared (a `#[path]` module is not named after its
        // file).
        let declared = modules.declared_segments(&segments);
        // A file a declaration outside the folder loads (`#[path]` in the crate
        // root) is called from the crate root, not through the folder module.
        let folder_module = (!modules.crate_rooted(&segments)).then_some(folder_module.as_str());
        let mut module_path = folder_module
            .into_iter()
            .chain(declared.iter().map(String::as_str))
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>()
            .join("::");

        let base_path = format!("/{}", segments.join("/"));

        // The file's module declaration chain and inner `#![cfg(..)]`s.
        let module_cfg = module_scope::undecided_cfgs(
            [modules.cfg_predicates(&segments), inner_cfgs(file)].concat(),
        );
        // Fast path: the stored routes of this file (see `fast_path_routes`).
        let stored_routes = fast_path_routes(
            &storage_by_file,
            file,
            &file_key,
            &module_cfg,
            &mut test_scope,
        );
        if let Some(stored_routes) = stored_routes {
            reject_stored_inline_module(file, stored_routes, !module_cfg.is_empty())?;
            let file_test_only = test_scope.file_test_only(file) || inner_test_only(file);
            let twins_before = metadata.documented_twins.len();
            record_test_only_routes(
                &mut metadata,
                file,
                (&file_path, &base_path, &module_path),
                file_test_only,
                stored_routes,
                &module_cfg,
            );
            let has_twins = metadata.documented_twins.len() > twins_before;
            keep_twin_file_ast(&mut file_asts, file, &file_path, has_twins);
            push_stored_routes(
                &mut metadata,
                &base_path,
                &mut module_path,
                &mut file_path,
                stored_routes,
            );

            // The other fast-path routes need no file_asts entry:
            // #[derive(Schema)] already extracts serde(default = "fn") values
            // into SCHEMA_STORAGE.field_defaults (Priority 0 in process_default_functions)
        } else {
            let before = (metadata.routes.len(), metadata.documented_twins.len());
            let parsed = route_file(file);
            if !module_cfg.is_empty() {
                // Never registered by `#[route]` and declared behind
                // `#[cfg(..)]`: compiled out, or expanded after `vespera!`.
                // rustc never reads a compiled-out file, so an unparsable one
                // contributes nothing.
                //
                // Only the file's top-level handlers are recorded here. An
                // inline `mod { .. }` handler is skipped WITHOUT the
                // inline-module rejection that an ungated file gets
                // (`module_scope::inline_mod_route`): the gate may compile the
                // whole file out, and an error would fire for a build that
                // never reads it. Pinned by `tests_inline_cfg`; see the
                // inline-module rule in `module_scope`.
                if let Some(file_ast) = parsed {
                    push_gated_file_routes(
                        &mut metadata,
                        &mut file_asts,
                        file,
                        (&base_path, &mut module_path, &mut file_path),
                        &file_ast,
                        &module_cfg,
                    );
                }
                unstored::leave_out_test_only(&mut metadata, before, file, &mut test_scope);
                continue;
            }
            let file_ast = parsed.ok_or_else(|| err_call_site(unloadable_route_file(file)))?;

            // `entry` hashes and probes `file_path` ONCE and hands back a
            // borrow of the slot it just filled; the previous
            // `insert(..) + &file_asts[&file_path]` pair re-hashed and
            // re-probed the same key purely to re-borrow the value it had
            // just moved in.  It also removes an `Index` panic site, which
            // vespera_macro/AGENTS.md forbids in the collector.
            //
            // The `clone()` stays: the map needs to own its key, because
            // `push_parsed_routes` takes `&mut file_path` and may `mem::take`
            // it for the file's last route.
            if let Some(found) = module_scope::inline_mod_route(&file_ast.items, &|_| false) {
                return Err(err_call_site(module_scope::inline_mod_route_error(
                    file, &found,
                )));
            }
            let file_ast: &syn::File = file_asts.entry(file_path.clone()).or_insert(file_ast);

            push_parsed_routes(
                &mut metadata,
                &base_path,
                &mut module_path,
                &mut file_path,
                file_ast,
                &[],
            );
            unstored::leave_out_test_only(&mut metadata, before, file, &mut test_scope);
        }
    }

    Ok((metadata, file_asts))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_crate_root;
#[cfg(test)]
mod tests_gated_storage;
#[cfg(test)]
mod tests_inline_cfg;
#[cfg(test)]
mod tests_inner_attrs;
#[cfg(test)]
mod tests_inner_cfg;
#[cfg(test)]
mod tests_mixed_gates;
#[cfg(test)]
mod tests_not_test;
#[cfg(test)]
mod tests_read_errors;
#[cfg(test)]
mod tests_storage_key;
#[cfg(test)]
mod tests_twins;

#[cfg(test)]
mod tests_harness_mount;
