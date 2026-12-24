use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    io::{BufRead as _, Read as _},
    path::{Path, PathBuf},
};

use quote::quote;
use serde::{Deserialize, Serialize};
use vespera_core::schema::SecurityScheme;

use crate::{
    file_utils::{collect_files_fingerprinted, metadata_fingerprint},
    metadata::{CollectedMetadata, StructMetadata},
    router_codegen::ProcessedVesperaInput,
};

use super::path_utils::{current_crate_tag, find_target_dir};
use super::route_hash::with_route_hash;
use super::stable_hash::{feed_opt_str, feed_str, feed_strs};
use super::stamps;

/// Current cache format. Bump when the on-disk layout changes —
/// old caches deserialize with `cache_format: 0` (serde default) and
/// are treated as a miss.
pub(super) const CACHE_FORMAT: u32 = 5;

/// Cache for avoiding redundant route scanning and OpenAPI generation.
/// Persisted to `target/vespera/routes-<tag>.cache` across builds (one
/// file per `vespera!` invocation — see `super::invocation`).
///
/// The file is this header's JSON on its first line, then the cached route
/// metadata's JSON (compact JSON never holds a raw newline): the header alone
/// decides freshness, so a stale cache never deserializes its metadata, and
/// the metadata is serialized straight from the scan instead of being cloned
/// for it (see [`write_cache`], [`read_fresh_cache`]).
///
/// The spec JSON strings themselves live in **sidecar files** (the
/// `include_str!` embed file and the pretty sidecar) — the cache only
/// stores their content hashes.  Embedding them inline as JSON strings
/// doubled the cache size via escaping and dominated warm-rebuild
/// `read_cache` time.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct VesperaCache {
    /// On-disk layout version — see [`CACHE_FORMAT`].
    #[serde(default)]
    pub(super) cache_format: u32,
    /// Macro crate version — invalidates cache when macro code changes
    #[serde(default)]
    pub(super) macro_version: String,
    /// Macro (+ `vespera_core`) source fingerprint — invalidates the cache
    /// when a macro built from mutable sources (in-repo, git or `path`
    /// dependency) changed; the version alone only changes per release.
    /// `0` for a packaged crates.io macro.  See
    /// [`compute_macro_dev_fingerprint`].
    #[serde(default)]
    pub(super) macro_dev_fingerprint: u64,
    /// Content hash of the same sources ([`macro_dev_content_hash`]), compared
    /// when the metadata fingerprint differs: a CI cache restore or a checkout
    /// resets every mtime, and an unchanged source must stay a hit. `0` in a
    /// header written before it existed (never a match).
    #[serde(default)]
    pub(super) macro_dev_content: u64,
    /// Route file path → its stamp: the metadata fingerprint
    /// (`file_utils::file_fingerprint`) while that could be trusted, the
    /// content hash that decides otherwise, and the hash of what the document
    /// can show of an edited content (see `stamps`, `crate::trust`).
    #[serde(default)]
    pub(super) files: HashMap<String, super::stamps::FileStamp>,
    /// Hash of SCHEMA_STORAGE contents
    pub(super) schema_hash: u64,
    /// Hash of OpenAPI config (title, version, servers, docs_url, etc.)
    pub(super) config_hash: u64,
    /// Content hash of the compact spec in the embed sidecar file
    /// (content-addressed `vespera_spec-<tag>-<16 hex>.json`, see
    /// `openapi_io::embed_spec_path`).  `None` if docs disabled.
    #[serde(default)]
    pub(super) spec_json_hash: Option<u64>,
    /// Content hash of the pretty spec in the pretty sidecar file
    /// (content-addressed `openapi_pretty-<tag>-<16 hex>.json`, see
    /// `openapi_io::pretty_sidecar_path`).  `None` if no openapi file
    /// configured.
    #[serde(default)]
    pub(super) spec_pretty_hash: Option<u64>,
    /// Metadata fingerprint (mtime + len) of the compact spec sidecar.
    #[serde(default)]
    pub(super) spec_json_fingerprint: Option<u64>,
    /// Metadata fingerprint (mtime + len) of the pretty spec sidecar.
    #[serde(default)]
    pub(super) spec_pretty_fingerprint: Option<u64>,
    /// Metadata fingerprint (mtime + len) of each `openapi.json` output (keyed by
    /// its resolved path), recorded only while the file held exactly the pretty
    /// spec. A warm hit whose outputs all still match reads neither the pretty
    /// sidecar nor the outputs (see `openapi_io::openapi_outputs_intact`); the
    /// same metadata trust as the sidecar fingerprints. Empty in an older cache.
    #[serde(default)]
    pub(super) openapi_file_fingerprints: HashMap<String, u64>,
    /// Metadata fingerprint (mtime + len) of an `export_app!`'s
    /// content-addressed include copy, recorded when it was written next to
    /// the sidecar it was cut from: a hit whose sidecar and copy both still
    /// carry their fingerprints reads neither. `None` for `vespera!`.
    #[serde(default)]
    pub(super) include_fingerprint: Option<u64>,
    /// Content address of the compile-time gzip bundle of the served documents
    /// (`vespera_gzip-<tag>-<16 hex>.bin`, see `docs_gzip`): a hash of every
    /// input of its bytes, recomputed on a hit. `None` without docs routes, for
    /// a merging `vespera!` (compressed at runtime) and for `export_app!`.
    #[serde(default)]
    pub(super) docs_gzip_key: Option<u64>,
    /// Metadata fingerprint (mtime + len) of that bundle: a hit whose bundle
    /// carries neither it nor the content of [`Self::docs_gzip_hash`] is a
    /// miss (the bundle is rebuilt).
    #[serde(default)]
    pub(super) docs_gzip_fingerprint: Option<u64>,
    /// Content hash (`crate::trust::content_hash`) of that bundle, compared
    /// when its fingerprint is unknown or no longer its own.
    #[serde(default)]
    pub(super) docs_gzip_hash: Option<u64>,
    /// What `merge_conflicts` emits for the `#[cfg]`-gated routes that overlap
    /// a merged app's, as token text. The key covers the merged specs, so a hit
    /// emits it again and parses none of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) gated_conflicts: Vec<String>,
}

