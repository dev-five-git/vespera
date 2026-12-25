//! The test-only verdicts and the route folder's `mod` table of the route-cache
//! key, kept on disk between rustc runs.
//!
//! The storage part of the cache key (`cache::storage_hash`) folds in what the
//! document reads off the position of each stored type and every test-only
//! verdict it depends on (`collector::test_scope::verdict_hash`), the hash of
//! the route folder's `mod` table (`collector::module_table_hash`), how the type
//! names several documented types share resolve
//! (`openapi_generator::shared_ident_key`) and the alias-expanded signatures of
//! the files a handler is documented off that no `#[route]` stored
//! (`collector::documented_off_file`, `route_impl::unstored_signatures`). They
//! read most files of the crate, so an expansion that changed none of them takes
//! the hash off its record. One that did computes it again, from a walk over
//! each file's text (`collector::item_scan`): the usual edit leaves its value as
//! it was.
//!
//! Their combined hash is persisted to `<cache file>.verdicts` with what it was
//! computed from:
//!
//! - the key: the stored types' identities, the stored handlers with their
//!   files, the route folder and the files scanned in it, the manifest and
//!   working directories, the cfg feature set and the macro build
//!   ([`record_key`]);
//! - every file it read, with that file's fingerprint and content hash (a
//!   missing file as missing), every directory listing it read, and every path
//!   it canonicalized with the answer (the inputs `file_cache` recorded for
//!   it, whether it read them itself or was served a value that had).
//!
//! A later expansion reuses the hash only when the key is equal and every input
//! still reads the same. A file is compared by its fingerprint while that can
//! be trusted, by its content hash otherwise (`crate::trust`: a file modified
//! within the racy window of the read, a fingerprint that changed without the
//! content, `VESPERA_CACHE_VERIFY=content`); a record verified by content is
//! rewritten with the fingerprints it can trust now. Anything else recomputes
//! the hash and rewrites the record. An input the computation compared by value
//! (`derived_cutoff`: the alias names an unstored handler's expansion reads off
//! every source file, in a crate whose `vespera!` is expanded before a route
//! module this build documents) is recorded as the file that value was derived
//! from (`Deps::plain_by_file`): a later process cannot compare the value, and
//! the file reading the same implies it. Leaving such a hash unrecorded made
//! every expansion of that crate compute it again, a cache hit included. An
//! input `file_cache` cannot express as plain data at all (a group) still
//! leaves the hash unrecorded.

use crate::gather::Gather as _;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use vespera_core::record::from_text;

use crate::metadata::StructMetadata;
use crate::route_impl::StoredRouteInfo;
use crate::schema_macro::file_cache::{self, FileFingerprint, Parts, PlainDep, profile};

use super::stable_hash::{StableHasher, feed_opt_str, feed_str};

/// On-disk layout version of the record.
const FORMAT: u32 = 3;

/// What the record keeps of a file that existed: its fingerprint parts when
/// its metadata could be trusted (`None`: unknown, the hash decides) and its
/// content hash (`None`: nothing to read, a directory).
type FileStamp = (Option<Parts>, Option<u64>);

/// A file input: its path and stamp (`None`: missing).
type FileInput = (PathBuf, Option<FileStamp>);

struct Record {
    format: u32,
    key: u64,
    value: u64,
    files: Vec<FileInput>,
    dirs: Vec<(PathBuf, u64)>,
    canonical: Vec<(PathBuf, Option<PathBuf>)>,
}

vespera_core::record!(Record {
    format: "format" required,
    key: "key" required,
    value: "value" required,
    files: "files" required,
    dirs: "dirs" required,
    canonical: "canonical" required,
});

/// How a record's inputs read now.
#[derive(Debug, PartialEq, Eq)]
enum Inputs {
    /// Every one by its recorded metadata.
    Unchanged,
    /// Some only by their content: the stamps to record instead.
    Verified(Vec<FileInput>),
    /// One reads differently.
    Changed,
}

