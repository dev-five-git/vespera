use std::{collections::HashMap, path::Path};

use crate::{
    error::{MacroResult, err_call_site},
    metadata::CollectedMetadata,
    openapi_generator::{
        OpenApiSecurity, find_duplicate_operation_id, try_generate_openapi_doc_with_metadata,
        validate_operation_security, validate_security_references,
    },
    route_impl::StoredRouteInfo,
    router_codegen::ProcessedVesperaInput,
};
use proc_macro2::Span;
use syn::spanned::Spanned;

use super::{
    cache::{MergeSpecCache, MergeSpecRead, path_fingerprint},
    path_utils::{find_target_dir, resolve_manifest_relative},
    schema_merge::SchemaMergeGuard,
};

pub(super) fn display_merge_path(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// OpenAPI write result consumed by router/doc codegen and incremental cache sidecars.
///
/// The docs/redoc URLs are intentionally **not** carried here: the sole
/// consumer (`vespera_impl::orchestrator`) reads them straight off
/// `ProcessedVesperaInput`, so mirroring them would be dead weight.
#[derive(Debug)]
pub struct OpenApiWriteResult {
    pub spec_json: Option<String>,
    pub spec_pretty: Option<String>,
}

pub(super) struct EmbeddedSpecWrite {
    pub(super) tokens: proc_macro2::TokenStream,
    pub(super) fingerprint: Option<u64>,
}

/// Whether `path` already holds exactly `content`.
///
/// A cheap `metadata().len()` pre-check skips the full `read_to_string`
/// whenever the byte length alone proves the content changed (the common
/// case when a regenerated spec differs) — only an exact length match
/// falls back to the full read + compare.  Missing or unreadable files
/// count as "changed", so the caller writes — exactly like the previous
/// `read_to_string(...).map_or(true, |e| e != content)` this replaces.
pub(super) fn content_unchanged(path: &Path, content: &str) -> bool {
    super::profile::bump(super::profile::Counter::FileCompare);
    std::fs::metadata(path).is_ok_and(|m| m.len() == content.len() as u64) && {
        super::profile::bump(super::profile::Counter::FileRead);
        std::fs::read_to_string(path).is_ok_and(|existing| existing == content)
    }
}

/// Atomically replace `path` with `content` (no-op when identical) and
/// return its metadata fingerprint.
pub(super) fn write_if_changed(path: &Path, content: &str) -> std::io::Result<Option<u64>> {
    super::sidecar_write::write_atomic(path, content)?;
    Ok(path_fingerprint(path))
}

/// Whether the router serves the spec at runtime (docs pages or `spec_url`),
/// which requires embedding the compact JSON.
fn serves_spec(input: &ProcessedVesperaInput) -> bool {
    input.docs_url.is_some() || input.redoc_url.is_some() || input.spec_url.is_some()
}

/// Generate `OpenAPI` JSON and write to files, returning docs info
pub fn generate_and_write_openapi(
    input: &ProcessedVesperaInput,
    metadata: &CollectedMetadata,
    file_asts: HashMap<String, syn::File>,
    route_storage: &[StoredRouteInfo],
    merge_specs: &mut MergeSpecCache,
) -> MacroResult<OpenApiWriteResult> {
    // The document never describes `cfg(test)`-only routes / schemas: every
    // build (library, test harness, rust-analyzer) writes the same files.
    let documented = crate::collector::test_scope::documented_view(metadata);
    let metadata: &CollectedMetadata = &documented;
    if input.openapi_file_names.is_empty() && !serves_spec(input) {
        // No document, but a route naming an undeclared scheme (or scope) is
        // still a mistake: check it against the declared schemes plus those
        // the merged children publish, like the document path does.
        validate_security_without_doc(input, metadata, merge_specs)?;
        return Ok(OpenApiWriteResult {
            spec_json: None,
            spec_pretty: None,
        });
    }

    let mut openapi_doc = try_generate_openapi_doc_with_metadata(
        input.title.clone(),
        input.version.clone(),
        input.servers.clone(),
        Some(OpenApiSecurity {
            security_schemes: input.security_schemes.clone(),
            security: input.security.clone(),
            tag_descriptions: input.tag_descriptions.clone(),
        }),
        metadata,
        Some(file_asts),
        route_storage,
    )?;
    input.info.apply(&mut openapi_doc.info);
    if openapi_doc.info.description.is_none() {
        openapi_doc.info.description = super::path_utils::package_description();
    }

    // Merge specs from child apps at compile time. This is the one point where
    // the parent and every exported child definition are all available, so
    // schema-name conflicts are checked here before OpenApi's first-wins merge
    // can discard a later definition.
    if !input.merge.is_empty() {
        let mut schema_guard = SchemaMergeGuard::new(&openapi_doc)?;
        for merge_path in &input.merge {
            // Extract the struct name (last segment, e.g., "ThirdApp" from "third::ThirdApp")
            if let Some((struct_name, spec_file)) = merge_specs.spec_file_for(merge_path) {
                let spec_content = match merge_specs.read(&spec_file) {
                    MergeSpecRead::Present(content) => content,
                    MergeSpecRead::Error(e) => {
                        return Err(err_call_site(format!(
                            "OpenAPI merge: failed to read child spec for `{struct_name}` at '{}'. Error: {e}. Ensure the child crate containing `export_app!({struct_name})` is built before the parent app.",
                            spec_file.display()
                        )));
                    }
                };
                super::profile::bump(super::profile::Counter::MergeParse);
                let child_spec = serde_json::from_str::<vespera_core::openapi::OpenApi>(spec_content).map_err(|e| err_call_site(format!("OpenAPI merge: failed to parse child spec for `{struct_name}` at '{}'. Error: {e}.", spec_file.display())))?;
                let child_origin = format!("merged app `{}`", display_merge_path(merge_path));
                schema_guard.check_child(&child_spec, &child_origin, merge_path.span())?;
                openapi_doc.merge(child_spec);
                // The parent's own operationIds are already unique; any clash
                // now was introduced by this child.
                if let Some((operation_id, first, second)) =
                    find_duplicate_operation_id(&openapi_doc.paths)
                {
                    return Err(syn::Error::new(
                        merge_path.span(),
                        format!(
                            "OpenAPI merge: {child_origin} introduces duplicate operationId \
                             `{operation_id}` (used by both `{first}` and `{second}`) — \
                             operationIds must be unique; rename one with \
                             `#[vespera::route(..., operation_id = \"...\")]`"
                        ),
                    ));
                }
            } else {
                // The runtime docs merge the child unconditionally, so a merge
                // the file cannot resolve must not be dropped from it silently.
                return Err(syn::Error::new(
                    merge_path.span(),
                    format!(
                        "OpenAPI merge: `{}` cannot be located because CARGO_MANIFEST_DIR is \
                         not set, so its exported OpenAPI document cannot be found",
                        display_merge_path(merge_path)
                    ),
                ));
            }
        }
    }

    // Security-scheme references are validated only AFTER the child specs are
    // merged: a parent route may legitimately reference a scheme that only a
    // merged child declares.  Enforced only when this app declares
    // `security_schemes` itself (same opt-in as before).
    if input.security_schemes.is_some() {
        let empty = std::collections::BTreeMap::new();
        let merged_schemes = openapi_doc
            .components
            .as_ref()
            .and_then(|components| components.security_schemes.as_ref())
            .unwrap_or(&empty);
        validate_security_references(metadata, merged_schemes, input.security.as_deref())?;
        // A merged child's own operations (round-40 M5-01) are in the paths too.
        validate_operation_security(&openapi_doc.paths, merged_schemes)?;
    }

    // NOTE on F-01: an earlier audit suggested serialising the
    // `OpenApi` document once into `serde_json::Value` and emitting
    // pretty + compact from the cached `Value`.  We deliberately do
    // **not** do that here.  Going through `Value` re-orders every
    // object's keys alphabetically (because the default
    // `serde_json::Map` is `BTreeMap`-backed), which silently changes
    // the field order in every user-visible `openapi.json` file.  The
    // marginal build-time saving is not worth churning the output of a
    // file users diff in CI.  Keep two direct serialisations.
    //
    // Pretty-print for user-visible files.
    let spec_pretty = write_pretty_outputs(&input.openapi_file_names, &openapi_doc)?;

    // Compact JSON for embedding (smaller binary, faster downstream compilation).
    let spec_json = if serves_spec(input) {
        super::profile::bump(super::profile::Counter::SpecSerialize);
        Some(serde_json::to_string(&openapi_doc).map_err(|e| err_call_site(format!("OpenAPI generation: failed to serialize document to JSON. Error: {e}. Check that all schema types are serializable.")))?)
    } else {
        None
    };

    Ok(OpenApiWriteResult {
        spec_json,
        spec_pretty,
    })
}

/// Serialise the pretty document and write it to every `openapi.json` output;
/// `None` when no output is configured.
fn write_pretty_outputs(
    openapi_file_names: &[String],
    openapi_doc: &vespera_core::openapi::OpenApi,
) -> MacroResult<Option<String>> {
    if openapi_file_names.is_empty() {
        return Ok(None);
    }
    super::profile::bump(super::profile::Counter::SpecSerialize);
    let json_pretty = serde_json::to_string_pretty(openapi_doc).map_err(|e| err_call_site(format!("OpenAPI generation: failed to serialize document to JSON. Error: {e}. Check that all schema types are serializable.")))?;
    for openapi_file_name in openapi_file_names {
        let file_path = &resolve_manifest_relative(openapi_file_name);
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| err_call_site(format!("OpenAPI output: failed to create directory '{}'. Error: {}. Ensure the path is valid and writable.", parent.display(), e)))?;
        }
        // Atomic (temp file + rename, skipped when unchanged): the lib,
        // test, bin and IDE builds write the same file concurrently, and
        // `include_str!` / a CI diff must never read a torn one.
        super::sidecar_write::write_atomic(file_path, &json_pretty).map_err(|e| err_call_site(format!("OpenAPI output: failed to write file '{openapi_file_name}'. Error: {e}. Ensure the file path is writable.")))?;
    }
    Ok(Some(json_pretty))
}

