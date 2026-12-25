//! The part of the route-cache key that covers what `#[route]` stored.

use std::hash::{Hash, Hasher};

use crate::route_impl::StoredRouteInfo;

use super::stable_hash::StableHasher;

/// Fold everything `#[route]` stored for this crate into `schema_hash`.
///
/// The router and the document are made from the stored entries, and the route
/// files' own text does not decide those: `#[route]` expands return-type aliases
/// (`-> ApiResult<User>`) through definitions that may live OUTSIDE the route
/// folder (e.g. `src/error.rs`), and an attribute may be chosen by a `--cfg`
/// (`#[cfg_attr(staging, route(get, path = "/s"))]`) or written by another
/// attribute macro.
pub(super) fn with_route_hash(schema_hash: u64, route_storage: &[StoredRouteInfo]) -> u64 {
    let routes = route_storage
        .iter()
        .fold(0, |sum: u64, route| sum.wrapping_add(route_hash(route)));
    let mut hasher = StableHasher::new();
    (schema_hash, routes).hash(&mut hasher);
    hasher.finish()
}

/// Hash of every field of one stored entry. They are named one by one, so a new
/// one does not compile until it is hashed here.
fn route_hash(route: &StoredRouteInfo) -> u64 {
    let StoredRouteInfo {
        fn_name,
        method,
        custom_path,
        success_status,
        error_status,
        typed_responses,
        tags,
        security,
        headers,
        operation_id,
        summary,
        request_example,
        response_example,
        deprecated,
        mcp,
        description,
        file_path,
        fn_sig_str,
        inline_module,
        own_test_only,
        // The compiler counts the calls anew in every build.
        macro_call: _,
    } = route;
    let mut hasher = StableHasher::new();
    (file_path, fn_name, fn_sig_str, inline_module, own_test_only).hash(&mut hasher);
    (method, custom_path, success_status, error_status, tags).hash(&mut hasher);
    (
        typed_responses,
        operation_id,
        summary,
        description,
        deprecated,
        mcp,
    )
        .hash(&mut hasher);
    security.hash(&mut hasher);
    for header in headers {
        (&header.name, header.required, &header.description).hash(&mut hasher);
    }
    for example in [request_example, response_example] {
        example.as_ref().map(ToString::to_string).hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
