//! The per-file summaries of the cron walk, kept on disk between rustc runs.
//!
//! Every `vespera!` / `export_app!` expansion walks the crate's module tree,
//! cache hits included, and a fresh rustc process would read and parse every
//! file of it again. The walk itself (crate roots, `mod` probes, `#[path]`
//! resolution, the `use` index) is cheap and always re-run; only the
//! [`FileSummary`] of each file — a pure function of that file's content, the
//! compiler's arguments (`--cfg feature`, `--extern`) and the macro build — is
//! persisted to `target/vespera/cron-<crate tag>.cache`, keyed by the file's
//! metadata fingerprint (mtime + size, the trust model of every other build
//! cache here).
//!
//! Why a reused summary is never stale: an edited file has a new fingerprint
//! and is summarised again; a new, deleted or retargeted (`#[path]`) module is
//! found by the live walk, which only asks for the summaries of the files it
//! reaches; a different argument set or macro build changes [`cache_key`], so
//! the whole file is ignored. The fingerprint is taken before the content is
//! read, so a file edited mid-expansion is recorded with its older
//! fingerprint and summarised again next time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::summary::{FileSummary, file_summary};

/// On-disk layout version of the summary cache.
const FORMAT: u32 = 1;

/// One file's summary as read back (`None`: nothing for the walk in it).
type Stored = (u64, Option<Rc<FileSummary>>);

#[derive(serde::Deserialize)]
struct CacheFile {
    format: u32,
    key: u64,
    entries: HashMap<String, (u64, Option<FileSummary>)>,
}

#[derive(serde::Serialize)]
struct CacheFileRef<'a> {
    format: u32,
    key: u64,
    entries: HashMap<&'a str, (u64, Option<&'a FileSummary>)>,
}

/// The summaries of one expansion's walk: those read back, and those it used.
struct Session {
    path: PathBuf,
    key: u64,
    loaded: HashMap<String, Stored>,
    used: HashMap<String, Stored>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// What a summary depends on besides the file: the macro build and the
/// compiler's arguments (the `--cfg feature` set `cfg_eval` reads, the
/// `--extern` crates the import scope reads).
fn cache_key() -> u64 {
    let mut hasher = super::super::stable_hash::StableHasher::new();
    hasher.write_u32(FORMAT);
    super::super::stable_hash::feed_str(&mut hasher, env!("CARGO_PKG_VERSION"));
    hasher.write_u64(super::super::cache::compute_macro_dev_fingerprint());
    hasher.write_u8(u8::from(cfg!(feature = "cron-tz")));
    for arg in crate::env_access::compiler_args().iter() {
        super::super::stable_hash::feed_str(&mut hasher, arg);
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
                .map(|(name, (fingerprint, summary))| (name, (fingerprint, summary.map(Rc::new))))
                .collect()
        })
        .unwrap_or_default();
    SESSION.with(|session| {
        *session.borrow_mut() = Some(Session {
            path,
            key,
            loaded,
            used: HashMap::new(),
        });
    });
}

/// The summary of `file` (canonical `display`): the stored one while the file
/// keeps its fingerprint, else a fresh one (recorded for the next run).
/// Without a session (no `src_dir`) nothing is stored.
pub(super) fn summary(file: &Path, display: &str) -> Option<Rc<FileSummary>> {
    // The walk asks twice per file (index pass, emit pass): within one
    // expansion the first answer stands, as the content cache's epoch does.
    if let Some(summary) =
        SESSION.with(|session| Some(session.borrow().as_ref()?.used.get(display)?.1.clone()))
    {
        return summary;
    }
    let fingerprint = super::super::cache::path_fingerprint(file);
    let stored = SESSION.with(|session| {
        let session = session.borrow();
        let (stored_fingerprint, summary) = session.as_ref()?.loaded.get(display)?;
        (Some(*stored_fingerprint) == fingerprint).then(|| summary.clone())
    });
    let summary = stored.unwrap_or_else(|| file_summary(file));
    if let Some(fingerprint) = fingerprint {
        SESSION.with(|session| {
            if let Some(session) = session.borrow_mut().as_mut() {
                session
                    .used
                    .insert(display.to_owned(), (fingerprint, summary.clone()));
            }
        });
    }
    summary
}

/// End the walk: store its summaries when they differ from those read back
/// (best-effort, like every build cache: a failed write costs a re-parse).
pub(super) fn finish() {
    let Some(session) = SESSION.with(|session| session.borrow_mut().take()) else {
        return;
    };
    let unchanged = session.used.len() == session.loaded.len()
        && session.used.iter().all(|(name, (fingerprint, _))| {
            session
                .loaded
                .get(name)
                .is_some_and(|(loaded, _)| loaded == fingerprint)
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
            .map(|(name, (fingerprint, summary))| {
                (name.as_str(), (*fingerprint, summary.as_deref()))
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
