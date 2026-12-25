//! The handlers of a route file read off its text (`file_facts`): those of a
//! file no `#[route]` stored or a production `#[cfg(..)]` gates, and those the
//! stored entries of any other file do not name.

use crate::gather::Gather as _;
use std::collections::HashSet;

use super::file_facts::{self, RouteFn};
use super::gates::Served;
use super::module_scope::undecided_cfgs;
use super::{Place, build_route_path, push_stored_routes, twins};
use crate::metadata::{CfgRoute, CollectedMetadata, RouteMetadata, TestOnlyRoute};
use crate::route_impl::StoredRouteInfo;

impl Place<'_> {
    /// The gates around `handler` this build cannot count on.
    fn gates_of(&self, handler: &RouteFn) -> Vec<String> {
        let own = undecided_cfgs(handler.own_cfg.clone());
        [self.gates, own.as_slice()].concat()
    }

    /// The route of `handler`.
    fn route(&self, handler: &RouteFn) -> RouteMetadata {
        RouteMetadata {
            path: build_route_path(self.base_path, handler.custom_path.as_deref()),
            module_path: self.module_path.to_owned(),
            file_path: self.file_path.to_owned(),
            ..handler.route.clone()
        }
    }
}

/// `names` without the `r#` of the raw ones, which not every reader keeps.
fn unraw<'n>(names: impl Iterator<Item = &'n String>) -> HashSet<&'n str> {
    names.map(|name| name.trim_start_matches("r#")).collect()
}

/// Slow path: pushes the routes of the file at `place`, whose handlers are
/// `route_fns`.
///
/// What it pushes for a handler MUST be what [`push_stored_routes`] pushes for
/// its stored entry, field for field: see the invariant documented on
/// [`build_route_path`].
///
/// A handler behind a gate of its file or of its own goes to
/// `metadata.cfg_routes` instead (see [`CfgRoute`]). One only a test build
/// leaves out (`not(test)`) is documented too, and stays out of `routes`: a
/// build that compiles it mounts it through `cfg_routes`, a test build does not
/// have it, so it is documented exactly once, through `documented_twins`.
pub(super) fn push_walked_routes(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    route_fns: &[RouteFn],
) {
    let before = metadata.routes.len();
    for handler in route_fns {
        let cfg = place.gates_of(handler);
        let served = Served::behind(&cfg);
        if served == Served::Always {
            metadata.routes.push(place.route(handler));
            continue;
        }
        let route = place.route(handler);
        metadata.cfg_routes.push(CfgRoute {
            cfg,
            path: route.path.clone(),
            method: route.method.clone(),
            module_path: route.module_path.clone(),
            function_name: route.function_name.clone(),
            file_path: route.file_path.clone(),
            deprecated: handler.deprecated_attr,
        });
        if served.is_documented() {
            metadata.documented_twins.push(route);
        }
    }
    // Recorded like the stored ones (`twins::stored_test_only_routes`): the
    // entry a test build stored for one must not lend its signature to the
    // production twin the document describes. A twin this build mounts, told
    // apart by a feature (`cfg(not(feature = "mock"))`), stands in `routes`: a
    // record of its name and method would take it out of the document.
    let mounted = &metadata.routes[before..];
    let is_mounted = |handler: &RouteFn| {
        let mut mounted = mounted.iter();
        mounted.any(|route| {
            route.function_name == handler.name && route.method == handler.route.method
        })
    };
    let test_only = route_fns.iter().filter(|handler| handler.test_only);
    let test_only = test_only.filter(|handler| !is_mounted(handler));
    let test_only = test_only.map(|handler| TestOnlyRoute {
        file_path: place.file_path.to_owned(),
        function_name: handler.name.clone(),
        method: handler.route.method.clone(),
    });
    metadata.test_only_routes.extend(test_only);
}

/// Pushes the handlers of `stored`, the entries of a walked file, that its text
/// does not show: one a macro writes (`handlers!(list, create);`), or one whose
/// `#[route]` goes by a name an import gives it (`use vespera::route as get;`).
/// This build compiles them, whatever gates the handlers beside them. A gate of
/// their file is theirs too.
///
/// One known to stand in an inline module is left out, as the walk leaves out
/// the others there, and so is one the file writes in the body of another
/// function (a test's own probe): no path leads to it.
pub(super) fn push_unwritten_routes(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    route_fns: &[RouteFn],
    stored: &[&StoredRouteInfo],
) {
    let written = unraw(route_fns.iter().map(|handler| &handler.name));
    let unwritten = stored.iter().copied().filter(|stored| {
        let at_the_top = stored.inline_module.as_deref().is_none_or(str::is_empty);
        let name = stored.fn_name.trim_start_matches("r#");
        at_the_top
            && !written.contains(name)
            && !crate::cron_impl::writes_nested_route(place.file, name)
    });
    let unwritten: Vec<&StoredRouteInfo> = unwritten.into_list();
    // Not asked for none: what tells their twins may take a parse of the file.
    if !unwritten.is_empty() && place.gates.is_empty() {
        twins::record_stored_test_only_routes(metadata, place, false, &unwritten);
        push_stored_routes(metadata, place, &unwritten);
    } else {
        let gated = unwritten.into_iter().map(|stored| CfgRoute {
            cfg: place.gates.to_vec(),
            path: build_route_path(place.base_path, stored.custom_path.as_deref()),
            method: stored.method.clone().unwrap_or_else(|| "get".to_owned()),
            module_path: place.module_path.to_owned(),
            function_name: stored.fn_name.clone(),
            file_path: place.file_path.to_owned(),
            deprecated: stored.deprecated,
        });
        metadata.cfg_routes.extend(gated);
    }
}

/// Pushes the handlers of a fast-path file that none of its entries, `stored`,
/// names.
///
/// One behind a `not(test)` gate is compiled out of the test build, so nothing
/// stored it, while `cargo build` documents it. (One that shares its name with
/// a stored entry is the twin case, `twins::production_twin_routes`, or a
/// feature-gated alternative, a documented gap.) One behind no gate is
/// compiled: `vespera!` itself stands above it in this file, so `#[route]` has
/// not run yet. In any other file such a handler was taken out by an attribute
/// macro, and a call of it would not compile.
pub(super) fn push_unstored_routes(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    stored: &[&StoredRouteInfo],
) {
    let facts = file_facts::of(place.file);
    let handlers = facts.iter().flat_map(|facts| &facts.route_fns);
    let stored = unraw(stored.iter().map(|stored| &stored.fn_name));
    let is_stored = |it: &&RouteFn| stored.contains(it.name.trim_start_matches("r#"));
    for handler in handlers.filter(|it| !is_stored(it)) {
        match Served::behind(&place.gates_of(handler)) {
            Served::OutsideTests => metadata.documented_twins.push(place.route(handler)),
            Served::Always if place.is_call_site => metadata.routes.push(place.route(handler)),
            Served::Always | Served::Gated => {}
        }
    }
}