/// Borrowed invalidation inputs recomputed on every macro expansion, compared
/// against a persisted [`VesperaCache`] by [`VesperaCache::freshness`].
///
/// Exists so the freshness predicate has exactly ONE definition: `vespera!`
/// and `export_app!` previously spelled out the same clause chain inline, so
/// adding an invalidation input and updating only one site silently served a
/// stale OpenAPI spec / router from the other macro.  Adding a field here
/// fails to compile until every construction site supplies it.
pub(super) struct CacheKey<'a> {
    pub(super) macro_version: &'a str,
    pub(super) macro_dev_fingerprint: u64,
    pub(super) file_fingerprints: &'a HashMap<String, u64>,
    pub(super) schema_hash: u64,
    pub(super) config_hash: u64,
}

impl VesperaCache {
    /// Whether this persisted cache may be reused for `key`: the files edited
    /// since without a change of the document (see [`stamps::edited_files`]),
    /// `None` for a stale one.
    ///
    /// Covers the invalidation inputs stored in the cache header;
    /// sidecar-file validation is deliberately left to the caller because the
    /// two macros validate different sidecars (`export_app!` adds
    /// `sidecar_matches(...)` at its call site, `vespera!` goes through
    /// `load_validated_sidecar_specs`).
    pub(super) fn freshness(&self, key: &CacheKey<'_>) -> Option<stamps::EditedFiles> {
        let same = self.cache_format == CACHE_FORMAT
            && self.macro_version == key.macro_version
            && self.macro_dev_matches(key.macro_dev_fingerprint)
            && self.schema_hash == key.schema_hash
            && self.config_hash == key.config_hash;
        // Last: a file whose metadata is not trusted is read and hashed.
        same.then(|| stamps::edited_files(key.file_fingerprints, &self.files))
            .flatten()
    }

    /// Whether the macro sources this header was written from are the current
    /// ones: the same metadata fingerprint, or else the same content. A
    /// content match counts as a fallback, so the hit restamps the fingerprint
    /// ([`Self::restamped`]) and the next one is `stat`-only again.
    fn macro_dev_matches(&self, fingerprint: u64) -> bool {
        if self.macro_dev_fingerprint == fingerprint {
            return true;
        }
        if self.macro_dev_content == 0 {
            return false;
        }
        super::stamps::note_fallback();
        self.macro_dev_content == macro_dev_content_hash()
    }

    /// This header as a hit that verified files by their content re-records
    /// it: each route file with the fingerprint that can be trusted now and the
    /// content hash the hit verified (the recorded one, or of an `edited` file
    /// the one it read), and the macro fingerprint of the running build (equal,
    /// or matched by content).
    pub(super) fn restamped(
        &self,
        scanned: &HashMap<String, u64>,
        edited: &stamps::EditedFiles,
    ) -> Self {
        // Under `VESPERA_CACHE_VERIFY=content` no fingerprint stays recorded.
        let keep = !crate::trust::verify_content();
        let files = self
            .files
            .iter()
            .map(|(file, (recorded, hash, document))| {
                let fingerprint = scanned.get(file).and_then(|scanned| {
                    if keep && *recorded == Some(*scanned) {
                        *recorded
                    } else {
                        super::stamps::recordable_fingerprint(Path::new(file))
                            .filter(|current| current == scanned)
                    }
                });
                let hash = *edited.get(file).unwrap_or(hash);
                (file.clone(), (fingerprint, hash, *document))
            })
            .collect();
        Self {
            files,
            macro_dev_fingerprint: compute_macro_dev_fingerprint(),
            ..self.clone()
        }
    }
}

