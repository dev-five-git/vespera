//! Collector for routes and structs

use crate::gather::Gather as _;
use std::collections::HashMap;
use std::path::Path;

mod alias_names;
mod file_facts;
mod gates;
mod item_scan;
mod module_scope;
mod module_tree;
mod parsed;
mod path_scan;
pub mod test_scope;
mod twins;
mod unstored;
mod walked;

pub use alias_names::{AliasNames, alias_names};
pub use file_facts::{FileScope, may_name, route_file};
pub use item_scan::{
    Import, Leaf, Outlined, OutlinedItem, derive_names, document_hash, facet_text, job_file,
    leaves, names_modules, outline, placed, route_file as parse_route_file,
};
pub use parsed::one_signature;
pub use path_scan::{fingerprints_from_scan, scan_route_folder};
pub use unstored::{documented_off_file, unstored_handlers};

use crate::{
    error::{MacroResult, err_call_site},
    file_utils::{file_to_segments, normalize_display_path, normalize_path_key},
    metadata::{CollectedMetadata, RouteMetadata},
    route::{doc_summary_and_description, has_deprecated_attr},
    route_impl::StoredRouteInfo,
};

/// One route file, with what its place in the folder and in the module tree
/// gives its handlers.
#[derive(Clone, Copy)]
struct Place<'a> {
    file: &'a Path,
    /// `RouteMetadata::file_path`.
    file_path: &'a str,
    /// Its URL, as its path spells it (see [`build_route_path`]).
    base_path: &'a str,
    /// `RouteMetadata::module_path`.
    module_path: &'a str,
    /// The `#[cfg(..)]`s of its module declarations and its inner ones this
    /// build cannot count on (`module_scope::undecided_cfgs`).
    gates: &'a [String],
    /// Whether the running macro is written in it.
    is_call_site: bool,
}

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
/// Both collection paths (the `ROUTE_STORAGE` fast path and the slow path over
/// the text of the file) MUST produce byte-identical route paths for the same
/// route — a one-sided change would make the OpenAPI document depend on whether
/// the fast path happened to be active.  Keeping the join in exactly one place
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

/// Fast path: push the routes of the file at `place` straight from its
/// `ROUTE_STORAGE` entries. The caller's test-scope and inner-attribute
/// decisions read plain data kept once per content version (`file_facts`).
fn push_stored_routes(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    stored_routes: &[&StoredRouteInfo],
) {
    for stored in stored_routes {
        metadata.routes.push(RouteMetadata {
            // `#[route]` bare form defaults to GET — mirror the
            // slow path (`route::utils`), which resolves a
            // missing method to "get".  `unwrap_or_default()`
            // produced "" here, silently dropping such routes
            // from the OpenAPI doc when the fast path is active.
            method: stored.method.clone().unwrap_or_else(|| "get".to_string()),
            path: build_route_path(place.base_path, stored.custom_path.as_deref()),
            function_name: stored.fn_name.clone(),
            module_path: place.module_path.to_owned(),
            file_path: place.file_path.to_owned(),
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
            mcp: stored.mcp.clone(),
            // `#[route]` already resolved the description at expansion
            // time (explicit attribute OR doc comment — see
            // `process_route_attribute`), so `stored.description` is
            // authoritative.
            description: stored.description.clone(),
        });
    }
}

