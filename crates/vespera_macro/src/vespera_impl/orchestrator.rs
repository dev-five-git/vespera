use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use proc_macro2::Span;
use quote::quote;

use crate::{
    metadata::{CollectedMetadata, StructMetadata},
    route_impl::StoredRouteInfo,
    router_codegen::{
        EmbeddedDocs, ProcessedVesperaInput, apply_export_prefix, generate_router_code,
        namespace_export_schemas, schema_namespace_from_prefix,
    },
};

use super::{
    cache::{
        CACHE_FORMAT, CacheKey, MergeSpecCache, VesperaCache, compute_config_hash_with_merge_cache,
        compute_export_config_hash, compute_macro_dev_fingerprint, get_cache_path,
        get_export_cache_path, hash_str, macro_dev_content_hash, read_cache_for, read_fresh_cache,
        sidecar_matches, storage_hash, write_cache,
    },
    cron_discovery::discover_cron_jobs,
    docs_gzip::{DocsGzip, bundle_path, load_docs_gzip, write_docs_gzip},
    invocation::invocation_tag,
    merge_conflicts::{check_merge_route_conflicts, doc_routes},
    merge_lookup::{current_export_crate, export_key, export_spec_path, merged_export_checks},
    openapi_io::{
        PreviousOutputs, compact_spec, embed_spec_path, ensure_openapi_files_from_cache,
        generate_openapi, load_validated_sidecar_specs_for, openapi_output_fingerprints,
        openapi_outputs_intact, pretty_sidecar_path, write_pretty_sidecar,
        write_spec_for_embedding,
    },
    path_utils::{find_folder_path, find_target_dir},
    route_merge::merge_route_storage_data,
    sidecar_write::{content_addressed, prune_superseded},
    stamps::{
        file_stamps, fingerprint_holds, note_fallback, recordable_fingerprint, take_fallbacks,
    },
    storage_verdicts::storage_verdicts,
};

/// The header a `vespera!` hit re-records once it had to verify a file by its
/// content (`stamps`): every file the hit verified, by fingerprint or by
/// content, with the fingerprint that can be trusted now, so the next hit
/// reads none of them. `pretty` is the pretty spec when the hit read its
/// sidecar and restored the outputs from it (they are left as recorded
/// otherwise: nothing compared them).
fn restamped_header(
    header: &VesperaCache,
    scanned: &HashMap<String, u64>,
    tag: &str,
    processed: &ProcessedVesperaInput,
    pretty: Option<&str>,
) -> VesperaCache {
    let mut restamped = header.restamped(scanned);
    if let Some(hash) = header.spec_json_hash {
        restamped.spec_json_fingerprint = recordable_fingerprint(&embed_spec_path(tag, hash));
        if let (Some(docs), Some(_)) = (DocsGzip::of(processed), header.docs_gzip_key) {
            restamped.docs_gzip_fingerprint =
                recordable_fingerprint(&bundle_path(tag, docs.key(hash)));
        }
    }
    if let (Some(pretty), Some(hash)) = (pretty, header.spec_pretty_hash) {
        restamped.spec_pretty_fingerprint = recordable_fingerprint(&pretty_sidecar_path(tag, hash));
        restamped.openapi_file_fingerprints =
            openapi_output_fingerprints(&processed.openapi_file_names, Some(pretty));
    }
    restamped
}

/// Fold the macro-invocation-local schema/route storage into a freshly
/// obtained (cached or scanned) `metadata`, then reject duplicate schema
/// names.
///
/// The same three steps run on both the cache-hit and cache-miss branch of
/// both `vespera!` and `export_app!`; `macro_label` is the only difference
/// (`"vespera!"` vs `"export_app!"`), and it only reaches the error string.
fn finalize_metadata(
    metadata: &mut CollectedMetadata,
    schema_storage: &HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    macro_label: &str,
) -> syn::Result<()> {
    // Key order, not `HashMap` iteration order: every lookup built from
    // `metadata.structs` (first-wins aliases, duplicate reporting) must not
    // depend on the hasher's per-process seed.
    let mut keys: Vec<&String> = schema_storage.keys().collect();
    keys.sort_unstable();
    metadata
        .structs
        .extend(keys.into_iter().map(|key| schema_storage[key].clone()));
    merge_route_storage_data(metadata, route_storage);
    crate::openapi_generator::check_duplicate_routes(metadata)
        .and_then(|()| metadata.check_duplicate_schema_names())
        .map_err(|msg| syn::Error::new(Span::call_site(), format!("{macro_label} macro: {msg}")))
}