/// Validate a sidecar by cheap metadata first, falling back to content hash when
/// the metadata fingerprint is unknown (`stamps::recordable_fingerprint`) or
/// changed.
pub(super) fn sidecar_matches(
    path: &Path,
    expected_hash: Option<u64>,
    expected_fingerprint: Option<u64>,
) -> bool {
    let Some(hash) = expected_hash else {
        return false;
    };
    if super::stamps::fingerprint_holds(path, expected_fingerprint) {
        return true;
    }
    super::stamps::note_fallback();
    super::profile::bump(super::profile::Counter::FileRead);
    std::fs::read_to_string(path).is_ok_and(|content| hash_str(&content) == hash)
}

/// Deterministic content hash for sidecar spec validation. It names the
/// content-addressed sidecar file, so it uses the fixed [`stable_hash`] FNV-1a.
pub(super) fn hash_str(s: &str) -> u64 {
    super::profile::bump(super::profile::Counter::FnvPass);
    super::stable_hash::stable_str_hash(s)
}

pub enum MergeSpecRead {
    Present(String),
    Error(String),
}

/// Why a merged child's spec could not be used (see
/// [`MergeSpecCache::take_child_spec`]).
pub enum ChildSpecError {
    /// The sidecar could not be read.
    Read(String),
    /// It does not deserialize as an OpenAPI document.
    Parse(String),
}

/// One expansion's view of its merged children: each merge path is resolved,
/// each sidecar read, deserialized and scanned for its catch-all markers at
/// most once, however many checks consult it.
pub struct MergeSpecCache {
    dir: Option<PathBuf>,
    /// The `vespera!` call-site file.
    call_site: Option<PathBuf>,
    /// `use` aliases of the call-site file (see `merge_lookup`), read on the
    /// first merge-path resolution: a `vespera!` without `merge = [..]`
    /// never parses its call-site file.
    aliases: std::cell::OnceCell<super::merge_lookup::UseAliases>,
    reads: HashMap<PathBuf, MergeSpecRead>,
    /// [`Self::resolve`] per merge path (its segments, all it reads).
    resolved: std::cell::RefCell<HashMap<Vec<String>, Option<super::merge_lookup::ResolvedExport>>>,
    /// The deserialized child spec per sidecar (or why it is unusable); the
    /// spec merge takes it out.
    parsed: HashMap<PathBuf, Result<vespera_core::openapi::OpenApi, ChildSpecError>>,
    /// The catch-all markers per sidecar.
    markers: HashMap<PathBuf, Option<std::collections::BTreeMap<String, String>>>,
}

impl MergeSpecCache {
    pub(super) fn new() -> Self {
        Self::with_call_site(proc_macro2::Span::call_site().local_file().as_deref())
    }

    /// Resolve merge paths against the `use` items of `call_site`.
    pub(super) fn with_call_site(call_site: Option<&Path>) -> Self {
        Self {
            dir: merge_spec_dir(),
            call_site: call_site.map(Path::to_path_buf),
            aliases: std::cell::OnceCell::new(),
            reads: HashMap::new(),
            resolved: std::cell::RefCell::default(),
            parsed: HashMap::new(),
            markers: HashMap::new(),
        }
    }

    fn aliases(&self) -> &super::merge_lookup::UseAliases {
        self.aliases
            .get_or_init(|| super::merge_lookup::use_aliases(self.call_site.as_deref()))
    }

    /// The export backing `merge_path` (see `merge_lookup::resolve_export`).
    pub(super) fn resolve(
        &self,
        merge_path: &syn::Path,
    ) -> Option<super::merge_lookup::ResolvedExport> {
        let segments: Vec<String> = merge_path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        if let Some(resolved) = self.resolved.borrow().get(&segments) {
            return resolved.clone();
        }
        super::profile::bump(super::profile::Counter::MergeResolve);
        let resolved = self
            .dir
            .as_ref()
            .and_then(|dir| super::merge_lookup::resolve_export(merge_path, self.aliases(), dir));
        self.resolved
            .borrow_mut()
            .insert(segments, resolved.clone());
        resolved
    }

    /// Reject a merge path whose export several crates published (see
    /// `merge_lookup::ambiguous_export_error`), spanned on that path.
    pub(super) fn check_unambiguous(&self, merge: &[syn::Path]) -> syn::Result<()> {
        merge.iter().try_for_each(|merge_path| {
            // The alias check needs no directory: it runs even without a
            // `CARGO_MANIFEST_DIR` (R80-M5-L2); only the export check does.
            if let Some(message) =
                super::merge_lookup::ambiguous_alias_error(merge_path, self.aliases())
            {
                return Err(syn::Error::new(
                    syn::spanned::Spanned::span(merge_path),
                    message,
                ));
            }
            let Some(dir) = self.dir.as_ref() else {
                return Ok(());
            };
            super::merge_lookup::ambiguous_export_error(merge_path, self.resolve(merge_path), dir)
                .map_or(Ok(()), |message| {
                    Err(syn::Error::new(
                        syn::spanned::Spanned::span(merge_path),
                        message,
                    ))
                })
        })
    }

