//! The test-only verdicts and the route folder's `mod` table of the route-cache
//! key, kept on disk between rustc runs.
//!
//! The storage part of the cache key (`cache::storage_hash`) folds in every
//! test-only verdict the document depends on
//! (`collector::test_scope::verdict_hash`) and the hash of the route folder's
//! `mod` table (`collector::module_table_hash`). Both read most files of the
//! crate: a fresh rustc process parsed every schema file and every declaring
//! file again on each expansion, cache hits included.
//!
//! Their combined hash is persisted to `<cache file>.verdicts` with what it was
//! computed from:
//!
//! - the key: the identities and route files it classifies, the route folder,
//!   the manifest and working directories, the cfg feature set and the macro
//!   build ([`record_key`]);
//! - every file it read with that file's fingerprint (mtime + size, a missing
//!   file as missing), every directory listing it read, and every path it
//!   canonicalized with the answer (the inputs `file_cache` recorded for it).
//!
//! A later expansion reuses the hash only when the key is equal and every input
//! still reads the same: the same trust model as every other build cache here
//! (a same-mtime, same-size edit is the documented limit). Anything else
//! recomputes it and rewrites the record. An input `file_cache` cannot express
//! as plain data leaves the hash unrecorded.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use crate::metadata::StructMetadata;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::{self, FileFingerprint, PlainDep, profile};

use super::stable_hash::{StableHasher, feed_str};

/// On-disk layout version of the record.
const FORMAT: u32 = 1;

/// A file input: its path and fingerprint parts (`None`: missing).
type FileInput = (PathBuf, Option<(u64, u32, u64)>);

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    format: u32,
    key: u64,
    value: u64,
    files: Vec<FileInput>,
    dirs: Vec<(PathBuf, u64)>,
    canonical: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Record {
    /// Whether every input still reads the same (read through the file
    /// cache, so the stats are shared with whatever this expansion reads
    /// later).
    fn inputs_unchanged(&self) -> bool {
        let files = self.files.iter().map(|(path, parts)| {
            parts
                .map(FileFingerprint::from_parts)
                .map_or(Some(None), |fingerprint| fingerprint.map(Some))
                .map(|fingerprint| PlainDep::File(path.clone(), fingerprint))
        });
        let dirs = self
            .dirs
            .iter()
            .map(|(path, listing)| Some(PlainDep::Dir(path.clone(), *listing)));
        let Some(deps) = files.chain(dirs).collect::<Option<Vec<PlainDep>>>() else {
            return false;
        };
        file_cache::plain_still_valid(&deps)
            && self
                .canonical
                .iter()
                .all(|(path, canonical)| file_cache::canonicalize_cached(path) == *canonical)
    }
}

/// The verdict + module-table hash of the storage key: the one recorded at
/// `record_path` while it is current (see the module docs), else computed and
/// recorded there.
pub(super) fn storage_verdicts(
    record_path: &Path,
    schema_storage: &std::collections::HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_path: &Path,
) -> u64 {
    let key = record_key(schema_storage, route_storage, folder_path);
    let stored = std::fs::read(record_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
        .filter(|record| record.format == FORMAT && record.key == key);
    if let Some(record) = &stored
        && record.inputs_unchanged()
    {
        profile::bump(profile::Counter::PersistedHit);
        return record.value;
    }
    profile::bump(profile::Counter::PersistedMiss);
    let ((value, deps), canonical) = file_cache::with_canonical_log(|| {
        file_cache::tracked(|| compute(schema_storage, route_storage, folder_path))
    });
    if let Some(record) = deps
        .plain()
        .and_then(|deps| record_of(key, value, &deps, canonical))
        && let Ok(json) = serde_json::to_string(&record)
    {
        // Plain write: one build variant's file (its tag) has one writer at a
        // time (cargo's build-directory lock), and a torn record does not parse,
        // so it is recomputed. It is no `include_str!` input either.
        if let Some(parent) = record_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(record_path, json);
    }
    value
}

/// The verdict hash and the module-table hash, combined.
fn compute(
    schema_storage: &std::collections::HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_path: &Path,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    crate::collector::test_scope::verdict_hash(schema_storage, route_storage).hash(&mut hasher);
    crate::collector::module_table_hash(folder_path).hash(&mut hasher);
    hasher.finish()
}

/// The record of `value`, read off `deps` and `canonical`; `None` when a
/// fingerprint has no plain form (an mtime before the epoch).
fn record_of(
    key: u64,
    value: u64,
    deps: &[PlainDep],
    mut canonical: Vec<(PathBuf, Option<PathBuf>)>,
) -> Option<Record> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for dep in deps {
        match dep {
            PlainDep::File(path, fingerprint) => {
                let parts = match fingerprint {
                    Some(fingerprint) => Some(fingerprint.to_parts()?),
                    None => None,
                };
                files.push((path.clone(), parts));
            }
            PlainDep::Dir(path, listing) => dirs.push((path.clone(), *listing)),
        }
    }
    canonical.sort();
    canonical.dedup();
    Some(Record {
        format: FORMAT,
        key,
        value,
        files,
        dirs,
        canonical,
    })
}

/// Feed `path` as its OS bytes followed by `0xff` (never in UTF-8 text).
fn feed_path(hasher: &mut StableHasher, path: &Path) {
    hasher.write(path.as_os_str().as_encoded_bytes());
    hasher.write_u8(0xff);
}

/// Everything the hash depends on besides the files it reads: what it
/// classifies (the documented schemas' identities, the stored route files), the
/// route folder, the directories paths are resolved against, the cfg feature
/// set and the macro build.
fn record_key(
    schema_storage: &std::collections::HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_path: &Path,
) -> u64 {
    let mut hasher = StableHasher::new();
    hasher.write_u32(FORMAT);
    feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    hasher.write_u64(super::cache::compute_macro_dev_fingerprint());
    feed_path(&mut hasher, folder_path);
    let manifest = crate::env_access::var("CARGO_MANIFEST_DIR").ok();
    feed_str(&mut hasher, manifest.as_deref().unwrap_or("\u{0}none"));
    feed_path(&mut hasher, &std::env::current_dir().unwrap_or_default());
    match crate::schema_macro::cfg_eval::feature_set() {
        None => hasher.write_u8(0),
        Some(features) => {
            hasher.write_u8(1);
            hasher.write_u64(features.len() as u64);
            for feature in &features {
                feed_str(&mut hasher, feature);
            }
        }
    }
    let mut identities: Vec<&str> = schema_storage
        .values()
        .filter(|schema| schema.include_in_openapi)
        .filter_map(|schema| schema.source_identity.as_deref())
        .collect();
    let mut files: Vec<&str> = route_storage
        .iter()
        .filter_map(|route| route.file_path.as_deref())
        .collect();
    for list in [&mut identities, &mut files] {
        list.sort_unstable();
        list.dedup();
        hasher.write_u64(list.len() as u64);
        for item in list.iter() {
            feed_str(&mut hasher, item);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