/// Process vespera macro - extracted for testability
#[allow(clippy::too_many_lines)]
pub fn process_vespera_macro(
    processed: &ProcessedVesperaInput,
    schema_storage: &HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_span: Span,
) -> syn::Result<proc_macro2::TokenStream> {
    // Drop rust-analyzer leftovers of renamed / deleted handlers (see
    // `macro_storage::retain_declared`).
    super::profile::start();
    let _ = take_fallbacks();
    let route_storage = crate::macro_storage::retain_declared(route_storage);
    let route_storage: &[StoredRouteInfo] = &route_storage;
    let profile_start = if crate::env_access::var("VESPERA_PROFILE").is_ok() {
        eprintln!(
            "[vespera-profile] storage at expansion: {} routes, {} schemas",
            route_storage.len(),
            schema_storage.len()
        );
        Some(std::time::Instant::now())
    } else {
        None
    };

    // Stage timer for `VESPERA_PROFILE=1` — prints per-stage elapsed
    // times so regressions can be attributed (scan vs openapi vs
    // serialization vs codegen).
    let mut stage_start = std::time::Instant::now();
    let mut stage = |name: &str| {
        if profile_start.is_some() {
            eprintln!("[vespera-profile]   {name}: {:?}", stage_start.elapsed());
            stage_start = std::time::Instant::now();
        }
    };

    let folder_path = find_folder_path(&processed.folder_name)?;
    if !folder_path.exists() {
        return Err(syn::Error::new(
            folder_span,
            format!(
                "vespera! macro: route folder '{}' not found. Create src/{} or specify a different folder with `dir = \"your_folder\"`.",
                processed.folder_name, processed.folder_name
            ),
        ));
    }

    // --- Incremental cache check ---
    // One directory walk serves both the fingerprint map and (on a
    // cache miss) route collection below.  Every build file is keyed by
    // this invocation's settings, so several `vespera!` calls in one crate
    // never overwrite each other's cache / spec sidecars.
    let tag = invocation_tag(processed);
    let cache_path = get_cache_path(&tag);
    let scanned = crate::collector::scan_route_folder(&folder_path)
        .map_err(|e| syn::Error::new(Span::call_site(), format!("vespera! macro: {e}")))?;
    let fingerprints = crate::collector::fingerprints_from_scan(&folder_path, &scanned);
    stage("scan + fingerprints");
    let schema_hash = storage_hash(
        schema_storage,
        route_storage,
        storage_verdicts(
            &cache_path.with_extension("verdicts"),
            schema_storage,
            route_storage,
            &folder_path,
            &scanned,
        ),
    );
    stage("storage_hash");
    let mut merge_specs = MergeSpecCache::new();
    merge_specs.check_unambiguous(&processed.merge)?;
    let config_hash = compute_config_hash_with_merge_cache(processed, &mut merge_specs);
    stage("config_hash");

    let macro_version = env!("CARGO_PKG_VERSION").to_string();
    let macro_dev_fingerprint = compute_macro_dev_fingerprint();
    stage("macro_dev_fingerprint");
    // Fold the freshness predicate into the `Option` itself: a stale cache
    // becomes `None`, so the reusable-cache branch below is reachable only
    // through a `Some` pattern. Keeping the validity as a separate `bool`
    // would leave the `Some`-ness unproven to the type system and force an
    // `unwrap()`.  The clause chain itself lives in `VesperaCache::is_fresh`
    // so `export_app!` below cannot drift out of sync with it.
    let cache_key = CacheKey {
        macro_version: &macro_version,
        macro_dev_fingerprint,
        file_fingerprints: &fingerprints,
        schema_hash,
        config_hash,
    };
    let (cached, outdated) = match read_cache_for(&cache_path, &cache_key) {
        Ok(fresh) => (Some(fresh), None),
        Err(outdated) => (None, outdated),
    };
    stage("read_cache");
    // Hash-validate the sidecar spec files (the cache only stores
    // hashes — content lives in `target/vespera/`).  Validation
    // failure downgrades to a full regeneration, which rewrites the
    // sidecars: corruption self-heals on the next build. Outputs that still
    // carry the fingerprints recorded when they were written are not read.
    let docs_gzip = DocsGzip::of(processed);
    let sidecars = cached.as_ref().and_then(|c| {
        let specs = load_validated_sidecar_specs_for(
            &tag,
            c.spec_json_hash,
            c.spec_pretty_hash,
            c.spec_json_fingerprint,
            c.spec_pretty_fingerprint,
            openapi_outputs_intact(&processed.openapi_file_names, &c.openapi_file_fingerprints),
        )?;
        let recorded = (c.docs_gzip_key, c.docs_gzip_fingerprint, c.docs_gzip_hash);
        let gzip = load_docs_gzip(&tag, docs_gzip, c.spec_json_hash, recorded).ok()?;
        Some((specs, gzip))
    });
    stage("validate_sidecar_specs");

    let (metadata, embedded, gated_conflicts) = if let (
        Some((sidecars, gzip_tokens)),
        Some(cache),
    ) = (sidecars, cached)
    {
        let mut metadata = cache.metadata;
        finalize_metadata(&mut metadata, schema_storage, route_storage, "vespera!")?;
        stage("cache_branch_metadata_merge");
        // A cache hit only proves the parent's own sources are unchanged — a
        // child's routes can still collide with them.  Checked before any
        // file is written, so a failed build never replaces the spec.
        let gated_conflicts = check_merge_route_conflicts(
            &metadata,
            &doc_routes(processed),
            &processed.merge,
            &mut merge_specs,
        )?;
        stage("merge_conflicts");

        // Ensure openapi.json files exist and are up-to-date from cache
        ensure_openapi_files_from_cache(&processed.openapi_file_names, sidecars.pretty.as_deref())?;
        stage("ensure_openapi_files_from_cache");
        // A hit that had to read a file (its recorded fingerprint unknown or
        // no longer its own, or an output not recorded as holding the spec)
        // re-records what it can trust now: the next hit reads none of them.
        let pretty = sidecars.pretty.as_deref();
        if take_fallbacks() > 0 || pretty.is_some() {
            let restamped = restamped_header(&cache.header, &fingerprints, &tag, processed, pretty);
            cache.text.rewrite(&cache_path, &cache.header, &restamped);
            stage("restamp_cache");
        }

        let embedded = sidecars.spec_tokens.map(|spec| EmbeddedDocs {
            spec,
            gzip: gzip_tokens,
        });
        (metadata, embedded, gated_conflicts)
    } else {
        // Borrow the pre-scanned `(path, mtime)` pairs as `&Path` — no
        // PathBuf clone of the whole file list per cache-miss expansion.
        let (mut metadata, file_asts) = crate::collector::collect_metadata_from_files(scanned.iter().map(|(path, _)| path.as_path()), &folder_path, &processed.folder_name, route_storage).map_err(|e| syn::Error::new(Span::call_site(), format!("vespera! macro: failed to scan route folder '{}'. Error: {}. Check that all .rs files have valid Rust syntax.", processed.folder_name, e)))?;
        stage("collect_metadata");

        // Serialized before extending (the cache stores file-only structs);
        // an unserializable one is stored empty, which misses next time.
        let cache_metadata = serde_json::to_string(&metadata).unwrap_or_default();
        finalize_metadata(&mut metadata, schema_storage, route_storage, "vespera!")?;
        stage("metadata merge");

        // B2: reject same-file extractor structs that lack `#[derive(Schema)]`
        // before they silently vanish from the generated spec. Runs only here
        // (cache miss) — a cache hit is byte-identical source that already
        // passed, so the check would be redundant.
        crate::parser::validate_schema_backed_extractors_with_cache(&metadata, &file_asts)?;
        stage("validate_schema_backed_extractors");
        let gated_conflicts = check_merge_route_conflicts(
            &metadata,
            &doc_routes(processed),
            &processed.merge,
            &mut merge_specs,
        )?;
        stage("merge_conflicts");

        // A stale cache's record of the outputs: a regeneration that yields the
        // same specs reads and rewrites none of the files that hold them.
        let previous = outdated
            .as_deref()
            .map(PreviousOutputs::of)
            .unwrap_or_default();
        let openapi = generate_openapi(
            processed,
            &metadata,
            file_asts,
            route_storage,
            &mut merge_specs,
            &previous,
        )?;
        stage("generate_and_write_openapi");

        // Everything that needs the pretty text runs before the compact one
        // is serialized, so the two never coexist.
        let pretty = openapi
            .pretty
            .as_ref()
            .map(|(text, hash)| (text.as_str(), *hash));
        let spec_pretty_hash = pretty.map(|(_, hash)| hash);
        let spec_pretty_fingerprint = write_pretty_sidecar(&tag, pretty, &previous);
        let openapi_file_fingerprints = openapi.intact_outputs.unwrap_or_else(|| {
            openapi_output_fingerprints(&processed.openapi_file_names, pretty.map(|(text, _)| text))
        });
        drop(openapi.pretty);
        let spec_json = openapi.doc.as_ref().map(compact_spec).transpose()?;
        drop(openapi.doc);
        let spec_json = spec_json.map(|json| {
            let hash = hash_str(&json);
            (json, hash)
        });
        let spec_json_hash = spec_json.as_ref().map(|(_, hash)| *hash);
        let gzip = match (docs_gzip, spec_json.as_ref()) {
            (Some(docs), Some((json, hash))) => {
                Some(write_docs_gzip(&tag, docs, json, *hash, &previous)?)
            }
            _ => None,
        };
        stage("write_docs_gzip");
        let embed_spec = write_spec_for_embedding(&tag, spec_json, &previous)?;
        let (spec_tokens, spec_json_fingerprint) =
            embed_spec.map_or((None, None), |spec| (Some(spec.tokens), spec.fingerprint));
        stage("write_spec_for_embedding");
        let (docs_gzip_key, docs_gzip_fingerprint, docs_gzip_hash) =
            gzip.as_ref().map_or((None, None, None), |gzip| {
                (Some(gzip.key), gzip.fingerprint, gzip.hash)
            });
        let embedded = spec_tokens.map(|spec| EmbeddedDocs {
            spec,
            gzip: gzip.map(|gzip| gzip.tokens),
        });

        // Persist cache (best-effort, failures are silent) — spec
        // contents live in the sidecar files; only hashes are cached.
        write_cache(
            &cache_path,
            &VesperaCache {
                cache_format: CACHE_FORMAT,
                macro_version: macro_version.clone(),
                macro_dev_fingerprint,
                macro_dev_content: macro_dev_content_hash(),
                files: file_stamps(&fingerprints),
                schema_hash,
                config_hash,
                spec_json_hash,
                spec_pretty_hash,
                spec_json_fingerprint: spec_json_hash.and(spec_json_fingerprint),
                spec_pretty_fingerprint: spec_pretty_hash.and(spec_pretty_fingerprint),
                openapi_file_fingerprints,
                include_fingerprint: None,
                docs_gzip_key,
                docs_gzip_fingerprint: docs_gzip_key.and(docs_gzip_fingerprint),
                docs_gzip_hash: docs_gzip_key.and(docs_gzip_hash),
            },
            &cache_metadata,
        );
        stage("write_cache");

        (metadata, embedded, gated_conflicts)
    };
    let mut export_checks = merged_export_checks(&processed.merge, &merge_specs);
    export_checks.extend(gated_conflicts);
    stage("merged_export_checks");

    let cron_jobs = current_crate_cron_jobs()?;
    stage("cron_discovery");
    // Abandoned tags of this crate (edited macro arguments) are collected.
    if let (Some(vespera_dir), Some((crate_tag, _))) = (cache_path.parent(), tag.rsplit_once('-')) {
        super::tag_gc::note_tag(vespera_dir, crate_tag, &tag);
    }
    stage("tag_gc");

    let router = generate_router_code(
        &metadata,
        processed.docs_url.as_deref(),
        processed.redoc_url.as_deref(),
        processed.spec_url.as_deref(),
        embedded,
        &processed.merge,
        &cron_jobs,
    );
    let result = Ok(if export_checks.is_empty() {
        router
    } else {
        quote! { { #(#export_checks)* #router } }
    });
    stage("generate_router_code");

    if let Some(start) = profile_start {
        eprintln!(
            "[vespera-profile] vespera! macro total: {:?}",
            start.elapsed()
        );
        crate::schema_macro::print_profile_summary();
    }
    super::profile::report(profile_start.is_some(), "vespera!");

    result
}

/// The crate's `#[cron]` jobs: `CRON_STORAGE` + module-tree scan fallback.
///
/// `#[cron]` attributes expanded before this macro registered themselves;
/// jobs in modules rustc expands later are recovered by walking the crate's
/// module tree (see `cron_discovery`). Per-crate snapshot, so a shared
/// rust-analyzer proc-macro server never picks up another crate's jobs.
/// Both `vespera!` and `export_app!` schedule them (once per crate at
/// runtime), so a crate that only exports an app still runs its jobs when a
/// parent merges it.
fn current_crate_cron_jobs() -> syn::Result<Vec<crate::metadata::CronMetadata>> {
    let storage = crate::cron_impl::current_crate_crons();
    let storage = crate::macro_storage::retain_declared(&storage);
    // Without the `cron` feature no `#[cron]` is vespera's: stored jobs are not placed.
    let storage = if cfg!(feature = "cron") {
        storage
    } else {
        std::borrow::Cow::Borrowed(&[][..])
    };
    // The module-tree scan places jobs too, so it is off with the feature.
    let src_dir = crate::env_access::var("CARGO_MANIFEST_DIR")
        .ok()
        .map(|dir| PathBuf::from(dir).join("src"))
        .filter(|_| cfg!(feature = "cron"));
    let call_site = Span::call_site().local_file();
    discover_cron_jobs(&storage, src_dir.as_deref(), call_site.as_deref())
        .map_err(|message| syn::Error::new(Span::call_site(), message))
}

/// The two texts of an export: the pure OpenAPI document (struct field order,
/// what `OPENAPI_SPEC` and the `include_str!` copy carry) and the sidecar the
/// parent merge reads, which is the same document with the
/// [`super::merge_lookup::CATCH_ALL_KEY`] marker spliced in as its last key.
fn namespace_and_serialize_export_openapi(
    openapi: &mut vespera_core::OpenApi,
    metadata: &CollectedMetadata,
    prefix: &str,
) -> syn::Result<(String, String)> {
    let schema_namespace = schema_namespace_from_prefix(prefix);
    namespace_export_schemas(openapi, metadata, &schema_namespace)?;
    let spec = serde_json::to_string(&*openapi).map_err(|error| syn::Error::new(Span::call_site(), format!("export_app! macro: failed to serialize OpenAPI spec to JSON. Error: {error}. Check that all schema types are serializable.")))?;
    // Splicing (not a `Value` round trip) keeps the struct's key order: a
    // serialized `OpenApi` is always a non-empty object, so its `}` is last.
    let templates =
        serde_json::to_string(&super::merge_lookup::catch_all_templates(&metadata.routes))
            .map_err(|error| {
                syn::Error::new(
                    Span::call_site(),
                    format!(
                        "export_app! macro: failed to serialize catch-all paths. Error: {error}."
                    ),
                )
            })?;
    let body = spec.strip_suffix('}').unwrap_or(&spec);
    let sidecar = format!(
        "{body},\"{}\":{templates}}}",
        super::merge_lookup::CATCH_ALL_KEY
    );
    Ok((spec, sidecar))
}

/// Whether the content-addressed include copy of an export is the spec its
/// validated `sidecar` carries: the sidecar is the spec minus its closing `}`,
/// then the catch-all key and its templates, so the copy must be that prefix
/// closed again. A truncated or edited copy fails, and the export regenerates
/// (round-41 R41-MR6-L1).
fn export_include_matches(include: &Path, sidecar: &str) -> bool {
    let key = format!(",\"{}\":", super::merge_lookup::CATCH_ALL_KEY);
    let Some(at) = sidecar.rfind(&key) else {
        return false;
    };
    super::profile::bump(super::profile::Counter::FileRead);
    let spec = &sidecar[..at];
    std::fs::read_to_string(include).is_ok_and(|content| {
        content.len() == spec.len() + 1 && content.starts_with(spec) && content.ends_with('}')
    })
}

fn finish_export_metadata(
    mut metadata: CollectedMetadata,
    schema_storage: &HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    prefix: &str,
) -> syn::Result<CollectedMetadata> {
    finalize_metadata(&mut metadata, schema_storage, route_storage, "export_app!")?;
    apply_export_prefix(&mut metadata, prefix);
    Ok(metadata)
}

/// Process `export_app` macro - extracted for testability
#[allow(clippy::too_many_lines)]
pub fn process_export_app(
    name: &syn::Ident,
    folder_name: &str,
    schema_storage: &HashMap<String, StructMetadata>,
    manifest_dir: &str,
    route_storage: &[StoredRouteInfo],
    prefix: &str,
    folder_span: Span,
) -> syn::Result<proc_macro2::TokenStream> {
    // Drop rust-analyzer leftovers of renamed / deleted handlers (see
    // `macro_storage::retain_declared`).
    super::profile::start();
    let _ = take_fallbacks();
    let route_storage = crate::macro_storage::retain_declared(route_storage);
    let route_storage: &[StoredRouteInfo] = &route_storage;
    let profile_start = if crate::env_access::var("VESPERA_PROFILE").is_ok() {
        Some(std::time::Instant::now())
    } else {
        None
    };
    let mut stage_start = std::time::Instant::now();
    let mut stage = |name: &str| {
        if profile_start.is_some() {
            eprintln!("[vespera-profile]   {name}: {:?}", stage_start.elapsed());
            stage_start = std::time::Instant::now();
        }
    };

    // One sidecar / cache / key per `<crate>/<App>`: a second same-named
    // export of this crate build is rejected (`export_names`).
    let build = format!(
        "{manifest_dir}/{}{}",
        current_export_crate(),
        super::path_utils::target_variant()
    );
    super::export_names::claim_export_name(
        &build,
        &name.to_string(),
        super::export_names::current_site(name),
    )
    .map_err(|msg| syn::Error::new(name.span(), msg))?;

    let folder_path = find_folder_path(folder_name)?;
    if !folder_path.exists() {
        return Err(syn::Error::new(
            folder_span,
            format!(
                "export_app! macro: route folder '{folder_name}' not found. Create src/{folder_name} or specify a different folder with `dir = \"your_folder\"`.",
            ),
        ));
    }

    let app_name = name.to_string();
    let manifest_path = Path::new(manifest_dir);
    let target_dir = find_target_dir(manifest_path);
    let vespera_dir = target_dir.join("vespera");
    // Crate-scoped: two crates exporting a same-named app never collide; a
    // parent finds it through `merge_lookup::resolve_export`.
    let export_crate = current_export_crate();
    let spec_file = export_spec_path(&vespera_dir, &export_crate, &app_name);
    let export_dir = spec_file.parent().unwrap_or(&vespera_dir).to_path_buf();
    // Per build variant (see `path_utils::target_variant`): the library and
    // its test harness never prune each other's `include_str!` target.
    let include_stem = format!("{app_name}.openapi{}", super::path_utils::target_variant());
    let export_key = export_key(&export_crate, &app_name);
    let cache_path = get_export_cache_path(&app_name, folder_name, prefix);
    let scanned = crate::collector::scan_route_folder(&folder_path)
        .map_err(|e| syn::Error::new(Span::call_site(), format!("export_app! macro: {e}")))?;
    let fingerprints = crate::collector::fingerprints_from_scan(&folder_path, &scanned);
    let schema_hash = storage_hash(
        schema_storage,
        route_storage,
        storage_verdicts(
            &cache_path.with_extension("verdicts"),
            schema_storage,
            route_storage,
            &folder_path,
            &scanned,
        ),
    );
    let config_hash = compute_export_config_hash(&app_name, folder_name, prefix);
    stage("scan + hashes");
    let macro_version = env!("CARGO_PKG_VERSION").to_string();
    let macro_dev_fingerprint = compute_macro_dev_fingerprint();
    let cache_key = CacheKey {
        macro_version: &macro_version,
        macro_dev_fingerprint,
        file_fingerprints: &fingerprints,
        schema_hash,
        config_hash,
    };
    let cached = read_fresh_cache(&cache_path, &cache_key);
    let cache_hit = cached.as_ref().is_some_and(|c| {
        sidecar_matches(&spec_file, c.spec_json_hash, c.spec_json_fingerprint)
            && c.spec_json_hash.is_some_and(|hash| {
                let include = content_addressed(&export_dir, &include_stem, hash);
                // The copy written with this sidecar, untouched since: no read.
                fingerprint_holds(&include, c.include_fingerprint) || {
                    note_fallback();
                    super::profile::bump(super::profile::Counter::FileRead);
                    std::fs::read_to_string(&spec_file)
                        .is_ok_and(|sidecar| export_include_matches(&include, &sidecar))
                }
            })
    });
    stage("read_cache + validate_sidecars");

    // Build a single fully-extended `metadata` per branch — previously the
    // cache-miss path did extend+merge+check twice (once inside this `else`
    // for the OpenAPI generation, once again in the outer block below) and
    // returned the un-extended snapshot, forcing the redundant re-work. Now
    // each branch returns the already-extended `CollectedMetadata` and the
    // duplicated outer pass is removed.
    let (metadata, spec_hash) = if let (true, Some(cache)) = (cache_hit, cached) {
        let hash = cache.spec_json_hash.unwrap_or_default();
        // A hit verified by content re-records the fingerprints it can trust
        // now (see `restamped_header`).
        if take_fallbacks() > 0 {
            let mut restamped = cache.header.restamped(&fingerprints);
            restamped.spec_json_fingerprint = recordable_fingerprint(&spec_file);
            restamped.include_fingerprint =
                recordable_fingerprint(&content_addressed(&export_dir, &include_stem, hash));
            cache.text.rewrite(&cache_path, &cache.header, &restamped);
        }
        (
            finish_export_metadata(cache.metadata, schema_storage, route_storage, prefix)?,
            hash,
        )
    } else {
        let (mut metadata, file_asts) = crate::collector::collect_metadata_from_files(scanned.iter().map(|(path, _)| path.as_path()), &folder_path, folder_name, route_storage).map_err(|e| syn::Error::new(Span::call_site(), format!("export_app! macro: failed to scan route folder '{folder_name}'. Error: {e}. Check that all .rs files have valid Rust syntax.")))?;
        let cache_metadata = serde_json::to_string(&metadata).unwrap_or_default();
        metadata = finish_export_metadata(metadata, schema_storage, route_storage, prefix)?;

        // B2: same-file extractor structs without `#[derive(Schema)]` would be
        // silently dropped from the spec — reject them at compile time.
        crate::parser::validate_schema_backed_extractors_with_cache(&metadata, &file_asts)?;

        // Never document `cfg(test)`-only items (see `collector::test_scope`).
        let documented = crate::collector::test_scope::documented_view(&metadata);
        let mut openapi_doc = crate::openapi_generator::try_generate_openapi_doc_with_metadata(
            None,
            None,
            None,
            None,
            &documented,
            Some(file_asts),
            route_storage,
        )?;
        let (spec_json, sidecar_json) =
            namespace_and_serialize_export_openapi(&mut openapi_doc, &documented, prefix)?;
        drop(documented);

        // Write spec to temp file for compile-time merging by parent apps
        // (stable name for parents' lookups + content-addressed copy for this
        // expansion's `include_str!`; both replaced atomically). The sidecar
        // text is what the cache validates, so the copy is named by its hash:
        // the pair is one identity, and only the sidecar carries the marker.
        std::fs::create_dir_all(&export_dir).map_err(|e| syn::Error::new(Span::call_site(), format!("export_app! macro: failed to create build cache directory '{}'. Error: {}. Ensure the target directory is writable.", export_dir.display(), e)))?;
        let spec_json_fingerprint = super::openapi_io::write_if_changed(&spec_file, &sidecar_json).map_err(|e| syn::Error::new(Span::call_site(), format!("export_app! macro: failed to write OpenAPI spec file '{}'. Error: {}. Ensure the file path is writable.", spec_file.display(), e)))?;
        let hash = hash_str(&sidecar_json);
        let include_file = content_addressed(&export_dir, &include_stem, hash);
        let include_fingerprint = super::openapi_io::write_sidecar_if_changed(&include_file, &spec_json).map_err(|e| syn::Error::new(Span::call_site(), format!("export_app! macro: failed to write OpenAPI spec file '{}'. Error: {}. Ensure the file path is writable.", include_file.display(), e)))?;
        prune_superseded(&include_file, &include_stem);
        let spec_json_hash = Some(hash);
        write_cache(
            &cache_path,
            &VesperaCache {
                cache_format: CACHE_FORMAT,
                macro_version: macro_version.clone(),
                macro_dev_fingerprint,
                macro_dev_content: macro_dev_content_hash(),
                files: file_stamps(&fingerprints),
                schema_hash,
                config_hash,
                spec_json_hash,
                spec_pretty_hash: None,
                spec_json_fingerprint: spec_json_hash.and(spec_json_fingerprint),
                spec_pretty_fingerprint: None,
                openapi_file_fingerprints: HashMap::new(),
                include_fingerprint,
                docs_gzip_key: None,
                docs_gzip_fingerprint: None,
                docs_gzip_hash: None,
            },
            &cache_metadata,
        );
        (metadata, hash)
    };
    stage("metadata + spec");
    let spec_path_str = crate::file_utils::path_to_include_str_literal(content_addressed(
        &export_dir,
        &include_stem,
        spec_hash,
    ));

    let cron_jobs = current_crate_cron_jobs()?;
    stage("cron_discovery");
    let router_code = generate_router_code(&metadata, None, None, None, None, &[], &cron_jobs);

    let result = Ok(quote! {
        /// Auto-generated vespera app struct
        pub struct #name;

        impl #name {
            /// OpenAPI specification as JSON string
            pub const OPENAPI_SPEC: &'static str = include_str!(#spec_path_str);

            /// Identity of this export (`<crate>/<App>`), checked at compile
            /// time by a parent `vespera!(merge = [...])`.
            #[doc(hidden)]
            pub const __VESPERA_EXPORT_KEY: u64 = #export_key;

            /// Create the router for this app.
            /// Returns `Router<()>` which can be merged into any other router.
            pub fn router() -> vespera::axum::Router<()> {
                #router_code
            }
        }
    });

    if let Some(start) = profile_start {
        eprintln!(
            "[vespera-profile] export_app! macro total: {:?}",
            start.elapsed()
        );
        crate::schema_macro::print_profile_summary();
    }
    super::profile::report(profile_start.is_some(), "export_app!");

    result
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_audit;

#[cfg(test)]
mod tests_variants;

#[cfg(test)]
mod tests_export_sidecar;

#[cfg(test)]
mod tests_outputs;

#[cfg(test)]
mod tests_trust;