/// [`validate_security_references`] for an expansion that generates no
/// document: the app's own `security_schemes` plus every scheme a merged
/// child's exported spec declares (an unreadable child contributes none).
/// Opt-in like the document path: only when the app declares schemes.
fn validate_security_without_doc(
    input: &ProcessedVesperaInput,
    metadata: &CollectedMetadata,
    merge_specs: &mut MergeSpecCache,
) -> MacroResult<()> {
    let Some(own) = &input.security_schemes else {
        return Ok(());
    };
    let mut schemes = own.clone();
    // Each usable child's paths: their operations are checked against the
    // final schemes below, once every child has contributed its own (M5-01).
    let mut child_paths = Vec::new();
    for merge_path in &input.merge {
        let Some((_, spec_file)) = merge_specs.spec_file_for(merge_path) else {
            continue;
        };
        if let MergeSpecRead::Present(content) = merge_specs.read(&spec_file)
            && let Ok(child) = serde_json::from_str::<vespera_core::openapi::OpenApi>(content)
        {
            let child_schemes = child
                .components
                .and_then(|components| components.security_schemes)
                .unwrap_or_default();
            for (name, scheme) in child_schemes {
                schemes.entry(name).or_insert(scheme);
            }
            child_paths.push(child.paths);
        }
    }
    validate_security_references(metadata, &schemes, input.security.as_deref())?;
    for paths in &child_paths {
        validate_operation_security(paths, &schemes)?;
    }
    Ok(())
}