    /// `(export name, spec sidecar)` backing `merge_path`.
    pub(super) fn spec_file_for(&self, merge_path: &syn::Path) -> Option<(String, PathBuf)> {
        self.resolve(merge_path)
            .map(|resolved| (resolved.app, resolved.spec_file))
    }

    /// Read a child app's exported spec sidecar, memoized per path.
    ///
    /// Returns a **borrow** rather than an owned value: both consumers
    /// (`compute_config_hash_with_merge_cache` and
    /// `generate_and_write_openapi`) only ever hash or parse the content,
    /// so handing out ownership meant cloning the child's full serialized
    /// OpenAPI JSON on the miss path *and* on every subsequent hit —
    /// which is exactly the cost this cache exists to avoid.
    pub(super) fn read(&mut self, path: &Path) -> &MergeSpecRead {
        self.reads.entry(path.to_path_buf()).or_insert_with(|| {
            super::profile::bump(super::profile::Counter::FileRead);
            match std::fs::read_to_string(path) {
                Ok(content) => MergeSpecRead::Present(content),
                Err(err) => MergeSpecRead::Error(err.to_string()),
            }
        })
    }

    /// Read and deserialize the child spec at `path` once.
    fn load_child_spec(&mut self, path: &Path) {
        if self.parsed.contains_key(path) {
            return;
        }
        let parsed = match self.read(path) {
            MergeSpecRead::Present(content) => {
                super::profile::bump(super::profile::Counter::MergeParse);
                serde_json::from_str(content)
                    .map_err(|error| ChildSpecError::Parse(error.to_string()))
            }
            MergeSpecRead::Error(error) => Err(ChildSpecError::Read(error.clone())),
        };
        self.parsed.insert(path.to_path_buf(), parsed);
    }

    /// The child spec at `path`, deserialized; `None` when it cannot be read
    /// or does not deserialize.
    pub(super) fn child_spec(&mut self, path: &Path) -> Option<&vespera_core::openapi::OpenApi> {
        self.load_child_spec(path);
        self.parsed.get(path)?.as_ref().ok()
    }

    /// The child spec at `path`, taken out (the spec merge consumes it), or
    /// why it cannot be used.
    pub(super) fn take_child_spec(
        &mut self,
        path: &Path,
    ) -> Result<vespera_core::openapi::OpenApi, ChildSpecError> {
        self.load_child_spec(path);
        self.parsed
            .remove(path)
            .unwrap_or_else(|| Err(ChildSpecError::Read(String::new())))
    }

    /// The catch-all markers of the child spec at `path` (see
    /// `merge_lookup::catch_all_markers`); the outer `None` when it cannot be
    /// read.
    pub(super) fn catch_all_markers(
        &mut self,
        path: &Path,
    ) -> Option<&Option<std::collections::BTreeMap<String, String>>> {
        if !self.markers.contains_key(path) {
            let MergeSpecRead::Present(content) = self.read(path) else {
                return None;
            };
            let markers = super::merge_lookup::catch_all_markers(content);
            self.markers.insert(path.to_path_buf(), markers);
        }
        self.markers.get(path)
    }
}

