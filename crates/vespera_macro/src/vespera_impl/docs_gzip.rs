//! Compile-time gzip of the documents a `vespera!` router serves: the spec
//! (`spec_url`), the Swagger UI page (`docs_url`) and the ReDoc page
//! (`redoc_url`), so the user's binary carries ready gzip members
//! (`vespera::__docs::Precompressed`) and compresses nothing at runtime.
//!
//! Only in an optimised build. In any other the expansion, unoptimised itself,
//! would pay for it after every edit that shows in the document, a quarter of
//! its time and for `cargo check` too, where nobody asks for the page: there
//! each document is compressed on its first gzip request
//! (`vespera::__docs::Gzip::Lazy`), by the same encoder to the same bytes.
//!
//! The members go into one **bundle** sidecar, `vespera_gzip-<tag>-<key>.bin`:
//! three slots, each a little-endian `u32` length and that many bytes, empty
//! for a route the invocation does not serve. The generated code `include_bytes!` it.
//!
//! The file is content-addressed by a **key** hashing every input of its bytes
//! — the compact spec's hash, the slots served, the compression level and the
//! page templates — instead of the bytes themselves, so a regeneration whose
//! spec did not change neither compresses nor rewrites anything (and a hit
//! recomputes the key, so a `vespera_core` page-template change the cache key
//! does not see still rebuilds the bundle).
//!
//! The key names the *input* of the bytes, not the bytes: `vespera_core::gzip`
//! is deterministic for one implementation, but a macro-only rebuild that
//! changes that implementation keeps the bundle of the old one. The bundle is
//! still the gzip of the same spec, so what it serves is not stale, only
//! compressed by the earlier encoder. The key is not changed for this (it is
//! part of the expanded tokens' file name). A merging `vespera!` has no bundle:
//! its spec is only known at runtime, which compresses it once
//! (`vespera::__docs::Gzip::Lazy`).

use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use proc_macro2::Span;
use vespera_core::{
    docs::{redoc_html, swagger_ui_html},
    gzip::{LEVEL, gzip},
};

use super::{
    cache::hash_str,
    openapi_io::{PreviousOutputs, embed_spec_path, vespera_dir, write_sidecar_if_changed},
    sidecar_write::{content_addressed_bin, prune_superseded},
    stable_hash::{StableHasher, feed_str},
    stamps::{fingerprint_holds, note_fallback},
};
use crate::error::{MacroResult, err_call_site};
use crate::router_codegen::ProcessedVesperaInput;

/// The Swagger UI and ReDoc pages rendered with an empty spec: their text is
/// constant, so the key renders each once per process, not on every hit.
fn page_templates() -> &'static (String, String) {
    static TEMPLATES: OnceLock<(String, String)> = OnceLock::new();
    TEMPLATES.get_or_init(|| (swagger_ui_html(""), redoc_html("")))
}

/// Version of the bundle layout, part of every key.
const BUNDLE_FORMAT: u32 = 1;

/// Which documents an invocation serves compressed at compile time.
#[derive(Clone, Copy)]
pub(super) struct DocsGzip {
    spec: bool,
    swagger_ui: bool,
    redoc: bool,
}

impl DocsGzip {
    /// `None` when the router serves no document, or one compressed at runtime:
    /// a merged spec, and any in a build without optimisation (see the module
    /// docs).
    pub(super) fn of(input: &ProcessedVesperaInput) -> Option<Self> {
        let docs = Self {
            spec: input.spec_url.is_some(),
            swagger_ui: input.docs_url.is_some(),
            redoc: input.redoc_url.is_some(),
        };
        let served = docs.spec || docs.swagger_ui || docs.redoc;
        (served && input.merge.is_empty() && crate::env_access::optimised_build()).then_some(docs)
    }

    /// The bundle's content address for the compact spec of hash `spec_hash`
    /// (see the module docs).
    pub(super) fn key(self, spec_hash: u64) -> u64 {
        let mut hasher = StableHasher::new();
        hasher.write_u32(BUNDLE_FORMAT);
        hasher.write_u64(spec_hash);
        hasher.write_u8(
            u8::from(self.spec) | (u8::from(self.swagger_ui) << 1) | (u8::from(self.redoc) << 2),
        );
        hasher.write_u8(LEVEL);
        let (swagger_ui, redoc) = page_templates();
        if self.swagger_ui {
            feed_str(&mut hasher, swagger_ui);
        }
        if self.redoc {
            feed_str(&mut hasher, redoc);
        }
        hasher.finish()
    }

    /// The bundle of `spec` (the compact spec the generated `__VESPERA_SPEC`
    /// embeds, so each member inflates to exactly the identity document the
    /// runtime serves).
    ///
    /// # Errors
    ///
    /// A member of 4 GiB or more does not fit its `u32` length slot.
    pub(super) fn bundle(self, spec: &str) -> MacroResult<Vec<u8>> {
        let members = [
            self.spec.then(|| gzip(spec.as_bytes())),
            self.swagger_ui
                .then(|| gzip(swagger_ui_html(spec).as_bytes())),
            self.redoc.then(|| gzip(redoc_html(spec).as_bytes())),
        ];
        let size = members.iter().flatten().map(Vec::len).sum::<usize>() + 12;
        let mut bundle = Vec::with_capacity(size);
        for member in members {
            let member = member.unwrap_or_default();
            let len = member_len(member.len())?;
            bundle.extend_from_slice(&len.to_le_bytes());
            bundle.extend_from_slice(&member);
        }
        Ok(bundle)
    }
}