/// The key of an `openapi.json` output in `VesperaCache::openapi_file_fingerprints`.
fn output_key(openapi_file_name: &str) -> (std::path::PathBuf, String) {
    let path = resolve_manifest_relative(openapi_file_name);
    let key = path.to_string_lossy().into_owned();
    (path, key)
}

/// The metadata fingerprint of every `openapi.json` output that holds exactly
/// `pretty` right after a full generation wrote it (unchanged across the read
/// that compares it, so a concurrent writer's file is never recorded as ours).
pub(super) fn openapi_output_fingerprints(
    openapi_file_names: &[String],
    pretty: Option<&str>,
) -> HashMap<String, u64> {
    let Some(pretty) = pretty else {
        return HashMap::new();
    };
    openapi_file_names
        .iter()
        .filter_map(|name| {
            let (path, key) = output_key(name);
            let before = path_fingerprint(&path)?;
            (content_unchanged(&path, pretty) && path_fingerprint(&path) == Some(before))
                .then_some((key, before))
        })
        .collect()
}

/// Whether every `openapi.json` output still has the metadata fingerprint
/// `stored` recorded for it: then each still holds the cached pretty spec and a
/// warm hit need not read it (nor the pretty sidecar it would be restored from).
/// A deleted or edited output (or one without a recorded fingerprint) is not
/// intact, so the sidecar is read and the output rewritten as before.
pub(super) fn openapi_outputs_intact(
    openapi_file_names: &[String],
    stored: &HashMap<String, u64>,
) -> bool {
    !openapi_file_names.is_empty()
        && openapi_file_names.iter().all(|name| {
            let (path, key) = output_key(name);
            stored
                .get(&key)
                .is_some_and(|fingerprint| path_fingerprint(&path) == Some(*fingerprint))
        })
}

