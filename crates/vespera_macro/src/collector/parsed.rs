//! Which route files the document cannot be written without a parse of.
//!
//! A parse of a route file is most of what a first build of a crate spends on
//! it, and an ordinary file needs none: `#[route]` stored the signature of each
//! of its handlers.

use std::collections::HashMap;

use crate::file_utils::normalize_path_key;
use crate::metadata::{RouteMetadata, TestOnlyRoute};
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache;

/// Whether the document reads the signature of one of `documented`, handlers of
/// the route file `file_path`, off the parse of that file.
///
/// It does unless exactly one of the `stored` entries has the handler's name and
/// the file as `file_path` spells it, and no test-only handler (`test_only`) has
/// that name too: such an entry gives way to the production twin the file
/// declares (`openapi_generator/paths.rs`, `build_storage_fn_sigs`). A handler
/// with neither is left out of the document without a word.
pub(super) fn signature_is_read_off<'a>(
    file_path: &str,
    documented: impl IntoIterator<Item = &'a RouteMetadata>,
    stored: &[&StoredRouteInfo],
    test_only: &[TestOnlyRoute],
) -> bool {
    let mut documented = documented.into_iter().peekable();
    if documented.peek().is_none() {
        return false;
    }
    let cwd = file_cache::current_dir();
    let own = normalize_path_key(file_path, &cwd);
    let mut entries: HashMap<&str, usize> = HashMap::with_capacity(stored.len());
    // The compiler spells a file one way for all of its handlers.
    let mut spelled = ("", false);
    for entry in stored {
        let path = entry.file_path.as_deref().unwrap_or_default();
        if spelled.0 != path {
            spelled = (path, normalize_path_key(path, &cwd) == own);
        }
        if spelled.1 {
            *entries.entry(&entry.fn_name).or_default() += 1;
        }
    }
    for route in test_only {
        entries.remove(route.function_name.as_str());
    }
    documented.any(|route| entries.get(route.function_name.as_str()) != Some(&1))
}
