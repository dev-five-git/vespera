//! The scan-marker pre-filter of the cron walk, remembered per file between
//! rustc runs.
//!
//! `has_scan_marker` decides whether a crate can hold cron jobs at all, and a
//! crate without any reads every `src` file for it on each `vespera!` /
//! `export_app!` expansion, because no summary record exists for it. Here each
//! file's verdict is kept in `target/vespera/cron-marks-<crate tag>.cache` with
//! the file's fingerprint (when `crate::trust` lets its metadata stand in for
//! the content) and its content hash, the same rule as the summary cache. A
//! warm expansion therefore stats the files and reads only those that changed.
//!
//! The record is keyed by its format and the macro build (its version, and the
//! source fingerprint of a macro built from a checkout): the verdict is a pure
//! function of the file's content and the marker rule, which the macro build
//! carries. The version is part of the key because a packaged macro has no
//! source fingerprint: a release that changed the rule would otherwise trust
//! the "no marker" verdicts of the one before it, and skip the cron walk of a
//! crate whose jobs only the new rule sees.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use vespera_core::record::from_text;

use crate::schema_macro::file_cache::{self, FileFingerprint, Parts};

/// On-disk layout version of the marks record.
const FORMAT: u32 = 1;

/// One file's entry: its fingerprint parts while they can be trusted, its
/// content hash and whether it carries the marker.
type Mark = (Option<Parts>, u64, bool);

struct MarksFile {
    format: u32,
    key: u64,
    entries: HashMap<String, Mark>,
}

vespera_core::record!(MarksFile {
    format: "format" required,
    key: "key" required,
    entries: "entries" required,
});

/// The record of the crate whose sources are in `src_dir` (its manifest's
/// target directory, as the summary cache places its own record).
pub(super) fn record_path(src_dir: &Path) -> PathBuf {
    let manifest = src_dir.parent().unwrap_or(src_dir);
    super::super::path_utils::find_target_dir(manifest)
        .join("vespera")
        .join(format!(
            "cron-marks-{}.cache",
            super::super::path_utils::current_crate_tag()
        ))
}

fn key() -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = super::super::stable_hash::StableHasher::new();
    hasher.write_u32(FORMAT);
    super::super::stable_hash::feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    hasher.write_u64(super::super::macro_dev::fingerprint());
    hasher.finish()
}

/// Whether any `.rs` file under `src_dir` has its content marked by `marks`
/// (the first marked one ends the scan). A file's verdict is taken from the
/// record while its fingerprint holds, else from its content: read only when
/// its hash differs from the recorded one, or when nothing is recorded for it.
/// The entries of other directories stay in the record while their files are
/// there: a call site outside `src/` has its own directory scanned after
/// `src/`.
pub(super) fn any_marked(src_dir: &Path, marks: impl Fn(&str) -> bool) -> bool {
    let path = record_path(src_dir);
    let key = key();
    let content_mode = crate::trust::verify_content();
    let loaded = read_record(&path, key);
    let mut used: HashMap<String, Mark> = loaded
        .iter()
        .filter(|(name, _)| {
            let file = Path::new(name);
            !file.starts_with(src_dir) && file_cache::is_file(file)
        })
        .map(|(name, mark)| (name.clone(), *mark))
        .collect();
    let mut found = false;
    for file in file_cache::list_rs_files(src_dir).iter() {
        let display = file.display().to_string();
        let fingerprint = file_cache::get_file_fingerprint(file);
        let stored = loaded.get(&display);
        // The record is trusted only when its fingerprint is known and still the
        // file's (never under content verification).
        let trusted = stored
            .filter(|_| !content_mode)
            .and_then(|(parts, hash, marked)| {
                let recorded = parts.and_then(FileFingerprint::from_parts)?;
                (fingerprint == Some(recorded)).then_some((*parts, *hash, *marked))
            });
        let entry = if let Some(entry) = trusted {
            entry
        } else {
            let Some(hash) = file_cache::content_hash(file) else {
                continue;
            };
            let marked = match stored {
                Some((_, recorded, marked)) if *recorded == hash => *marked,
                _ => file_cache::get_file_content(file).is_some_and(|content| marks(&content)),
            };
            (parts_of(fingerprint, content_mode), hash, marked)
        };
        found = entry.2;
        used.insert(display, entry);
        if found {
            break;
        }
    }
    if used != loaded {
        write_record(&path, key, &used);
    }
    found
}

/// The parts to record for a file that reads `fingerprint`: only when its
/// metadata can be trusted (not racy, not under `VESPERA_CACHE_VERIFY=content`).
fn parts_of(fingerprint: Option<FileFingerprint>, content_mode: bool) -> Option<Parts> {
    let fingerprint = fingerprint?;
    (!content_mode && !fingerprint.racy(file_cache::read_floor()))
        .then(|| fingerprint.to_parts())
        .flatten()
}

/// The record at `path` when it is of `key` and this format; empty otherwise
/// (a miss reads every file once, then records them).
fn read_record(path: &Path, key: u64) -> HashMap<String, Mark> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| from_text::<MarksFile>(&text).ok())
        .filter(|file| file.format == FORMAT && file.key == key)
        .map(|file| file.entries)
        .unwrap_or_default()
}

/// Write the record (best-effort: a failed write costs a re-read next time).
pub(super) fn write_record(path: &Path, key: u64, entries: &HashMap<String, Mark>) {
    let file = MarksFile {
        format: FORMAT,
        key,
        entries: entries.clone(),
    };
    if let (Ok(json), Some(parent)) = (super::super::json::to_string(&file), path.parent()) {
        let _ = std::fs::create_dir_all(parent);
        let _ = super::super::sidecar_write::write_atomic(path, json);
    }
}
