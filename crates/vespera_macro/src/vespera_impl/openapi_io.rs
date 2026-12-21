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
    cache::{ChildSpecError, MergeSpecCache},
    path_utils::{find_target_dir, resolve_manifest_relative},
    schema_merge::SchemaMergeGuard,
    stamps::{fingerprint_holds, note_fallback, path_fingerprint, recordable_fingerprint},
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
#[cfg(test)]
#[derive(Debug)]
pub struct OpenApiWriteResult {
    pub spec_json: Option<String>,
    pub spec_pretty: Option<String>,
}

/// What a stale cache of this invocation recorded about the files a
/// regeneration writes: when the new spec hashes the same and a file still has
/// the fingerprint recorded for it, the file already holds that spec (the
/// trust model of a cache hit, `stamps`) and is neither compared nor
/// rewritten. A file whose fingerprint is unknown or changed is compared with
/// the new content by the write itself.
#[derive(Default)]
pub(super) struct PreviousOutputs<'a> {
    pub(super) pretty_hash: Option<u64>,
    pub(super) pretty_fingerprint: Option<u64>,
    pub(super) json_hash: Option<u64>,
    pub(super) json_fingerprint: Option<u64>,
    /// Key and fingerprint of the compile-time gzip bundle
    /// (`docs_gzip::write_docs_gzip`).
    pub(super) gzip_key: Option<u64>,
    pub(super) gzip_fingerprint: Option<u64>,
    /// Content hash of that bundle, carried over while it is intact.
    pub(super) gzip_hash: Option<u64>,
    pub(super) output_fingerprints: Option<&'a HashMap<String, u64>>,
}

impl<'a> PreviousOutputs<'a> {
    pub(super) fn of(cache: &'a super::cache::VesperaCache) -> Self {
        Self {
            pretty_hash: cache.spec_pretty_hash,
            pretty_fingerprint: cache.spec_pretty_fingerprint,
            json_hash: cache.spec_json_hash,
            json_fingerprint: cache.spec_json_fingerprint,
            gzip_key: cache.docs_gzip_key,
            gzip_fingerprint: cache.docs_gzip_fingerprint,
            gzip_hash: cache.docs_gzip_hash,
            output_fingerprints: Some(&cache.openapi_file_fingerprints),
        }
    }

    /// The fingerprint recorded for the sidecar at `path` of content `hash`,
    /// when it is still that file's fingerprint.
    pub(super) fn intact(
        path: &Path,
        hash: u64,
        previous: (Option<u64>, Option<u64>),
    ) -> Option<u64> {
        let (previous_hash, fingerprint) = previous;
        (previous_hash == Some(hash))
            .then_some(fingerprint)
            .flatten()
            .filter(|fingerprint| fingerprint_holds(path, Some(*fingerprint)))
    }
}

/// A generated document: the pretty text (written to every `openapi.json`)
/// with its content hash, and the document itself while the compact spec is
/// still to be serialized (see [`compact_spec`]), so the two texts never
/// coexist.
pub(super) struct GeneratedOpenApi {
    pub(super) pretty: Option<(String, u64)>,
    /// The recorded output fingerprints, when every output already held the
    /// pretty spec (nothing was compared or written).
    pub(super) intact_outputs: Option<HashMap<String, u64>>,
    pub(super) doc: Option<vespera_core::openapi::OpenApi>,
}

/// The compact spec for embedding (smaller binary, faster downstream
/// compilation).
pub(super) fn compact_spec(doc: &vespera_core::openapi::OpenApi) -> MacroResult<String> {
    super::profile::bump(super::profile::Counter::SpecSerialize);
    serde_json::to_string(doc).map_err(|e| err_call_site(format!("OpenAPI generation: failed to serialize document to JSON. Error: {e}. Check that all schema types are serializable.")))
}

pub(super) struct EmbeddedSpecWrite {
    pub(super) tokens: proc_macro2::TokenStream,
    pub(super) fingerprint: Option<u64>,
}

/// Whether `path` already holds exactly `content`.
///
/// A cheap `metadata().len()` pre-check skips the full read
/// whenever the byte length alone proves the content changed (the common
/// case when a regenerated spec differs) — only an exact length match
/// falls back to the full read + compare.  Missing or unreadable files
/// count as "changed", so the caller writes — exactly like the previous
/// `read_to_string(...).map_or(true, |e| e != content)` this replaces.
pub(super) fn content_unchanged(path: &Path, content: impl AsRef<[u8]>) -> bool {
    let content = content.as_ref();
    super::profile::bump(super::profile::Counter::FileCompare);
    std::fs::metadata(path).is_ok_and(|m| m.len() == content.len() as u64) && {
        super::profile::bump(super::profile::Counter::FileRead);
        std::fs::read(path).is_ok_and(|existing| existing == content)
    }
}