/// A member's length as the `u32` its bundle slot holds.
///
/// # Errors
///
/// A member of 4 GiB or more.
fn member_len(len: usize) -> MacroResult<u32> {
    u32::try_from(len).map_err(|_| {
        err_call_site(
            "vespera! macro: a served document compresses to 4 GiB or more, \
             which the gzip bundle cannot hold",
        )
    })
}

fn stem(tag: &str) -> String {
    format!("vespera_gzip-{tag}")
}

/// Path of the bundle of `key` for the invocation `tag`.
pub(super) fn bundle_path(tag: &str, key: u64) -> PathBuf {
    content_addressed_bin(&vespera_dir(), &stem(tag), key)
}

/// `include_bytes!` of the bundle at `path`.
fn bundle_tokens(path: &Path) -> proc_macro2::TokenStream {
    let path = crate::file_utils::path_to_include_str_literal(path);
    quote::quote!(include_bytes!(#path))
}

/// A written (or still intact) bundle: its tokens and what the cache records.
pub(super) struct GzipWrite {
    pub(super) tokens: proc_macro2::TokenStream,
    pub(super) key: u64,
    pub(super) fingerprint: Option<u64>,
    /// Content hash of the bundle (`crate::trust::content_hash`).
    pub(super) hash: Option<u64>,
}

/// Write the bundle of `spec` (hash `spec_hash`) unless the previous cache
/// recorded it intact, then prune superseded bundles of `tag`.
///
/// # Errors
///
/// The bundle could not be written.
pub(super) fn write_docs_gzip(
    tag: &str,
    docs: DocsGzip,
    spec: &str,
    spec_hash: u64,
    previous: &PreviousOutputs<'_>,
) -> syn::Result<GzipWrite> {
    let key = docs.key(spec_hash);
    let path = bundle_path(tag, key);
    let recorded = (previous.gzip_key, previous.gzip_fingerprint);
    if let Some(fingerprint) = PreviousOutputs::intact(&path, key, recorded) {
        return Ok(GzipWrite {
            tokens: bundle_tokens(&path),
            key,
            fingerprint: Some(fingerprint),
            hash: previous.gzip_hash,
        });
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let bundle = docs.bundle(spec)?;
    let hash = Some(crate::trust::content_hash(&bundle));
    let fingerprint = write_sidecar_if_changed(&path, bundle).map_err(|e| {
        syn::Error::new(
            Span::call_site(),
            format!(
                "vespera! macro: failed to write the gzip bundle '{}': {e}",
                path.display()
            ),
        )
    })?;
    prune_superseded(&path, &stem(tag));
    Ok(GzipWrite {
        tokens: bundle_tokens(&path),
        key,
        fingerprint,
        hash,
    })
}

/// A cache hit whose recorded bundle is missing, changed or keyed for other
/// inputs, without the embedded spec to make it from: the hit is treated as a
/// miss, which rebuilds both.
#[derive(Debug)]
pub(super) struct StaleBundle;

/// The bundle tokens of a cache hit: `Ok(None)` when the invocation has no
/// bundle, `Ok(Some(tokens))` when the bundle recorded (`recorded`: key,
/// fingerprint, content hash) under the key recomputed from `spec_hash` still
/// carries its fingerprint or, when that is unknown or changed, its content.
/// Any other bundle is made again from the embedded spec: a build without
/// optimisation, which shares the cache, records none.
///
/// # Errors
///
/// [`StaleBundle`] otherwise.
pub(super) fn load_docs_gzip(
    tag: &str,
    docs: Option<DocsGzip>,
    spec_hash: Option<u64>,
    recorded: (Option<u64>, Option<u64>, Option<u64>),
) -> Result<Option<proc_macro2::TokenStream>, StaleBundle> {
    let Some(docs) = docs else {
        return Ok(None);
    };
    let spec_hash = spec_hash.ok_or(StaleBundle)?;
    let key = docs.key(spec_hash);
    let path = bundle_path(tag, key);
    let (recorded_key, fingerprint, hash) = recorded;
    let intact = recorded_key == Some(key)
        && (fingerprint_holds(&path, fingerprint) || {
            note_fallback();
            hash.is_some() && crate::trust::file_content_hash(&path) == hash
        });
    if intact {
        return Ok(Some(bundle_tokens(&path)));
    }
    note_fallback();
    let spec = std::fs::read_to_string(embed_spec_path(tag, spec_hash)).ok();
    let spec = spec.filter(|spec| hash_str(spec) == spec_hash);
    let spec = spec.ok_or(StaleBundle)?;
    let written = write_docs_gzip(tag, docs, &spec, spec_hash, &PreviousOutputs::default());
    written.map_or(Err(StaleBundle), |written| Ok(Some(written.tokens)))
}

#[cfg(test)]
mod tests;
