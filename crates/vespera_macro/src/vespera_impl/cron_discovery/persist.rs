//! The per-file summaries of the cron walk, kept on disk between rustc runs.
//!
//! Every `vespera!` / `export_app!` expansion walks the crate's module tree,
//! cache hits included, and a fresh rustc process would read and parse every
//! file of it again. The walk itself (crate roots, `mod` probes, `#[path]`
//! resolution, the `use` index) is cheap and always re-run; only the
//! [`FileSummary`] of each file — a pure function of that file's content, the
//! compiler arguments it reads (the `--cfg` set, the `--extern` crate names)
//! and the macro build — is persisted to `target/vespera/cron-<crate tag>.cache`
//! with the file's metadata fingerprint and content hash.
//!
//! Why a reused summary is never stale: a file is compared by its fingerprint
//! while that can be trusted and by its content hash otherwise (`crate::trust`:
//! a file modified within the racy window of the read keeps an unknown
//! fingerprint, a fingerprint that changed without the content is verified by
//! the hash, `VESPERA_CACHE_VERIFY=content` hashes every file), so an edited
//! file is summarised again; a new, deleted or retargeted (`#[path]`) module is
//! found by the live walk, which only asks for the summaries of the files it
//! reaches; a different argument set or macro build changes [`cache_key`], so
//! the whole file is ignored. The fingerprint is taken before the content is
//! read, so a file edited mid-expansion is recorded with its older
//! fingerprint and verified by content next time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::schema_macro::file_cache::{self, FileFingerprint, Parts};

use super::summary::{FileSummary, file_summary};

/// On-disk layout version of the summary cache.
const FORMAT: u32 = 2;

/// One file's entry: its fingerprint parts while its metadata could be
/// trusted (`None`: unknown, the hash decides), its content hash and its
/// summary (`None`: nothing for the walk in it).
type Stored = (Option<Parts>, u64, Option<Rc<FileSummary>>);

#[derive(serde::Deserialize)]
struct CacheFile {
    format: u32,
    key: u64,
    entries: HashMap<String, (Option<Parts>, u64, Option<FileSummary>)>,
}

#[derive(serde::Serialize)]
struct CacheFileRef<'a> {
    format: u32,
    key: u64,
    entries: HashMap<&'a str, (Option<Parts>, u64, Option<&'a FileSummary>)>,
}

/// The summaries of one expansion's walk: those read back, and those it used.
struct Session {
    path: PathBuf,
    key: u64,
    /// `VESPERA_CACHE_VERIFY=content`: no fingerprint is trusted.
    content_mode: bool,
    loaded: HashMap<String, Stored>,
    used: HashMap<String, Stored>,
}

impl Session {
    /// The parts to record for a file that reads `fingerprint`: only when its
    /// metadata can be trusted.
    fn parts(&self, fingerprint: FileFingerprint) -> Option<Parts> {
        (!self.content_mode && !fingerprint.racy(file_cache::read_floor()))
            .then(|| fingerprint.to_parts())
            .flatten()
    }