/// The metadata fingerprint a record may keep for the file at `path`, which
/// must hold exactly `content`: `None` (unknown, the content hash decides
/// later) unless the file is old enough to be trusted by its metadata
/// (`stamps::recordable_fingerprint`) and it still holds `content`.
///
/// The fingerprint is taken before the content is compared and re-checked
/// after, so a writer that replaced the file in between is never recorded as
/// the content read. The check order is cheap first: a file just written is
/// inside the racy window, so it is never read here.
pub(super) fn verified_fingerprint(path: &Path, content: &[u8]) -> Option<u64> {
    verified_fingerprint_between(path, content, || {})
}

/// [`verified_fingerprint`] with `between` run after the first stat and before
/// the re-check: the window a concurrent writer can change the file in (the
/// tests pass a writer; production passes nothing).
fn verified_fingerprint_between(
    path: &Path,
    content: &[u8],
    between: impl FnOnce(),
) -> Option<u64> {
    let before = path_fingerprint(path)?;
    between();
    if recordable_fingerprint(path)? != before {
        return None;
    }
    content_unchanged(path, content)
        .then(|| recordable_fingerprint(path))
        .flatten()
        .filter(|after| *after == before)
}

/// Atomically replace `path` with `content` (no-op when identical) and
/// return the metadata fingerprint a record may keep for it
/// ([`verified_fingerprint`]: unknown for a file just written, whose content
/// hash then decides until a later hit finds it old enough).
pub(super) fn write_if_changed(
    path: &Path,
    content: impl AsRef<[u8]>,
) -> std::io::Result<Option<u64>> {
    let content = content.as_ref();
    super::sidecar_write::write_atomic(path, content)?;
    Ok(verified_fingerprint(path, content))
}

/// [`write_if_changed`] of a content-addressed sidecar whose stem is pruned
/// right after (see `sidecar_write::write_atomic_in_stem`).
pub(super) fn write_sidecar_if_changed(
    path: &Path,
    content: impl AsRef<[u8]>,
) -> std::io::Result<Option<u64>> {
    let content = content.as_ref();
    super::sidecar_write::write_atomic_in_stem(path, content)?;
    Ok(verified_fingerprint(path, content))
}

/// Whether the router serves the spec at runtime (docs pages or `spec_url`),
/// which requires embedding the compact JSON.
fn serves_spec(input: &ProcessedVesperaInput) -> bool {
    input.docs_url.is_some() || input.redoc_url.is_some() || input.spec_url.is_some()
}

/// Generate `OpenAPI` JSON and write to files, returning both texts.
#[cfg(test)]
pub fn generate_and_write_openapi(
    input: &ProcessedVesperaInput,
    metadata: &CollectedMetadata,
    file_asts: HashMap<String, syn::File>,
    route_storage: &[StoredRouteInfo],
    merge_specs: &mut MergeSpecCache,
) -> MacroResult<OpenApiWriteResult> {
    let generated = generate_openapi(
        input,
        metadata,
        file_asts,
        route_storage,
        merge_specs,
        &PreviousOutputs::default(),
    )?;
    Ok(OpenApiWriteResult {
        spec_json: generated.doc.as_ref().map(compact_spec).transpose()?,
        spec_pretty: generated.pretty.map(|(pretty, _)| pretty),
    })
}