/// Compute a deterministic hash of SCHEMA_STORAGE contents. A type's source
/// identity goes in without its position, which any edit above the type moves:
/// what the document reads off it is part of the verdicts
/// (`collector::test_scope::verdict_hash`).
pub(super) fn compute_schema_hash(schema_storage: &HashMap<String, StructMetadata>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut keys: Vec<&String> = schema_storage.keys().collect();
    keys.sort();
    for key in keys {
        key.hash(&mut hasher);
        let meta = &schema_storage[key];
        meta.name.hash(&mut hasher);
        meta.definition.hash(&mut hasher);
        meta.include_in_openapi.hash(&mut hasher);
        // Module-qualified refs to a `#[schema(name = ..)]` rename resolve
        // through the declaring module (`rust_scope`), read from these: two
        // identical-bodied `v1::User` / `v2::User` swapping their names
        // must not hit a stale cache.
        meta.explicit_schema_name.hash(&mut hasher);
        meta.rust_ident.hash(&mut hasher);
        let identity = meta.source_identity.as_deref();
        identity
            .map(|identity| identity.rsplit_once('@').map_or(identity, |(base, _)| base))
            .hash(&mut hasher);
        // Field defaults (`#[serde(default = "fn")]`) feed the generated
        // OpenAPI `default` values but are NOT part of `definition`, so a
        // changed default would otherwise hit a STALE route cache and reuse
        // outdated spec defaults.  `BTreeMap` iterates in sorted key order
        // (deterministic); hash each field name + its serialized JSON value.
        for (field, value) in &meta.field_defaults {
            field.hash(&mut hasher);
            value.to_string().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The storage part of the route-cache key: schema contents, the stored
/// `#[route]` entries, and `verdicts` (`storage_verdicts`): what the document
/// reads off the position of each stored type and every test-only verdict it
/// depends on (`collector::test_scope::verdict_hash`), and the route folder's
/// resolved `mod` table (`collector::module_table_hash`), which a `#[path]`
/// declarer outside the folder can change without touching a fingerprinted
/// file.
pub(super) fn storage_hash(
    schema_storage: &HashMap<String, StructMetadata>,
    route_storage: &[crate::route_impl::StoredRouteInfo],
    verdicts: u64,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    with_route_hash(compute_schema_hash(schema_storage), route_storage).hash(&mut hasher);
    verdicts.hash(&mut hasher);
    hasher.finish()
}

/// Compute a deterministic hash of OpenAPI config fields.
#[cfg(test)]
pub(super) fn compute_config_hash(processed: &ProcessedVesperaInput) -> u64 {
    let mut merge_specs = MergeSpecCache::new();
    compute_config_hash_with_merge_cache(processed, &mut merge_specs)
}

/// Compute a deterministic hash of OpenAPI config fields, sharing merge-sidecar reads.
pub(super) fn compute_config_hash_with_merge_cache(
    processed: &ProcessedVesperaInput,
    merge_specs: &mut MergeSpecCache,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hash_invocation_settings(processed, &mut hasher);
    super::path_utils::package_description().hash(&mut hasher);
    // Merge children: fold each child app's exported OpenAPI sidecar
    // content (the names are part of the settings above), so a change to a
    // child's spec invalidates the parent's cached merged document — the
    // path name alone cannot detect a child whose routes / schemas changed
    // between builds.  Mirrors the sidecar resolution in
    // `generate_and_write_openapi` (`merge_lookup::resolve_export`:
    // `<vespera_dir>/export/<crate>/<App>.openapi.json`).
    for merge_path in &processed.merge {
        if let Some((_struct_name, spec_file)) = merge_specs.spec_file_for(merge_path) {
            match merge_specs.read(&spec_file) {
                MergeSpecRead::Present(content) => content.hash(&mut hasher),
                // Absent / unreadable child sidecar → stable marker so the
                // hashed state still differs from a present spec.
                MergeSpecRead::Error(_) => "child-spec:absent".hash(&mut hasher),
            }
        }
    }
    hasher.finish()
}

/// Hash a `vespera!` invocation's own (normalized) macro settings — every
/// input field, but nothing read from disk or the environment.  Shared by
/// the cache key above and the per-invocation file tag
/// (`super::invocation::invocation_tag`).
pub(super) fn hash_invocation_settings(
    processed: &ProcessedVesperaInput,
    hasher: &mut impl Hasher,
) {
    feed_str(hasher, &processed.folder_name);
    feed_opt_str(hasher, processed.title.as_deref());
    feed_opt_str(hasher, processed.version.as_deref());
    // `InfoArgs` fields in declaration order (the bytes its derived `Hash`
    // would feed, written here so every string comes from `stable_hash`).
    let info = &processed.info;
    for field in [
        &info.description,
        &info.summary,
        &info.terms_of_service,
        &info.contact_name,
        &info.contact_url,
        &info.contact_email,
        &info.license,
        &info.license_name,
        &info.license_url,
    ] {
        feed_opt_str(hasher, field.as_deref());
    }
    feed_opt_str(hasher, processed.docs_url.as_deref());
    feed_opt_str(hasher, processed.redoc_url.as_deref());
    feed_opt_str(hasher, processed.spec_url.as_deref());
    feed_strs(
        hasher,
        processed.openapi_file_names.iter().map(String::as_str),
    );
    match &processed.servers {
        None => feed_str(hasher, "servers:none"),
        Some(servers) => {
            feed_str(hasher, "servers:some");
            hasher.write_usize(servers.len());
            for s in servers {
                feed_str(hasher, &s.url);
                feed_opt_str(hasher, s.description.as_deref());
            }
        }
    }
    if let Some(ref schemes) = processed.security_schemes {
        for (name, scheme) in schemes {
            feed_str(hasher, name);
            // Hash a STABLE serialized representation of the whole scheme
            // rather than a hand-picked field subset.  The previous list
            // omitted `flows` and `open_id_connect_url`, so changing only an
            // OIDC discovery URL hit the warm route cache and reused stale
            // OpenAPI output.  `serde_json` renders struct fields in
            // declaration order (deterministic) and `skip_serializing_if`
            // only drops `None`s, so the digest is faithful AND future-proof:
            // any field added to `SecurityScheme` is covered automatically,
            // closing this class of stale-cache bug for good.  Serialization
            // is infallible for this plain struct; a hypothetical failure
            // falls back to a stable marker so the hash still differs.
            hash_security_scheme(scheme, hasher);
        }
    }
    match &processed.security {
        None => feed_str(hasher, "security:none"),
        Some(security) => {
            feed_str(hasher, "security:some");
            hasher.write_usize(security.len());
            // Hash each requirement's scheme names AND scopes (BTreeMap →
            // sorted, deterministic). Scopes alone changing (`oauth2:
            // ["read"]` → `["read", "write"]`) must invalidate the cache.
            for requirement in security {
                hasher.write_usize(requirement.len());
                for (name, scopes) in requirement {
                    feed_str(hasher, name);
                    feed_strs(hasher, scopes.iter().map(String::as_str));
                }
            }
        }
    }
    // Declaration order is part of the output (`tags[]` order), so it is
    // hashed as declared. `None` / `Some` tag as `Option` does (`0` / `1`).
    match &processed.tag_descriptions {
        None => hasher.write_usize(0),
        Some(tags) => {
            hasher.write_usize(1);
            hasher.write_usize(tags.len());
            for (name, description) in tags {
                feed_str(hasher, name);
                feed_opt_str(hasher, description.as_deref());
            }
        }
    }
    for merge_path in &processed.merge {
        feed_str(hasher, &quote!(#merge_path).to_string());
    }
}

/// Hashes one complete security scheme, preserving the stable serialization
/// fallback while taking the destination hasher explicitly for loop reuse.
fn hash_security_scheme(scheme: &SecurityScheme, hasher: &mut impl Hasher) {
    feed_str(
        hasher,
        serde_json::to_string(scheme)
            .as_deref()
            .unwrap_or("scheme:unserializable"),
    );
}

/// Compute a deterministic hash for `export_app!` inputs. It names the export
/// cache file, so the hash is the fixed FNV-1a of [`stable_hash`]: a
/// toolchain upgrade must not orphan the cache (R57-MR6-L1).
pub(super) fn compute_export_config_hash(app_name: &str, folder_name: &str, prefix: &str) -> u64 {
    let mut hasher = super::stable_hash::StableHasher::new();
    feed_str(&mut hasher, "export_app:v1");
    feed_str(&mut hasher, app_name);
    feed_str(&mut hasher, folder_name);
    feed_str(&mut hasher, prefix);
    hasher.finish()
}

/// The `target/vespera` directory under which child apps' exported OpenAPI
/// sidecars live (`export/<crate>/<App>.openapi.json`, see
/// `merge_lookup::export_spec_path`), used by [`compute_config_hash`] to fold
/// a merged child's spec content into the parent cache key.  Mirrors the
/// resolution `generate_and_write_openapi` uses when merging child specs.
fn merge_spec_dir() -> Option<std::path::PathBuf> {
    let manifest_dir = crate::env_access::var("CARGO_MANIFEST_DIR").ok()?;
    Some(find_target_dir(Path::new(&manifest_dir)).join("vespera"))
}

/// Get the path to a `vespera!` invocation's routes cache file; `tag` is
/// its `super::invocation::invocation_tag`.
pub(super) fn get_cache_path(tag: &str) -> std::path::PathBuf {
    let manifest_dir = crate::env_access::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let manifest_path = Path::new(&manifest_dir);
    find_target_dir(manifest_path)
        .join("vespera")
        .join(format!("routes-{tag}.cache"))
}

/// Get the path to this crate/app/folder's `export_app!` route cache file.
pub(super) fn get_export_cache_path(
    app_name: &str,
    folder_name: &str,
    prefix: &str,
) -> std::path::PathBuf {
    let manifest_dir = crate::env_access::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let manifest_path = Path::new(&manifest_dir);
    find_target_dir(manifest_path).join("vespera").join(format!(
        "export-routes-{}-{}-{:016x}.cache",
        current_crate_tag(),
        app_name,
        compute_export_config_hash(app_name, folder_name, prefix)
    ))
}

/// Fingerprint of the vespera_macro **source tree itself** (plus the
/// sibling `vespera_core` sources compiled into it), for cache
/// invalidation whenever the macro is built from mutable sources.
///
/// `macro_version` only changes per release, so editing macro code — or
/// the `vespera_core` OpenAPI types the macro serializes — would otherwise
/// keep serving the previous build's cached spec.  The sources are located
/// through the macro crate's **own** compile-time `CARGO_MANIFEST_DIR`, so
/// this covers the in-repo workspace, git dependencies and out-of-repo
/// `path` dependencies alike (the former consumer-workspace probe only
/// covered the first, and never looked at `vespera_core`).  A *packaged*
/// macro (crates.io / vendored — it carries the `Cargo.toml.orig` that
/// `cargo package` adds) is immutable per version: one `stat`, returns 0.
pub(super) fn compute_macro_dev_fingerprint() -> u64 {
    // Memoized per proc-macro process: macro source mtimes cannot change
    // the dll that is currently executing, so one scan per process is
    // exactly as precise as one scan per invocation.  (A fresh cargo
    // build of vespera_macro loads a fresh dll → fresh process state.)
    static MEMO: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MEMO.get_or_init(|| macro_dev_fingerprint_for(Path::new(env!("CARGO_MANIFEST_DIR"))))
}

/// Fingerprint the macro sources of the macro crate at `macro_manifest_dir`
/// (see [`compute_macro_dev_fingerprint`]); the root is explicit so tests can
/// exercise the packaged and source-tree layouts.
fn macro_dev_fingerprint_for(macro_manifest_dir: &Path) -> u64 {
    if macro_manifest_dir.join("Cargo.toml.orig").exists() {
        return 0;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for dir in macro_src_dirs(macro_manifest_dir) {
        fingerprint_rs_directory(&dir).hash(&mut hasher);
    }
    hasher.finish()
}

/// The source directories whose edits change macro output: the macro crate's
/// own `src` and the sibling `vespera_core/src`.  A missing directory
/// fingerprints as 0.
fn macro_src_dirs(macro_manifest_dir: &Path) -> [PathBuf; 2] {
    [
        macro_manifest_dir.join("src"),
        macro_manifest_dir
            .join("..")
            .join("vespera_core")
            .join("src"),
    ]
}

/// Content hash of the macro sources [`compute_macro_dev_fingerprint`] covers,
/// the same files in the same order, each by its path relative to its source
/// directory (so a checkout elsewhere still matches). `0` for a packaged macro.
/// Memoized per proc-macro process like the fingerprint; asked only when a
/// header's fingerprint differs or a header is written.
///
/// Every expansion that writes a header asks, and the answer reads every source
/// file of the macro and of `vespera_core` (megabytes, tens of milliseconds in
/// the debug build a proc macro is), in every rustc process: so it is recorded
/// beside the build caches under the metadata fingerprint it was computed for
/// ([`recorded_content_hash`]), and a process whose sources still carry that
/// fingerprint reads one small file instead.
pub(super) fn macro_dev_content_hash() -> u64 {
    static MEMO: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MEMO.get_or_init(|| {
        let record = merge_spec_dir().map(|dir| dir.join("macro-dev.hash"));
        recorded_content_hash(record.as_deref(), compute_macro_dev_fingerprint(), || {
            macro_dev_content_for(Path::new(env!("CARGO_MANIFEST_DIR")))
        })
    })
}

/// The content hash `compute` gives for sources whose metadata fingerprint is
/// `fingerprint`: the one `record` (`<fingerprint> <hash>`, hex) holds for that
/// fingerprint, else computed and recorded there (best-effort). A packaged
/// macro (`fingerprint` 0) has neither. The record says nothing the
/// fingerprint does not already vouch for: a header of the same fingerprint is
/// fresh without its content being asked.
fn recorded_content_hash(
    record: Option<&Path>,
    fingerprint: u64,
    compute: impl FnOnce() -> u64,
) -> u64 {
    if fingerprint == 0 {
        return compute();
    }
    let parse = |text: &str| {
        let (recorded, hash) = text.trim().split_once(' ')?;
        (u64::from_str_radix(recorded, 16).ok()? == fingerprint)
            .then(|| u64::from_str_radix(hash, 16).ok())
            .flatten()
    };
    let recorded = record
        .and_then(|record| std::fs::read_to_string(record).ok())
        .and_then(|text| parse(&text));
    recorded.unwrap_or_else(|| {
        let hash = compute();
        if let Some(record) = record {
            let _ = record.parent().map(std::fs::create_dir_all);
            let _ = super::sidecar_write::replace_record(
                record,
                format!("{fingerprint:016x} {hash:016x}\n"),
            );
        }
        hash
    })
}

/// [`macro_dev_content_hash`] of the macro crate at `macro_manifest_dir`.
fn macro_dev_content_for(macro_manifest_dir: &Path) -> u64 {
    if macro_manifest_dir.join("Cargo.toml.orig").exists() {
        return 0;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for dir in macro_src_dirs(macro_manifest_dir) {
        let mut files: Vec<PathBuf> = collect_files_fingerprinted(&dir, metadata_fingerprint)
            .unwrap_or_default()
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| path.extension().is_some_and(|e| e == "rs"))
            .collect();
        files.sort();
        for file in files {
            file.strip_prefix(&dir).unwrap_or(&file).hash(&mut hasher);
            // An unreadable file hashes as empty, which only ever matches a
            // source that is empty too.
            std::fs::read(&file).unwrap_or_default().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Fingerprints only Rust files below the supplied directory, taking the root
/// explicitly so callers and tests share identical ordering and hashing.
fn fingerprint_rs_directory(macro_src: &Path) -> u64 {
    collect_files_fingerprinted(macro_src, metadata_fingerprint).map_or(0, hash_rs_fingerprints)
}

/// Order-independent fingerprint over the `.rs` entries of a completed scan.
///
/// The fingerprint is the mtime+size [`metadata_fingerprint`] the scan already
/// computed, so a timestamp-preserving edit to macro source that changes a
/// file's size (git checkout, `cp -p`, build-cache restore) invalidates
/// downstream route caches instead of silently serving a stale spec. The
/// change time is deliberately not part of it: no content hash backs this
/// fingerprint, so an identical restore (a CI cache of a git checkout) would
/// miss every cache for nothing.
fn hash_rs_fingerprints(files: Vec<(PathBuf, u64)>) -> u64 {
    let mut entries: Vec<(String, u64)> = files
        .into_iter()
        .filter(|(path, _)| path.extension().is_some_and(|e| e == "rs"))
        .map(|(path, fingerprint)| (path.display().to_string(), fingerprint))
        .collect();
    entries.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (path, mtime) in &entries {
        path.hash(&mut hasher);
        mtime.hash(&mut hasher);
    }
    hasher.finish()
}

/// A fresh cache: its header and its route metadata.
pub(super) struct FreshCache {
    pub(super) header: VesperaCache,
    /// The files edited since the header was written (see
    /// [`VesperaCache::freshness`]).
    pub(super) edited: stamps::EditedFiles,
    pub(super) metadata: CollectedMetadata,
    /// The file as read: a hit that re-records its header writes the
    /// metadata text back ([`CacheText::rewrite`]).
    pub(super) text: CacheText,
}

/// A cache file as read, and where its metadata text starts.
pub(super) struct CacheText {
    raw: String,
    metadata_at: usize,
}

impl CacheText {
    /// Replace the header `read` of the cache at `cache_path` with `header`,
    /// keeping the metadata (no-op when they are equal).
    pub(super) fn rewrite(&self, cache_path: &Path, read: &VesperaCache, header: &VesperaCache) {
        if header != read {
            write_cache(cache_path, header, &self.raw[self.metadata_at..]);
        }
    }
}

impl std::ops::Deref for FreshCache {
    type Target = VesperaCache;

    fn deref(&self) -> &VesperaCache {
        &self.header
    }
}

/// Test-only: add a `hit_probe` key to the header of the cache at `path` (a
/// miss rewrites the file and drops it, a hit leaves it).
#[cfg(test)]
pub(super) fn mark_cache_hit_probe(path: &Path) {
    let content = std::fs::read_to_string(path).unwrap();
    let (header, metadata) = split_cache(&content);
    let mut header: serde_json::Value = serde_json::from_str(header).unwrap();
    header["hit_probe"] = serde_json::Value::Bool(true);
    std::fs::write(path, format!("{header}\n{metadata}")).unwrap();
}

/// The header line and the metadata text of a cache file's `content` (the
/// read path reads the header line alone, see [`read_cache_for`]; this is the
/// test helpers' split).
#[cfg(test)]
fn split_cache(content: &str) -> (&str, &str) {
    content.split_once('\n').unwrap_or((content, ""))
}

/// Try to read and deserialize a cache file's header. Returns None on any
/// failure.
#[cfg(test)]
pub(super) fn read_cache(cache_path: &Path) -> Option<VesperaCache> {
    super::profile::bump(super::profile::Counter::FileRead);
    let content = std::fs::read_to_string(cache_path).ok()?;
    serde_json::from_str(split_cache(&content).0).ok()
}

/// The cache at `cache_path` when it is fresh for `key`; its metadata is
/// deserialized only then. `None` on any failure (a miss).
pub(super) fn read_fresh_cache(cache_path: &Path, key: &CacheKey<'_>) -> Option<FreshCache> {
    read_cache_for(cache_path, key).ok()
}

/// [`read_fresh_cache`], but a miss keeps the header of a stale cache: its
/// recorded output hashes and fingerprints let a regeneration that produced
/// the same specs skip rewriting (and re-reading) the files that hold them.
pub(super) fn read_cache_for(
    cache_path: &Path,
    key: &CacheKey<'_>,
) -> Result<FreshCache, Option<Box<VesperaCache>>> {
    super::profile::bump(super::profile::Counter::FileRead);
    // The header line is read first: a stale cache's metadata (the bulk of the
    // file) is never read, and a fresh one's is read below, after the check.
    let mut reader = std::io::BufReader::new(std::fs::File::open(cache_path).map_err(|_| None)?);
    let mut content = String::new();
    reader.read_line(&mut content).map_err(|_| None)?;
    let header_text = content.strip_suffix('\n').unwrap_or(&content);
    let header: VesperaCache = serde_json::from_str(header_text).map_err(|_| None)?;
    let Some(edited) = header.freshness(key) else {
        return Err(Some(Box::new(header)));
    };
    // Same text as `split_cache`: the metadata starts after the header's line.
    let metadata_at = content.len();
    reader.read_to_string(&mut content).map_err(|_| None)?;
    match serde_json::from_str(&content[metadata_at..]) {
        Ok(metadata) => Ok(FreshCache {
            header,
            edited,
            metadata,
            text: CacheText {
                raw: content,
                metadata_at,
            },
        }),
        Err(_) => Err(Some(Box::new(header))),
    }
}

/// Write cache to disk: `cache`'s header line, then `metadata_json`.
/// Failures are silently ignored (cache is best-effort). Atomic (temp file +
/// rename): the lib, bin and test builds of one package write the same file
/// in parallel, and two plain writes can interleave into a header of one and
/// the metadata of the other.
pub(super) fn write_cache(cache_path: &Path, cache: &VesperaCache, metadata_json: &str) {
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    super::profile::bump(super::profile::Counter::SpecSerialize);
    // An unserializable header leaves an empty first line: a miss next time.
    let header = serde_json::to_string(cache).unwrap_or_default();
    let _ = super::sidecar_write::replace_record(cache_path, format!("{header}\n{metadata_json}"));
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_macro_dev;