    /// The entry stored for `display` while `file` (reading `fingerprint`)
    /// still is the file it was computed from, restamped when only its
    /// content could tell.
    fn reusable(&self, file: &Path, display: &str, fingerprint: FileFingerprint) -> Option<Stored> {
        let (parts, hash, summary) = self.loaded.get(display)?;
        if !self.content_mode && parts.and_then(FileFingerprint::from_parts) == Some(fingerprint) {
            return Some((*parts, *hash, summary.clone()));
        }
        // The bytes on disk, not a content this process cached under the
        // same fingerprint.
        super::super::profile::bump(super::super::profile::Counter::ContentVerify);
        (crate::trust::file_content_hash(file) == Some(*hash))
            .then(|| (self.parts(fingerprint), *hash, summary.clone()))
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// What a summary depends on besides the file: the macro build and the
/// compiler arguments the walk reads — the `--cfg` set (`cfg_eval`), whether
/// it runs inside rustc at all and for which crate and harness
/// (`--crate-name`, `--test`), and the names of the `--extern` crates (the
/// import scope). The rest of the command line (`--emit`, `-C metadata`,
/// `--out-dir`, the `--extern` paths) differs between `cargo check` and
/// `cargo build` without changing a summary, so it is left out: alternating
/// the two no longer discards the whole cache.
fn cache_key() -> u64 {
    use super::super::stable_hash::feed_str;
    let mut hasher = super::super::stable_hash::StableHasher::new();
    hasher.write_u32(FORMAT);
    feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    hasher.write_u64(super::super::cache::compute_macro_dev_fingerprint());
    hasher.write_u8(u8::from(cfg!(feature = "cron-tz")));
    let args = crate::env_access::compiler_args();
    hasher.write_u8(u8::from(args.iter().any(|arg| arg == "--test")));
    for pair in args.windows(2) {
        if pair[0] == "--cfg" || pair[0] == "--crate-name" {
            feed_str(&mut hasher, &pair[0]);
            feed_str(&mut hasher, &pair[1]);
        }
    }
    let mut externs: Vec<(String, String)> = super::super::merge_lookup::extern_crates()
        .into_iter()
        .collect();
    externs.sort_unstable();
    for (name, krate) in &externs {
        feed_str(&mut hasher, name);
        feed_str(&mut hasher, krate);
    }
    hasher.finish()
}

/// Start a walk that reuses (and refreshes) the summaries stored for the
/// crate whose sources are in `src_dir`.
pub(super) fn begin(src_dir: &Path) {
    let manifest = src_dir.parent().unwrap_or(src_dir);
    let path = super::super::path_utils::find_target_dir(manifest)
        .join("vespera")
        .join(format!(
            "cron-{}.cache",
            super::super::path_utils::current_crate_tag()
        ));
    let key = cache_key();
    let loaded = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
        .filter(|file| file.format == FORMAT && file.key == key)
        .map(|file| {
            file.entries
                .into_iter()
                .map(|(name, (parts, hash, summary))| (name, (parts, hash, summary.map(Rc::new))))
                .collect()
        })
        .unwrap_or_default();
    SESSION.with(|session| {
        *session.borrow_mut() = Some(Session {
            path,
            key,
            content_mode: crate::trust::verify_content(),
            loaded,
            used: HashMap::new(),
        });
    });
}

/// The summary of `file` (canonical `display`): the stored one while the file
/// is the one it was computed from, else a fresh one (recorded for the next
/// run). Without a session (no `src_dir`) nothing is stored.
pub(super) fn summary(file: &Path, display: &str) -> Option<Rc<FileSummary>> {
    // The walk asks twice per file (index pass, emit pass): within one
    // expansion the first answer stands, as the content cache's epoch does.
    if let Some(summary) =
        SESSION.with(|session| Some(session.borrow().as_ref()?.used.get(display)?.2.clone()))
    {
        return summary;
    }
    // The fingerprint first, the content after (see the module docs).
    let fingerprint = file_cache::get_file_fingerprint(file);
    let reused = fingerprint.and_then(|fingerprint| {
        SESSION.with(|session| {
            session
                .borrow()
                .as_ref()?
                .reusable(file, display, fingerprint)
        })
    });
    let entry = reused.or_else(|| {
        let summary = file_summary(file);
        // A file that cannot be read (or stat-ed) is not recorded.
        let hash = file_cache::content_hash(file)?;
        let parts = SESSION.with(|session| session.borrow().as_ref()?.parts(fingerprint?));
        Some((parts, hash, summary))
    });
    let Some(entry) = entry else {
        return file_summary(file);
    };
    let summary = entry.2.clone();
    SESSION.with(|session| {
        if let Some(session) = session.borrow_mut().as_mut() {
            session.used.insert(display.to_owned(), entry);
        }
    });
    summary
}

/// End the walk: store its summaries when they differ from those read back
/// (best-effort, like every build cache: a failed write costs a re-parse).
pub(super) fn finish() {
    let Some(session) = SESSION.with(|session| session.borrow_mut().take()) else {
        return;
    };
    let unchanged = session.used.len() == session.loaded.len()
        && session.used.iter().all(|(name, (parts, hash, _))| {
            session
                .loaded
                .get(name)
                .is_some_and(|(loaded, loaded_hash, _)| loaded == parts && loaded_hash == hash)
        });
    if unchanged {
        return;
    }
    let file = CacheFileRef {
        format: FORMAT,
        key: session.key,
        entries: session
            .used
            .iter()
            .map(|(name, (parts, hash, summary))| {
                (name.as_str(), (*parts, *hash, summary.as_deref()))
            })
            .collect(),
    };
    if let Ok(json) = serde_json::to_string(&file) {
        if let Some(parent) = session.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = super::super::sidecar_write::write_atomic(&session.path, &json);
    }
}