/// The stamp to record for a file that reads `fingerprint` with content
/// `hash`: its metadata only when it can be trusted.
fn stamp(fingerprint: FileFingerprint, hash: Option<u64>, content_mode: bool) -> FileStamp {
    let trusted = !content_mode && !fingerprint.racy(file_cache::read_floor());
    (trusted.then(|| fingerprint.to_parts()).flatten(), hash)
}

impl Record {
    /// Whether every input still reads the same (read through the file
    /// cache, so the stats are shared with whatever this expansion reads
    /// later).
    fn inputs(&self) -> Inputs {
        let content_mode = crate::trust::verify_content();
        let mut verified = false;
        let mut files = Vec::with_capacity(self.files.len());
        for (path, recorded) in &self.files {
            let current = file_cache::get_file_fingerprint(path);
            let stamp = match (recorded, current) {
                (None, None) => None,
                (Some((parts, hash)), Some(current)) => {
                    let by_metadata = !content_mode
                        && parts.and_then(FileFingerprint::from_parts) == Some(current);
                    if by_metadata {
                        Some((*parts, *hash))
                    } else if hash.is_some() && crate::trust::file_content_hash(path) == *hash {
                        verified = true;
                        Some(stamp(current, *hash, content_mode))
                    } else {
                        return Inputs::Changed;
                    }
                }
                _ => return Inputs::Changed,
            };
            files.push((path.clone(), stamp));
        }
        let others: Vec<PlainDep> = self
            .dirs
            .iter()
            .map(|(path, listing)| PlainDep::Dir(path.clone(), *listing))
            .chain(
                self.canonical
                    .iter()
                    .map(|(path, canonical)| PlainDep::Canonical(path.clone(), canonical.clone())),
            )
            .into_list();
        if !file_cache::plain_still_valid(&others) {
            return Inputs::Changed;
        }
        // Rewritten only when a stamp differs (a file still racy keeps its
        // unknown fingerprint: nothing to write).
        if verified && files != self.files {
            Inputs::Verified(files)
        } else {
            Inputs::Unchanged
        }
    }
}