/// Write cached OpenAPI spec to output files if they are stale or missing.
pub fn ensure_openapi_files_from_cache(
    openapi_file_names: &[String],
    spec_pretty: Option<&str>,
) -> syn::Result<()> {
    let Some(pretty) = spec_pretty else {
        return Ok(());
    };
    for openapi_file_name in openapi_file_names {
        let file_path = &resolve_manifest_relative(openapi_file_name);
        let should_write = !content_unchanged(file_path, pretty);
        if should_write {
            if let Some(parent) = file_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    syn::Error::new(
                        Span::call_site(),
                        format!(
                            "OpenAPI output: failed to create directory '{}': {}",
                            parent.display(),
                            e
                        ),
                    )
                })?;
            }
            super::sidecar_write::write_atomic(file_path, pretty).map_err(|e| {
                syn::Error::new(
                    Span::call_site(),
                    format!("OpenAPI output: failed to write file '{openapi_file_name}': {e}"),
                )
            })?;
        }
    }
    Ok(())
}

/// Path of the compact-spec embed sidecar (`include_str!` target).
///
/// The file name is **namespaced per invocation** (`tag` =
/// `super::invocation::invocation_tag`: crate name + settings hash): two
/// workspace members both using `vespera!` compile in parallel under the
/// same shared `target/vespera/` directory, and one crate may hold several
/// `vespera!` calls with different settings — with a shared file name, one
/// invocation's `include_str!` could read the spec another just wrote.
/// It is also **content-addressed** (`hash` = the spec's content hash): the
/// lib / bin / test targets of one package expand the same invocation in
/// parallel and may generate different specs (see `sidecar_write`).
pub(super) fn embed_spec_path(tag: &str, hash: u64) -> std::path::PathBuf {
    super::sidecar_write::content_addressed(&vespera_dir(), &embed_stem(tag), hash)
}

fn embed_stem(tag: &str) -> String {
    format!("vespera_spec-{tag}")
}

/// Path of the pretty-spec sidecar (warm-rebuild source for
/// `openapi.json` recovery — see `ensure_openapi_files_from_cache`),
/// content-addressed like [`embed_spec_path`].
pub(super) fn pretty_sidecar_path(tag: &str, hash: u64) -> std::path::PathBuf {
    super::sidecar_write::content_addressed(&vespera_dir(), &pretty_stem(tag), hash)
}

fn pretty_stem(tag: &str) -> String {
    format!("openapi_pretty-{tag}")
}

fn vespera_dir() -> std::path::PathBuf {
    let manifest_dir = crate::env_access::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    find_target_dir(Path::new(&manifest_dir)).join("vespera")
}