/// Generate the `OpenAPI` document and write the pretty spec to every
/// `openapi.json` output (skipped when `previous` proves them intact).
pub(super) fn generate_openapi(
    input: &ProcessedVesperaInput,
    metadata: &CollectedMetadata,
    file_asts: HashMap<String, syn::File>,
    route_storage: &[StoredRouteInfo],
    merge_specs: &mut MergeSpecCache,
    previous: &PreviousOutputs<'_>,
) -> MacroResult<GeneratedOpenApi> {
    // The document never describes `cfg(test)`-only routes / schemas: every
    // build (library, test harness, rust-analyzer) writes the same files.
    let documented = crate::collector::test_scope::documented_view(metadata);
    let metadata: &CollectedMetadata = &documented;
    if input.openapi_file_names.is_empty() && !serves_spec(input) {
        // No document, but a route naming an undeclared scheme (or scope) is
        // still a mistake: check it against the declared schemes plus those
        // the merged children publish, like the document path does.
        validate_security_without_doc(input, metadata, merge_specs)?;
        return Ok(GeneratedOpenApi {
            pretty: None,
            intact_outputs: None,
            doc: None,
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
                let child_spec = match merge_specs.take_child_spec(&spec_file) {
                    Ok(spec) => spec,
                    Err(ChildSpecError::Read(e)) => {
                        return Err(err_call_site(format!(
                            "OpenAPI merge: failed to read child spec for `{struct_name}` at '{}'. Error: {e}. Ensure the child crate containing `export_app!({struct_name})` is built before the parent app.",
                            spec_file.display()
                        )));
                    }
                    Err(ChildSpecError::Parse(e)) => {
                        return Err(err_call_site(format!(
                            "OpenAPI merge: failed to parse child spec for `{struct_name}` at '{}'. Error: {e}.",
                            spec_file.display()
                        )));
                    }
                };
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
    let (pretty, intact_outputs) =
        write_pretty_outputs(&input.openapi_file_names, &openapi_doc, previous)?;
    Ok(GeneratedOpenApi {
        pretty,
        intact_outputs,
        doc: serves_spec(input).then_some(openapi_doc),
    })
}

/// The pretty spec with its content hash, and the recorded fingerprints of the
/// outputs when they were all intact.
type PrettyOutputs = (Option<(String, u64)>, Option<HashMap<String, u64>>);

/// Serialise the pretty document (with its content hash) and write it to every
/// `openapi.json` output; `None` when no output is configured. Outputs that
/// `previous` proves already hold it are not touched: their recorded
/// fingerprints come back.
fn write_pretty_outputs(
    openapi_file_names: &[String],
    openapi_doc: &vespera_core::openapi::OpenApi,
    previous: &PreviousOutputs<'_>,
) -> MacroResult<PrettyOutputs> {
    if openapi_file_names.is_empty() {
        return Ok((None, None));
    }
    super::profile::bump(super::profile::Counter::SpecSerialize);
    let json_pretty = serde_json::to_string_pretty(openapi_doc).map_err(|e| err_call_site(format!("OpenAPI generation: failed to serialize document to JSON. Error: {e}. Check that all schema types are serializable.")))?;
    let hash = super::cache::hash_str(&json_pretty);
    if let Some(stored) = previous.output_fingerprints.filter(|stored| {
        previous.pretty_hash == Some(hash) && openapi_outputs_intact(openapi_file_names, stored)
    }) {
        return Ok((Some((json_pretty, hash)), Some(stored.clone())));
    }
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
    Ok((Some((json_pretty, hash)), None))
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
        if let Some(child) = merge_specs.child_spec(&spec_file) {
            let child = child.clone();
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
/// that compares it, so a concurrent writer's file is never recorded as ours;
/// none for an output modified within the racy window, `crate::trust`: a hit
/// compares that one by content until it has aged). An output just written is
/// racy, so it is recorded without being read ([`verified_fingerprint`]).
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
            verified_fingerprint(&path, pretty.as_bytes()).map(|fingerprint| (key, fingerprint))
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
            fingerprint_holds(&path, stored.get(&key).copied())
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

pub(super) fn vespera_dir() -> std::path::PathBuf {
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
            if !fingerprint_holds(&path, spec_pretty_fingerprint) {
                note_fallback();
                if super::cache::hash_str(&content) != expected_hash {
                    return None;
                }
            }
            Some(content)
        }
    };
    Some(SidecarSpecs {
        pretty,
        spec_tokens,
    })
}

/// Write the pretty-spec sidecar (write-if-differs; untouched when `previous`
/// proves it intact).  Best-effort like the cache itself: failures only cost a
/// future cache miss.
pub(super) fn write_pretty_sidecar(
    tag: &str,
    spec_pretty: Option<(&str, u64)>,
    previous: &PreviousOutputs<'_>,
) -> Option<u64> {
    let (pretty, hash) = spec_pretty?;
    let path = pretty_sidecar_path(tag, hash);
    let recorded = (previous.pretty_hash, previous.pretty_fingerprint);
    if let Some(fingerprint) = PreviousOutputs::intact(&path, hash, recorded) {
        return Some(fingerprint);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let fingerprint = write_sidecar_if_changed(&path, pretty).ok().flatten();
    super::sidecar_write::prune_superseded(&path, &pretty_stem(tag));
    fingerprint
}

/// Write compact spec JSON to target dir for `include_str!` embedding.
pub(super) fn write_spec_for_embedding(
    tag: &str,
    spec_json: Option<(String, u64)>,
    previous: &PreviousOutputs<'_>,
) -> syn::Result<Option<EmbeddedSpecWrite>> {
    let Some((json, hash)) = spec_json else {
        return Ok(None);
    };
    let spec_file = embed_spec_path(tag, hash);
    let recorded = (previous.json_hash, previous.json_fingerprint);
    if let Some(fingerprint) = PreviousOutputs::intact(&spec_file, hash, recorded) {
        return Ok(Some(EmbeddedSpecWrite {
            tokens: embed_tokens(&spec_file),
            fingerprint: Some(fingerprint),
        }));
    }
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
    let fingerprint = write_sidecar_if_changed(&spec_file, &json).map_err(|e| {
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

#[cfg(test)]
mod tests_fingerprint;