/// The `RouteMetadata` of one route read from its parsed fn (a handler of the
/// file's facts, and a production twin, see `twins`).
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
        mcp: route_info.mcp,
        description,
    }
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
/// The routes of a file with `route_storage` entries come straight from them,
/// those of any other file from its text (`file_facts`); what they need of the
/// test scopes is read off the same facts.
/// Default values for `serde(default = "fn")` are already extracted by
/// `#[derive(Schema)]` into `SCHEMA_STORAGE.field_defaults`.
///
/// Returns the metadata AND the parsed ASTs of the files whose handlers the
/// document cannot describe by stored signatures alone
/// (`parsed::signature_is_read_off`): none, for the ordinary crate. The map is
/// the `file_cache` argument of `openapi_generator` (fed by
/// `vespera_impl::openapi_io`) and of
/// `parser::validate_schema_backed_extractors_with_cache`.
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
pub fn collect_metadata_from_files<'a>(
    files: impl IntoIterator<Item = &'a Path>,
    folder_path: &Path,
    folder_name: &str,
    route_storage: &[StoredRouteInfo],
) -> MacroResult<(CollectedMetadata, HashMap<String, syn::File>)> {
    let mut metadata = CollectedMetadata::new();

    // Borrows the caller's path source (slice or pre-scanned `(path, mtime)`
    // pairs) by `&Path`, so neither `vespera!` (cache miss) nor
    // `collect_metadata` needs to clone the path list.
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
    let call_site = crate::schema_macro::crate_layout::call_site_file();
    let call_site = call_site.map(|file| route_file_key(&file, &cwd));

    // The `mod` chain of every route file of the folder, read off the module
    // tree once (`#[path]` modules of any directory included).
    let files: Vec<&Path> = files.into_iter().into_list();
    let modules = module_tree::ModuleTable::shared(folder_path, &files);
    let folder_module = modules
        .folder_module()
        .unwrap_or_else(|| crate::router_codegen::route_dir_module_path(folder_name));
    let mut test_scope = test_scope::TestScope::current();
    for file in files {
        if file.extension().is_none_or(|e| e != "rs") {
            continue;
        }

        let file_path = normalize_display_path(file);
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
        let module_path = folder_module
            .into_iter()
            .chain(declared.iter().map(String::as_str))
            .filter(|segment| !segment.is_empty())
            .into_list()
            .join("::");

        let base_path = format!("/{}", segments.join("/"));

        // The file's module declaration chain and inner `#![cfg(..)]`s.
        let gates = module_scope::undecided_cfgs(
            [modules.cfg_predicates(&segments), inner_cfgs(file)].concat(),
        );
        let place = Place {
            file,
            file_path: &file_path,
            base_path: &base_path,
            module_path: &module_path,
            gates: &gates,
            is_call_site: call_site.as_deref() == Some(file_key.as_str()),
        };
        let stored = storage_by_file.get(&file_key);
        let stored = stored.map_or(&[][..], Vec::as_slice);
        if let Some(file_ast) = collect_file(&mut metadata, place, stored, &mut test_scope)? {
            file_asts.insert(file_path, file_ast);
        }
    }

    Ok((metadata, file_asts))
}

/// Adds the routes of the file at `place`, whose `#[route]` entries are `stored`,
/// to `metadata`. Gives the parse of the file when the document needs it.
fn collect_file(
    metadata: &mut CollectedMetadata,
    place: Place<'_>,
    stored: &[&StoredRouteInfo],
    test_scope: &mut test_scope::TestScope,
) -> MacroResult<Option<syn::File>> {
    let Place { file, gates, .. } = place;
    let routes = metadata.routes.len();
    let twins = metadata.documented_twins.len();
    let test_only = metadata.test_only_routes.len();
    // A production-gated file goes by its text whatever is stored of it, see
    // `production_gated_route_file`.
    let walked = stored.is_empty() || gates::production_gated_route_file(file, gates, test_scope);
    if walked {
        let facts = file_facts::of(file);
        let facts = facts.as_deref();
        let inline = facts.and_then(|facts| facts.routes.as_ref());
        // A gated file `#[route]` never registered is compiled out, or expanded
        // after `vespera!`. rustc never reads a compiled-out file, so an
        // unparsable one contributes nothing.
        //
        // Only the top-level handlers of a gated file are recorded. An inline
        // `mod { .. }` handler is skipped WITHOUT the inline-module rejection
        // that an ungated file gets: the gate may compile the whole file out,
        // and an error would fire for a build that never reads it. Pinned by
        // `tests_inline_cfg`; see the inline-module rule in `module_scope`.
        if gates.is_empty() {
            let inline = inline.ok_or_else(|| err_call_site(unloadable_route_file(file)))?;
            if let Some(found) = inline.ungated() {
                return Err(err_call_site(module_scope::inline_mod_route_error(
                    file, found,
                )));
            }
        }
        let route_fns = facts.map_or(&[][..], |facts| facts.route_fns.as_slice());
        walked::push_walked_routes(metadata, place, route_fns);
        walked::push_unwritten_routes(metadata, place, route_fns, stored);
        unstored::leave_out_test_only(metadata, (routes, twins), file, test_scope);
    } else {
        reject_stored_inline_module(file, stored, !gates.is_empty())?;
        let file_test_only = test_scope.file_test_only(file) || inner_test_only(file);
        twins::record_stored_test_only_routes(metadata, place, file_test_only, stored);
        push_stored_routes(metadata, place, stored);
        if !file_test_only {
            walked::push_unstored_routes(metadata, place, stored);
        }
    }

    let test_only = &metadata.test_only_routes[test_only..];
    let documented = metadata.routes[routes..]
        .iter()
        .filter(|route| !test_only.iter().any(|test_only| test_only.is(route)))
        .chain(&metadata.documented_twins[twins..]);
    if !parsed::signature_is_read_off(place, documented, stored, test_only) {
        return Ok(None);
    }
    let file_ast = route_file(file);
    if file_ast.is_none() && walked && gates.is_empty() {
        return Err(err_call_site(unloadable_route_file(file)));
    }
    Ok(file_ast)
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
mod tests_parsed;
#[cfg(test)]
mod tests_read_errors;
#[cfg(test)]
mod tests_storage_key;
#[cfg(test)]
mod tests_twins;
#[cfg(test)]
mod tests_walked;

#[cfg(test)]
mod tests_harness_mount;
