//! The stored handlers only a test build has, and the production handlers the
//! document lists in their place.

use crate::gather::Gather as _;
use syn::Item;

use super::file_facts::{self, FnDefinition};
use super::gates::Served;
use super::module_scope::{cfg_predicates, undecided_cfgs};
use super::{Place, build_route_path, parsed_route_metadata, route_file, test_scope};
use crate::metadata::{CollectedMetadata, RouteMetadata, TestOnlyRoute};
use crate::route::{RouteInfo, conditional_route_info};
use crate::route_impl::StoredRouteInfo;

/// The `test_only_routes` entries of one route file's stored routes: the
/// ones behind a test-only `#[cfg(..)]`: `verdicts[i]` is the test-only verdict
/// of `stored_routes[i]` (see [`record_stored_test_only_routes`]).
pub(super) fn stored_test_only_routes(
    file_path: &str,
    stored_routes: &[&StoredRouteInfo],
    verdicts: &[bool],
) -> Vec<TestOnlyRoute> {
    // `TestOnlyRoute` carries the method too, so a test-only twin that shares
    // its name with a production route of another method is recorded without
    // dropping that production route from the document.
    stored_routes
        .iter()
        .zip(verdicts)
        .filter(|(_, test_only)| **test_only)
        .map(|(stored, _)| TestOnlyRoute {
            file_path: file_path.to_owned(),
            function_name: stored.fn_name.clone(),
            method: stored
                .method
                .as_deref()
                .unwrap_or("get")
                .to_ascii_lowercase(),
        })
        .into_list()
}

/// The test-only side of the stored routes of the file at `place`: compiled
/// routes behind a test-only `#[cfg(..)]` (a test build registered them) are
/// mounted but never documented, so they are recorded in `test_only_routes`, and
/// the production twin of one (the same fn name, whatever its method or
/// signature) is documented in its place (`documented_twins`, see
/// [`production_twin_routes`]).
///
/// Every one of them is when `file_test_only`, and has no twin then: no build
/// has a `not(test)` handler of a test-only file.
pub(super) fn record_stored_test_only_routes(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    file_test_only: bool,
    stored_routes: &[&StoredRouteInfo],
) {
    let verdicts = if file_test_only {
        vec![true; stored_routes.len()]
    } else {
        let own = stored_routes.iter().any(|stored| stored.own_test_only);
        let gated = |facts: &file_facts::FileFacts| facts.fns.iter().any(|def| def.test_only);
        // Nearly every file: neither the text nor an entry knows a test-only fn.
        if !own && !file_facts::of(place.file).is_some_and(|facts| gated(&facts)) {
            return;
        }
        let defs = test_scope::fn_definitions(place.file);
        let verdict = |stored: &&StoredRouteInfo| stored_is_test_only(&defs, stored);
        let verdicts: Vec<bool> = stored_routes.iter().map(verdict).into_list();
        let twins = production_twin_routes(place, &defs, stored_routes, &verdicts);
        metadata.documented_twins.extend(twins);
        verdicts
    };
    let test_only = stored_test_only_routes(place.file_path, stored_routes, &verdicts);
    metadata.test_only_routes.extend(test_only);
}

/// The documented production twins of the stored test-only routes of the file at
/// `place`.
///
/// A `#[cfg(not(test))]` twin of a stored `#[cfg(test)]` route (the same fn
/// name, whatever its method or signature) is compiled out of this build, so no
/// `#[route]` registered it. The document must still describe it (the
/// `cargo build` document does), so its route is read from the parsed file. It
/// goes to `documented_twins`, not `routes`: the router is generated from
/// `routes`, and this build has no such fn to mount. A stored entry without such
/// a twin needs nothing here.
fn production_twin_routes(
    place: Place<'_>,
    defs: &[FnDefinition],
    stored_routes: &[&StoredRouteInfo],
    verdicts: &[bool],
) -> Vec<RouteMetadata> {
    let twins: Vec<&StoredRouteInfo> = stored_routes
        .iter()
        .copied()
        .filter(|stored| stored.own_test_only && has_production_twin(defs, stored))
        .into_list();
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
        .into_list();
    route_file(place.file).map_or_else(Vec::new, |file_ast| {
        twins
            .into_iter()
            .filter_map(|stored| production_route(&file_ast, place, stored, &compiled))
            .into_list()
    })
}

/// Whether the stored route `stored` is test-only in its file: the verdict
/// [`stored_test_only_routes`] records for it.
pub(super) fn stored_is_test_only(defs: &[FnDefinition], stored: &StoredRouteInfo) -> bool {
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
    place: Place<'_>,
    stored: &StoredRouteInfo,
    compiled: &[&StoredRouteInfo],
) -> Option<RouteMetadata> {
    let name = stored.fn_name.trim_start_matches("r#");
    let method = stored.method.as_deref().unwrap_or("get");
    let mut candidates: Vec<(&syn::ItemFn, RouteInfo, bool)> = file_ast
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
                    Some(place.file),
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
        .into_list();
    let index = candidates
        .iter()
        .position(|(_, _, exact)| *exact)
        .or_else(|| {
            (candidates.len() == 1 && own_cfg_is_production(candidates[0].0)).then_some(0)
        })?;
    let (fn_item, route_info, _) = candidates.swap_remove(index);
    let route_path = build_route_path(place.base_path, route_info.path.as_deref());
    Some(parsed_route_metadata(
        fn_item,
        route_info,
        route_path,
        place.module_path.to_owned(),
        place.file_path.to_owned(),
    ))
}

/// Whether `defs` holds a production (not test-only) fn of the name of the
/// stored route `stored`: its twin, whatever its method or signature.
fn has_production_twin(defs: &[FnDefinition], stored: &StoredRouteInfo) -> bool {
    let name = stored.fn_name.trim_start_matches("r#");
    defs.iter().any(|def| !def.test_only && def.name == name)
}

/// Whether the fn `item` is compiled in every production build by its own
/// attributes.
fn own_cfg_is_production(item: &syn::ItemFn) -> bool {
    Served::behind(&undecided_cfgs(cfg_predicates(&item.attrs))).is_documented()
}