/// Write `record` to `record_path` (best-effort: a failed write costs a
/// recomputation). Atomic: the lib, bin and test builds of one package expand
/// the same invocation in parallel, and two plain writes can interleave into a
/// file that parses as neither.
fn write_record(record_path: &Path, record: &Record) {
    if let Ok(json) = super::json::to_string(record) {
        if let Some(parent) = record_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = super::sidecar_write::replace_record(record_path, json);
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
    scanned: &[(PathBuf, u64)],
) -> u64 {
    let route_files: Vec<&Path> = scanned.iter().map(|(file, _)| file.as_path()).into_list();
    let key = record_key(schema_storage, route_storage, folder_path, &route_files);
    // One parse: a record of this key is the usual case (every cache hit), and
    // a check of the key before it would read the text twice for it.
    let stored = std::fs::read_to_string(record_path)
        .ok()
        .and_then(|text| from_text::<Record>(&text).ok())
        .filter(|record| record.format == FORMAT && record.key == key);
    if let Some(mut record) = stored {
        let inputs = record.inputs();
        if inputs != Inputs::Changed {
            profile::bump(profile::Counter::PersistedHit);
            if let Inputs::Verified(files) = inputs {
                record.files = files;
                write_record(record_path, &record);
            }
            return record.value;
        }
    }
    profile::bump(profile::Counter::PersistedMiss);
    let (value, deps) =
        file_cache::tracked(|| compute(schema_storage, route_storage, folder_path, &route_files));
    let inputs = deps.plain_by_file();
    if let Some(record) = inputs.and_then(|deps| record_of(key, value, &deps)) {
        write_record(record_path, &record);
    }
    value
}

/// The verdict hash and the module-table hash, combined.
fn compute(
    schema_storage: &std::collections::HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_path: &Path,
    route_files: &[&Path],
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    crate::collector::test_scope::verdict_hash(schema_storage, route_storage).hash(&mut hasher);
    crate::collector::module_table_hash(folder_path, route_files).hash(&mut hasher);
    // A type name several documented types share is resolved through the
    // imports of the file that writes it, which no stored definition shows.
    let structs: Vec<&StructMetadata> = schema_storage.values().into_list();
    crate::openapi_generator::shared_ident_key(&structs, Some((route_files, route_storage)))
        .hash(&mut hasher);
    // The handlers no `#[route]` stored are documented off their files, their
    // return-type aliases expanded through definitions outside the route folder.
    // Only a file with such a handler is asked: the alias lookup makes every
    // source file an input of the record (see the module docs).
    for file in crate::collector::documented_off_file(folder_path, route_files, route_storage) {
        let signatures = crate::route_impl::unstored_signatures(file);
        (file, signatures).hash(&mut hasher);
    }
    hasher.finish()
}

/// The record of `value`, read off `deps`; `None` when a file that exists can
/// be recorded neither by metadata nor by content (an unreadable file with a
/// racy or pre-epoch mtime): nothing would ever verify it.
fn record_of(key: u64, value: u64, deps: &[PlainDep]) -> Option<Record> {
    let content_mode = crate::trust::verify_content();
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut canonical = Vec::new();
    for dep in deps {
        match dep {
            PlainDep::File(path, None) => files.push((path.clone(), None)),
            PlainDep::File(path, Some(fingerprint)) => {
                // The content this expansion read under that fingerprint.
                let hash = file_cache::content_hash(path);
                let stamp = stamp(*fingerprint, hash, content_mode);
                if stamp == (None, None) {
                    return None;
                }
                files.push((path.clone(), Some(stamp)));
            }
            PlainDep::Dir(path, listing) => dirs.push((path.clone(), *listing)),
            PlainDep::Canonical(path, answer) => canonical.push((path.clone(), answer.clone())),
        }
    }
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
/// classifies (the stored types' identities, the stored handlers), the route
/// folder, the directories paths are resolved against, the cfg feature
/// set and the macro build.
fn record_key(
    schema_storage: &std::collections::HashMap<String, StructMetadata>,
    route_storage: &[StoredRouteInfo],
    folder_path: &Path,
    route_files: &[&Path],
) -> u64 {
    let mut hasher = StableHasher::new();
    hasher.write_u32(FORMAT);
    feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    hasher.write_u64(super::macro_dev::fingerprint());
    feed_path(&mut hasher, folder_path);
    // The scanned route files: which of them the folder declarers leave
    // unloaded decides whether the crate root is walked for the `mod` table.
    hasher.write_u64(route_files.len() as u64);
    for file in route_files {
        feed_path(&mut hasher, file);
    }
    let manifest = crate::env_access::var("CARGO_MANIFEST_DIR").ok();
    feed_str(&mut hasher, manifest.as_deref().unwrap_or("\u{0}none"));
    // The crate root being compiled declares modules too.
    let root = manifest
        .as_deref()
        .and_then(|dir| crate::collector::test_scope::compiled_root(&Path::new(dir).join("src")));
    feed_path(&mut hasher, root.as_deref().unwrap_or(Path::new("")));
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
    // Which type each identity belongs to is part of the hash too. Sums of a
    // hash per type and per handler: their order does not count.
    let types = schema_storage.iter().fold(0, |sum: u64, (name, meta)| {
        let mut one = StableHasher::new();
        feed_str(&mut one, name);
        feed_opt_str(&mut one, meta.source_identity.as_deref());
        sum.wrapping_add(one.finish())
    });
    hasher.write_u64(types);
    let handlers = route_storage.iter().fold(0, |sum: u64, route| {
        let mut one = StableHasher::new();
        feed_opt_str(&mut one, route.file_path.as_deref());
        feed_str(&mut one, &route.fn_name);
        one.write_u8(u8::from(route.own_test_only));
        sum.wrapping_add(one.finish())
    });
    hasher.write_u64(handlers);
    // The types sharing a Rust name and the definitions naming one (none in
    // the usual crate): which of them a bare use means is part of the hash.
    let structs: Vec<&StructMetadata> = schema_storage.values().into_list();
    for item in crate::openapi_generator::shared_ident_key(&structs, None) {
        feed_str(&mut hasher, &item);
    }
    // So is which modules declare a stored type alike (none in the usual crate).
    for item in crate::schema_impl::variants::all() {
        feed_opt_str(&mut hasher, item.source_identity.as_deref());
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