/// Build the `include_str!` tokens pointing at the embed sidecar.
fn embed_tokens(spec_file: &Path) -> proc_macro2::TokenStream {
    let path_str = crate::file_utils::path_to_include_str_literal(spec_file);
    quote::quote! { include_str!(#path_str) }
}

/// Hash-validated sidecar specs loaded on a warm cache hit.
pub(super) struct SidecarSpecs {
    /// Pretty spec content (for `openapi.json` recovery); `None` when
    /// no openapi file is configured.
    pub(super) pretty: Option<String>,
    /// `include_str!` tokens for the embed sidecar; `None` when docs
    /// are disabled.
    pub(super) spec_tokens: Option<proc_macro2::TokenStream>,
}

/// Load and hash-validate the sidecar spec files on a warm cache hit.
///
/// Returns `None` when any expected sidecar is missing, or when its stored
/// metadata fingerprint no longer matches and its content does not hash to
/// the expected value — the caller must then treat the cache as a miss (a
/// full regeneration rewrites both sidecars, so corruption self-heals on the
/// next build). A stored fingerprint that still matches accepts the file
/// without hashing it: the metadata shortcut of `cache::sidecar_matches`, so
/// content swapped behind an unchanged size and mtime is not detected here.
#[cfg(test)]
pub(super) fn load_validated_sidecar_specs(
    tag: &str,
    spec_json_hash: Option<u64>,
    spec_pretty_hash: Option<u64>,
    spec_json_fingerprint: Option<u64>,
    spec_pretty_fingerprint: Option<u64>,
) -> Option<SidecarSpecs> {
    load_validated_sidecar_specs_for(
        tag,
        spec_json_hash,
        spec_pretty_hash,
        spec_json_fingerprint,
        spec_pretty_fingerprint,
        false,
    )
}

/// `load_validated_sidecar_specs` (the test-only shorthand with
/// `outputs_intact` false), told whether every `openapi.json` output still
/// holds the pretty spec ([`openapi_outputs_intact`]): the pretty sidecar is
/// then not read (`pretty` is `None`, so nothing is rewritten).
pub(super) fn load_validated_sidecar_specs_for(
    tag: &str,
    spec_json_hash: Option<u64>,
    spec_pretty_hash: Option<u64>,
    spec_json_fingerprint: Option<u64>,
    spec_pretty_fingerprint: Option<u64>,
    outputs_intact: bool,
) -> Option<SidecarSpecs> {
    let spec_pretty_hash = spec_pretty_hash.filter(|_| !outputs_intact);
    // A missing stored fingerprint (mtime unavailable when it was written)
    // is "unknown": the content hash decides, as `path_fingerprint` documents.
    let spec_tokens = match spec_json_hash {
        None => None,
        Some(expected_hash) => {
            let path = embed_spec_path(tag, expected_hash);
            if !super::cache::sidecar_matches(&path, Some(expected_hash), spec_json_fingerprint) {
                return None;
            }
            Some(embed_tokens(&path))
        }
    };
    let pretty = match spec_pretty_hash {
        None => None,
        Some(expected_hash) => {
            let path = pretty_sidecar_path(tag, expected_hash);
            super::profile::bump(super::profile::Counter::FileRead);
            let content = std::fs::read_to_string(&path).ok()?;
            let fingerprint_matches = spec_pretty_fingerprint.is_some_and(|fingerprint| {
                super::cache::path_fingerprint(&path) == Some(fingerprint)
            });
            if !fingerprint_matches && super::cache::hash_str(&content) != expected_hash {
                return None;
            }
            Some(content)
        }
    };
    Some(SidecarSpecs {
        pretty,
        spec_tokens,
    })
}

/// Write the pretty-spec sidecar (write-if-differs).  Best-effort like
/// the cache itself: failures only cost a future cache miss.
pub(super) fn write_pretty_sidecar(tag: &str, spec_pretty: Option<&str>) -> Option<u64> {
    let pretty = spec_pretty?;
    let path = pretty_sidecar_path(tag, super::cache::hash_str(pretty));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let fingerprint = write_if_changed(&path, pretty).ok().flatten();
    super::sidecar_write::prune_superseded(&path, &pretty_stem(tag));
    fingerprint
}

/// Write compact spec JSON to target dir for `include_str!` embedding.
pub(super) fn write_spec_for_embedding(
    tag: &str,
    spec_json: Option<String>,
) -> syn::Result<Option<EmbeddedSpecWrite>> {
    let Some(json) = spec_json else {
        return Ok(None);
    };
    let spec_file = embed_spec_path(tag, super::cache::hash_str(&json));
    if let Some(parent) = spec_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            syn::Error::new(
                Span::call_site(),
                format!(
                    "vespera! macro: failed to create directory '{}': {}",
                    parent.display(),
                    e
                ),
            )
        })?;
    }
    let fingerprint = write_if_changed(&spec_file, &json).map_err(|e| {
        syn::Error::new(
            Span::call_site(),
            format!(
                "vespera! macro: failed to write spec file '{}': {}",
                spec_file.display(),
                e
            ),
        )
    })?;
    super::sidecar_write::prune_superseded(&spec_file, &embed_stem(tag));
    Ok(Some(EmbeddedSpecWrite {
        tokens: embed_tokens(&spec_file),
        fingerprint,
    }))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_info;

#[cfg(test)]
mod tests_security;
