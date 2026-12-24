//! Thread-local cache for file lookups to avoid redundant I/O and parsing.
//!
//! Within a single compilation, multiple `schema_type!` invocations may search
//! for structs in the same files. This module caches:
//! - The list of `.rs` files per source directory
//! - File contents with mtime-based invalidation
//! - Struct definitions per file (struct name → definition string), struct
//!   / FK-column lookups by schema path, and circular-reference
//!   analyses
//!
//! Uses `thread_local!` because `syn::File` (and proc-macro types within it)
//! are not `Send`/`Sync`, and proc-macros run single-threaded anyway.
//! The mtime check handles rust-analyzer's proc-macro server, which may persist
//! across file edits.
//!
//! ## Epoch caching
//!
//! `fs::metadata` costs ~1–10 µs per call. Projects with 100+ source files
//! previously paid that cost on every cache lookup, even on hits.
//!
//! The epoch mechanism amortises this: each file-cache-reaching top-level macro
//! invocation (`#[derive(Schema)]`, `schema!`, `schema_type!`, `vespera!`,
//! `export_app!`, `#[route]` and `#[cron]`) calls [`bump_epoch`] once at
//! entry. Within that epoch, a given path's mtime is fetched from
//! `fs::metadata` **at most once** and stored in `mtime_epoch_cache`.
//! Subsequent lookups for the same path in the same epoch reuse the cached
//! mtime without a syscall. `#[derive(Multipart)]` does not call into this
//! module: it parses only the annotated item tokens, so it is exempt.
//!
//! Across epochs the full mtime check still runs, preserving the existing
//! invalidation semantics (important for rust-analyzer's long-lived server).
//!
//! ## Which host keeps what
//!
//! Everything here is `thread_local!`, so what survives from one expansion to
//! the next depends on whether the host expands on the same thread:
//!
//! * **rustc** expands every macro of a crate on one thread of one process:
//!   the caches live for the whole compilation, and the sources cannot change
//!   meanwhile ([`sources_stable`]), so nothing is revalidated or swept.
//! * **rust-analyzer's proc-macro server** is one long-lived process, but it
//!   runs EACH expansion on a fresh thread (`proc-macro-srv`,
//!   `ProcMacroSrv::expand`: `thread::scope` + `Builder::spawn_scoped`, "so
//!   that thread locals allocation don't accumulate"; checked against
//!   rust-lang/rust-analyzer master of 2026-11-23). Every thread-local cache
//!   of this crate therefore starts empty for each expansion there: an edit
//!   is always seen, nothing accumulates, and the cross-epoch reuse, the
//!   per-epoch revalidation and the sweep (`sweep`) neither help nor cost
//!   anything. What does persist in that
//!   process is `static` state only: the `Shared` tables (bounded,
//!   revalidated per use), the process-wide profile counters and
//!   `macro_storage`'s storages (which is why those are filtered against the
//!   source on every use).
//! * A host that did reuse one thread across expansions (none known today)
//!   is what the epoch revalidation and the sweep are for; they are kept, and
//!   tested, so such a host would be correct and bounded too.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

// Test-only thread-local counter: number of `fs::metadata` calls made on
// this thread. Thread-local so parallel test threads don't interfere with
// each other's counts.
#[cfg(test)]
thread_local! {
    static METADATA_CALL_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// `read_to_string` attempts (the content cache's misses, hit or not).
    static READ_ATTEMPT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Return the test-only `read_to_string` attempt counter for this thread.
#[cfg(test)]
pub fn read_attempt_count() -> usize {
    READ_ATTEMPT_COUNT.with(std::cell::Cell::get)
}

/// Reset the test-only metadata call counter to zero for this thread.
#[cfg(test)]
pub fn reset_metadata_call_count() {
    METADATA_CALL_COUNT.with(|c| c.set(0));
}

/// Return the current value of the test-only metadata call counter for this thread.
#[cfg(test)]
pub fn metadata_call_count() -> usize {
    METADATA_CALL_COUNT.with(std::cell::Cell::get)
}

use super::circular::CircularAnalysis;
use super::file_lookup::collect_rs_files_recursive;
use crate::metadata::StructMetadata;

/// A relation's FK columns: `from` and, when given, `to`.
type FkColumns = (String, Option<String>);

/// The file content cache and its racy-window rule (see the module docs there).
mod contents;
pub use contents::get_file_content_source;
use contents::{ContentEntry, get_file_content_inner};
/// Plain data derived from a file's content, reused while the content is.
mod derived;
/// Phase-4 path-string resolution caches (struct / FK / module-path / circular
/// lookups), split into the `lookups` sidecar to keep this file within the
/// source-size budget. They share the parent `FILE_CACHE` + the
/// `ensure_file_list` / `get_fingerprint_cached` helpers via `super::` but
/// operate on a disjoint set of `FileCache` fields.
mod lookups;
#[cfg(test)]
pub use derived::derived_computes;
pub use derived::derived_cutoff;
pub use derived::{Forced, canonicalize_cached, derived, force_fallback, with_fallback_parse};
/// Line-accurate per-file data, all from one fallback parse.
mod facets;
/// The metadata fingerprint the caches compare.
mod fingerprint;
pub use fingerprint::{FileFingerprint, Parts, content_hash, is_file, read_floor};
/// Tracked values kept beside the crate layout they were read in.
mod per_layout;
/// Process-global profiling counters (`VESPERA_PROFILE=1`).
pub mod profile;
/// A file parse that skips the bodies of top-level functions.
mod shallow;
/// The file data a parallel worker inherits from its caller.
pub mod share;
/// Tracked values shared by every thread of the process.
mod shared;
/// Bounded memory: stale path-keyed entries are dropped periodically.
mod sweep;
/// Results read off several files, reused while none of them changed.
mod tracked;
pub use facets::facet;
pub use lookups::{
    get_circular_analysis, get_fk_column, get_module_path_from_schema_path,
    get_struct_from_schema_path,
};
pub use per_layout::PerLayout;
pub use shared::Shared;
pub use tracked::{Deps, PlainDep, Tracked, TrackedMemo, plain_still_valid, tracked};

/// Cached directory walk for a single `src_dir`.
///
/// `fingerprint` is a SipHash over the sorted `(path, mtime)` pairs of
/// every `.rs` file under the directory. Within the same macro
/// invocation (matched via `last_epoch_validated == cache.epoch`) the
/// entry is trusted without rewalking; across invocations the directory
/// is rewalked once and the fingerprint comparison decides whether the
/// cached `files` stay live.
///
/// Replaces the prior bare `Arc<[PathBuf]>` cache, which silently
/// missed `.rs` files added in long-lived rust-analyzer proc-macro
/// servers.
#[derive(Clone)]
struct DirEntry {
    fingerprint: u64,
    last_epoch_validated: u64,
    files: Arc<[PathBuf]>,
}

/// The crate layout something was looked up in (`None`: no manifest dir).
type Layout = Option<super::crate_layout::CrateLayout>;

#[derive(Clone)]
struct PathLookupEntry<T> {
    value: T,
    /// The crate layout the value was resolved for.
    layout: Layout,
    last_epoch_validated: u64,
    /// Every input the value was computed from (the shared crate group, the
    /// files the probe and the resolution read); it is served again while they
    /// all read the same. Replayed into an enclosing `tracked` computation
    /// whenever the entry is served without a re-read (R23-M1).
    deps: tracked::Deps,
}

/// Internal cache state.
struct FileCache {
    /// Cached `.rs` file lists per source directory with a directory
    /// fingerprint for cross-invocation invalidation.
    ///
    /// See [`DirEntry`] for the invalidation semantics.
    file_lists: HashMap<PathBuf, DirEntry>,

    /// Cached file contents: file path → content version (see [`ContentEntry`]:
    /// the text, the fingerprint it was read under, and its racy-window state).
    ///
    /// `Arc<String>` lets the cache hand out cheap pointer-clones instead of
    /// copying the entire file body on every lookup.
    file_contents: HashMap<PathBuf, ContentEntry>,

    /// Epoch-scoped negative cache for paths without a content: a missing file
    /// (known by its failed `fs::metadata`, never read), a directory, a
    /// non-UTF-8 file. Missing `{module}.rs` / `{module}/mod.rs` candidates
    /// are probed repeatedly during path resolution; a path refused in the
    /// current epoch under the same fingerprint is not read again (the epoch
    /// it was refused in, and the fingerprint it was refused under).
    missing_file_content_epoch: HashMap<PathBuf, (u64, Option<FileFingerprint>)>,

    // NOTE: We CANNOT cache `syn::File` or `syn::ItemStruct` across proc-macro
    // invocations. Both `syn` and `proc_macro2` types contain `proc_macro::Span`
    // and `proc_macro::TokenStream` bridge handles allocated in the current
    // invocation's bridge context. Cloning them in a later invocation panics with
    // "use-after-free in `proc_macro` handle".
    //
    // Instead, `struct_definitions` caches extracted definition *strings* which have
    // no bridge handles and are safe to reuse. For callers needing `syn::File`,
    // `get_parsed_file()` caches the file *content* (safe string) and re-parses
    // per invocation, avoiding redundant disk I/O while staying safe.

    // --- Profiling counters (zero-cost when VESPERA_PROFILE is not set) ---
    /// Number of file content reads from disk (cache miss).
    file_disk_reads: usize,
    /// Number of file content cache hits.
    content_cache_hits: usize,
    /// Number of struct definitions parsed via syn::parse_str.
    struct_parses: usize,
    /// Number of full-file AST parses via syn::parse_file.
    ast_parses: usize,

    // --- Phase 4 caches ---
    /// Circular reference analyses of this epoch (of the process when the
    /// sources are stable): modules → (crate layout, definition, analysis).
    circular_analysis: HashMap<String, Vec<(Layout, String, CircularAnalysis)>>,
    /// Cached struct lookups by schema path plus dependency fingerprint.
    /// `None` values are cached (negative cache) to avoid repeated failed lookups.
    /// `Arc` because `StructMetadata.definition` holds the full struct
    /// source text — cloning it per hit copied kilobytes.
    struct_lookup: HashMap<String, PathLookupEntry<Option<Arc<StructMetadata>>>>,
    /// Cached FK column lookups plus dependency fingerprint.
    fk_column_lookup: HashMap<String, HashMap<String, PathLookupEntry<Option<FkColumns>>>>,
    /// Cached struct definitions from files: file_path → (fingerprint, struct_name → definition_string).
    /// Unlike `syn::File`, strings have no `proc_macro::Span` handles, safe to cache.
    struct_definitions: HashMap<PathBuf, (FileFingerprint, HashMap<String, String>)>,
    /// Cached `CARGO_MANIFEST_DIR` value to avoid repeated `std::env::var`
    /// reads.  Constant within one compilation, but revalidated once per
    /// epoch (see [`get_manifest_dir`]) so a long-lived rust-analyzer
    /// proc-macro server reused across crates picks up the new manifest dir
    /// instead of resolving paths against the previous crate forever.
    manifest_dir: Option<String>,
    /// Epoch [`FileCache::manifest_dir`] was last read in (for the per-epoch
    /// revalidation above).
    manifest_dir_epoch: u64,
    /// The process's current directory and the epoch it was read in (see
    /// [`current_dir`]).
    current_dir: Option<(u64, Arc<Path>)>,

    // --- Phase 4 profiling counters ---
    circular_cache_hits: usize,
    struct_lookup_cache_hits: usize,
    fk_column_cache_hits: usize,
    struct_def_cache_hits: usize,

    // --- Epoch caching ---
    /// Monotonically increasing counter. Bumped once at the start of each
    /// file-cache-reaching top-level macro invocation (`#[derive(Schema)]`,
    /// `schema!`, `schema_type!`, `vespera!`, `export_app!`, `#[route]`,
    /// `#[cron]`).
    epoch: u64,
    /// Per-epoch fingerprint cache: path → (epoch_when_checked, fingerprint_result).
    ///
    /// When the stored epoch equals `self.epoch`, the fingerprint was already
    /// fetched during this invocation and `fs::metadata` is skipped.
    /// When the epoch differs the entry is stale and the syscall runs again.
    mtime_epoch_cache: HashMap<PathBuf, (u64, Option<FileFingerprint>)>,
    /// Set by [`bump_epoch`] (see [`sources_stable`]): a fingerprint / file
    /// list validated in an earlier epoch is still valid.
    sources_stable: bool,
    /// No file read still served on this thread is older than this: the
    /// current epoch began then, or the thread's first one when the sources
    /// are stable (a fingerprint and its content are then kept for the whole
    /// process). The racy-timestamp floor of every record written from them
    /// (see [`read_floor`]).
    read_floor: SystemTime,
}

thread_local! {
    static FILE_CACHE: RefCell<FileCache> = RefCell::new(FileCache {
        file_lists: HashMap::with_capacity(4),
        file_contents: HashMap::with_capacity(32),
        missing_file_content_epoch: HashMap::with_capacity(32),
        file_disk_reads: 0,
        content_cache_hits: 0,
        struct_parses: 0,
        ast_parses: 0,
        circular_analysis: HashMap::with_capacity(16),
        struct_lookup: HashMap::with_capacity(32),
        fk_column_lookup: HashMap::with_capacity(16),
        manifest_dir: None,
        manifest_dir_epoch: 0,
        current_dir: None,
        circular_cache_hits: 0,
        struct_lookup_cache_hits: 0,
        fk_column_cache_hits: 0,
        struct_definitions: HashMap::with_capacity(32),
        struct_def_cache_hits: 0,
        epoch: 0,
        mtime_epoch_cache: HashMap::with_capacity(32),
        sources_stable: false,
        read_floor: SystemTime::now(),
    });
}

/// Advance the per-invocation epoch counter.
///
/// Call this **once** at the start of each file-cache-reaching top-level macro
/// invocation (`#[derive(Schema)]`, `schema!`, `schema_type!`, `vespera!`,
/// `export_app!`, `#[route]`, `#[cron]`). `#[derive(Multipart)]` is exempt
/// because it does not read files through this module. Within a single epoch,
/// `fs::metadata` is called at most once per path; subsequent lookups for the
/// same path reuse the cached mtime without a syscall.
///
/// Across epochs the full mtime check still runs, preserving the existing
/// invalidation semantics for long-lived processes (e.g. rust-analyzer).
pub fn bump_epoch() {
    let stable = sources_stable();
    let epoch = FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.epoch = cache.epoch.wrapping_add(1);
        cache.sources_stable = stable;
        if !stable {
            cache.read_floor = SystemTime::now();
        }
        // Readable only while the sources are (a cycle check reads other
        // models from disk): dropped here, not kept forever.
        if !stable {
            cache.circular_analysis.clear();
        }
        cache.epoch
    });
    sweep::sweep_if_due(epoch, stable);
    if profile_every_epoch() {
        print_profile_summary();
    }
}

/// Whether `VESPERA_PROFILE=epoch` asks for the profile at every epoch bump
/// (the last report of a build then covers the whole crate's expansion).
/// Read once per process outside unit tests.
fn profile_every_epoch() -> bool {
    static EVERY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let compute = || crate::env_access::var("VESPERA_PROFILE").is_ok_and(|value| value == "epoch");
    cfg!(test)
        .then(compute)
        .unwrap_or_else(|| *EVERY.get_or_init(compute))
}

/// Whether the sources cannot change for the rest of this process: the
/// macro runs inside the compiler (`--crate-name` on its command line),
/// not in rust-analyzer's long-lived proc-macro server.  One compilation
/// reads each source file once; the macro itself only ever writes `.json`
/// files, never anything this cache reads.  Then a fingerprint or directory
/// listing is fetched once per process instead of once per invocation.
pub fn sources_stable() -> bool {
    static STABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let compute = || {
        !crate::macro_storage::in_long_lived_server()
            && crate::env_access::compiler_args()
                .iter()
                .any(|arg| arg == "--crate-name")
    };
    if crate::env_access::compiler_args_overridden() {
        return compute();
    }
    *STABLE.get_or_init(compute)
}

/// The current per-invocation epoch (see [`bump_epoch`]), for caches outside
/// this module that must not outlive one macro invocation.
pub fn current_epoch() -> u64 {
    FILE_CACHE.with(|cache| cache.borrow().epoch)
}

/// The current epoch and whether [`sources_stable`] held when it began.
pub fn epoch_and_stability() -> (u64, bool) {
    FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        (cache.epoch, cache.sources_stable)
    })
}

/// The process's current directory (empty when unreadable), read once per
/// epoch: a host may change it between macro invocations (rust-analyzer's
/// proc-macro server sets it per expansion), never during one, so path keys
/// of one invocation share one `current_dir` call instead of one each. The
/// compiler never changes it: one call per process there.
pub fn current_dir() -> Arc<Path> {
    FILE_CACHE.with(|cache| current_dir_inner(&mut cache.borrow_mut()))
}

/// [`current_dir`] against an already-borrowed [`FileCache`].
fn current_dir_inner(cache: &mut FileCache) -> Arc<Path> {
    match &cache.current_dir {
        Some((at, dir)) if *at == cache.epoch || cache.sources_stable => Arc::clone(dir),
        _ => {
            profile::bump(profile::Counter::CurrentDir);
            let dir: Arc<Path> = std::env::current_dir().unwrap_or_default().into();
            cache.current_dir = Some((cache.epoch, Arc::clone(&dir)));
            dir
        }
    }
}

/// `path` from the root of the file system: the name the module tree has for
/// the call-site file, which the compiler spells relative to its current
/// directory.
pub fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    current_dir().join(path)
}

/// The absolute name of a relative `path` (see [`absolute`]), under which the
/// file is read once for both names; `None` for a path that is absolute or
/// cannot be made so (`C:a.rs`, an unreadable current directory).
fn absolute_name(cache: &mut FileCache, path: &Path) -> Option<PathBuf> {
    let absolute = path
        .is_relative()
        .then(|| current_dir_inner(cache).join(path));
    absolute.filter(|path| path.is_absolute())
}

/// Fetch the [`FileFingerprint`] (mtime + byte length) for `path`, using the
/// epoch cache to avoid redundant `fs::metadata` syscalls within a single
/// macro invocation.
///
/// Both fields come from ONE `fs::metadata` call, so adding the length costs
/// no extra syscall over the previous mtime-only fetch. Returns `None` if the
/// file does not exist or its mtime is unavailable.
fn get_fingerprint_cached(cache: &mut FileCache, path: &Path) -> Option<FileFingerprint> {
    let fingerprint = lookup_fingerprint(cache, path);
    // Every file read goes through here: a tracked computation depends on it.
    tracked::record_file(path, fingerprint);
    fingerprint
}

fn lookup_fingerprint(cache: &mut FileCache, path: &Path) -> Option<FileFingerprint> {
    let current_epoch = cache.epoch;
    if let Some(&(entry_epoch, fingerprint)) = cache.mtime_epoch_cache.get(path)
        && (entry_epoch == current_epoch || cache.sources_stable)
    {
        return fingerprint;
    }
    let fingerprint = if let Some(absolute) = absolute_name(cache, path) {
        lookup_fingerprint(cache, &absolute)
    } else {
        #[cfg(test)]
        METADATA_CALL_COUNT.with(|c| c.set(c.get() + 1));
        profile::bump(profile::Counter::Stat);
        let metadata = std::fs::metadata(path);
        if metadata.is_err() {
            // Nothing there to read either (see `contents`).
            cache
                .missing_file_content_epoch
                .insert(path.to_path_buf(), (current_epoch, None));
        }
        metadata.ok().and_then(|meta| FileFingerprint::of(&meta))
    };
    cache
        .mtime_epoch_cache
        .insert(path.to_path_buf(), (current_epoch, fingerprint));
    fingerprint
}

/// Public accessor for a path's [`FileFingerprint`], routed through the shared
/// per-epoch cache.
///
/// Lets callers outside this module (e.g. the `schema_impl` default-function
/// cache) validate their own caches against the SAME mtime+len fingerprint
/// **without an extra `fs::metadata` syscall**: the first lookup this epoch
/// populates the epoch cache, and a subsequent [`get_parsed_file`] /
/// content read for the same path reuses it instead of stat-ing again — the
/// previous code stat'd the file twice (once here, once inside
/// `get_parsed_file`) on every derive carrying `#[serde(default = "fn")]`.
pub fn get_file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    FILE_CACHE.with(|cache| get_fingerprint_cached(&mut cache.borrow_mut(), path))
}

/// Get `CARGO_MANIFEST_DIR` from cache, or read from env and cache.
///
/// Constant within one compilation, so the value is cached and reused for
/// the rest of the epoch — avoiding the 20+ `std::env::var` reads a single
/// `schema_type!` expansion would otherwise make. It is revalidated **once
/// per epoch**, though: a long-lived rust-analyzer proc-macro server can
/// reuse this thread to expand a DIFFERENT crate whose `CARGO_MANIFEST_DIR`
/// differs, and a stale value would resolve every cross-file lookup against
/// the previous crate's `src/`.
pub fn get_manifest_dir() -> Option<String> {
    FILE_CACHE.with(|cache| get_manifest_dir_inner(&mut cache.borrow_mut()))
}

/// [`get_manifest_dir`] against an already-borrowed [`FileCache`].
///
/// **The single reader of `CARGO_MANIFEST_DIR` in this module tree.** It lives
/// in the parent module (not in `lookups`) because a parent cannot see a child
/// module's private items, whereas a child reaches its ancestors' private items
/// through `super::` — so this is the only placement both call sites can share.
/// The `lookups::path_lookup_fingerprint` path previously carried a byte-for-byte
/// copy of this body, which meant the per-epoch revalidation documented above
/// had to be fixed twice or one call path would keep resolving against the
/// previous crate's `src/`.
fn get_manifest_dir_inner(cache: &mut FileCache) -> Option<String> {
    let epoch = cache.epoch;
    // Trust the cached value only within the epoch it was read in.
    if cache.manifest_dir_epoch == epoch
        && let Some(ref dir) = cache.manifest_dir
    {
        return Some(dir.clone());
    }
    let dir = crate::env_access::var("CARGO_MANIFEST_DIR").ok();
    cache.manifest_dir.clone_from(&dir);
    cache.manifest_dir_epoch = epoch;
    dir
}

/// How many files this thread has parsed (full and shallow parses).
#[cfg(test)]
pub fn ast_parse_count() -> usize {
    FILE_CACHE.with(|cache| cache.borrow().ast_parses)
}

/// Get a parsed `syn::File` for the given path.
///
/// Uses the file content cache to avoid redundant disk I/O, then parses with
/// `syn::parse_file` each time. We CANNOT cache `syn::File` across proc-macro
/// invocations because `proc_macro2`/`syn` types contain `proc_macro::TokenStream`
/// bridge handles that become invalid when the invocation that created them ends.
pub fn get_parsed_file(path: &Path) -> Option<syn::File> {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        parse_file_cached(&mut cache, path)
    })
}

/// [`get_parsed_file`] with the bodies of top-level functions skipped (see
/// `shallow`): for callers that read only names, `use` trees and signatures.
pub fn get_shallow_parsed_file(path: &Path) -> Option<syn::File> {
    let content = get_file_content(path)?;
    parse_content_shallow(&content)
}

/// `syn::parse_file` of `content` already read through this cache (a
/// [`derived`] computation's argument), counted with the other AST parses.
pub fn parse_content(content: &str) -> Option<syn::File> {
    FILE_CACHE.with(|cache| cache.borrow_mut().ast_parses += 1);
    profile::bump(profile::Counter::FullParse);
    syn::parse_file(content).ok()
}

/// [`get_shallow_parsed_file`] of `content` already read through this cache,
/// counted with the other AST parses.
pub fn parse_content_shallow(content: &str) -> Option<syn::File> {
    FILE_CACHE.with(|cache| cache.borrow_mut().ast_parses += 1);
    profile::bump(profile::Counter::ShallowParse);
    shallow::parse_shallow(content)
}

/// Every `.rs` file under `dir` (sorted), served from the epoch-validated
/// directory cache shared with the struct lookups.
pub fn list_rs_files(dir: &Path) -> Arc<[PathBuf]> {
    FILE_CACHE.with(|cache| ensure_file_list(&mut cache.borrow_mut(), dir))
}

/// File content through the fingerprint-validated content cache (`None` when
/// the file cannot be read).
pub fn get_file_content(path: &Path) -> Option<Arc<String>> {
    FILE_CACHE.with(|cache| get_file_content_inner(&mut cache.borrow_mut(), path))
}

/// **Reads a file's content through the cache, then parses it in full.**
///
/// Reads file content from the mtime-validated content cache (avoids redundant
/// disk I/O), then calls `syn::parse_file`. Not the only parse of a file in
/// this crate: [`shallow::parse_shallow`] skips top-level fn bodies, and
/// other readers parse their own files (R51-SMB1-L2). The resulting `syn::File` is NOT
/// cached — it must be used and dropped within the current proc-macro invocation.
fn parse_file_cached(cache: &mut FileCache, path: &Path) -> Option<syn::File> {
    let content = get_file_content_inner(cache, path)?;
    cache.ast_parses += 1;
    profile::bump(profile::Counter::FullParse);
    syn::parse_file(&content).ok()
}

/// Walk every `.rs` file under `dir` and fingerprint the sorted PATHS.
///
/// The fingerprint is the FNV-1a 64 ([`crate::trust::content_hash`]) of the
/// paths' encoded bytes in path-sorted order, deterministic across runs and
/// toolchains (it is persisted in verdict records). It changes iff a `.rs`
/// file under `dir` is added, removed or renamed: a listing dependency is the
/// set of files, never their content. A computation that reads a listed file
/// records that file's own fingerprint (and the crate group records every
/// file's), so an edit still invalidates what read the file, while one that
/// only listed it (or read a value derived from it with early cut-off)
/// survives. No `fs::metadata` per listed file.
fn walk_and_fingerprint(dir: &Path) -> (Vec<PathBuf>, u64) {
    let mut files = Vec::new();
    collect_rs_files_recursive(dir, &mut files);
    files.sort();

    let mut listing = Vec::new();
    for file in &files {
        listing.extend_from_slice(file.as_os_str().as_encoded_bytes());
        listing.push(0xff);
    }
    (files, crate::trust::content_hash(&listing))
}

/// Validate (or build) the [`DirEntry`] for `src_dir` and return its file list.
///
/// * Same epoch (`last_epoch_validated == cache.epoch`) → trust cache,
///   no rewalk, no `fs::metadata` calls — pure `Arc::clone`.
/// * New epoch, identical fingerprint → refresh `last_epoch_validated`
///   to suppress further work in the rest of the epoch.
/// * New epoch, different fingerprint → install a fresh `DirEntry`.
fn ensure_file_list(cache: &mut FileCache, src_dir: &Path) -> Arc<[PathBuf]> {
    let files = ensure_file_list_untracked(cache, src_dir);
    if let Some(entry) = cache.file_lists.get(src_dir) {
        tracked::record_dir(src_dir, entry.fingerprint);
    }
    files
}

/// The current listing fingerprint of `dir` (see [`ensure_file_list`]).
fn dir_fingerprint(dir: &Path) -> u64 {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        ensure_file_list(&mut cache, dir);
        cache
            .file_lists
            .get(dir)
            .map_or(0, |entry| entry.fingerprint)
    })
}

fn ensure_file_list_untracked(cache: &mut FileCache, src_dir: &Path) -> Arc<[PathBuf]> {
    let current_epoch = cache.epoch;

    if let Some(entry) = cache.file_lists.get(src_dir)
        && (entry.last_epoch_validated == current_epoch || cache.sources_stable)
    {
        return Arc::clone(&entry.files);
    }

    let (files_vec, fp) = walk_and_fingerprint(src_dir);

    if let Some(entry) = cache.file_lists.get_mut(src_dir)
        && entry.fingerprint == fp
    {
        // Unchanged directory: refresh the validation epoch IN PLACE and
        // hand back a single `Arc::clone`.  The previous code rebuilt the
        // whole `DirEntry` (a `to_path_buf` key allocation) and cloned the
        // `Arc` twice — once for the cache, once to return.
        entry.last_epoch_validated = current_epoch;
        return Arc::clone(&entry.files);
    }

    let files: Arc<[PathBuf]> = files_vec.into();
    cache.file_lists.insert(
        src_dir.to_path_buf(),
        DirEntry {
            fingerprint: fp,
            last_epoch_validated: current_epoch,
            files: Arc::clone(&files),
        },
    );
    files
}

/// Where [`ensure_struct_definitions`] left a file's struct definitions.
#[derive(Debug, PartialEq, Eq)]
enum StructDefs {
    /// In `cache.struct_definitions`, current.
    Cached,
    /// Freshly parsed but not cacheable (the file has no fingerprint); any
    /// stale cache entry was evicted.
    Uncached(HashMap<String, String>),
}

/// Ensure struct definitions are extracted and cached for the given file.
/// On first call, parses the file and caches all struct definitions as strings.
/// On subsequent calls, checks the mtime+len fingerprint to validate cache.
/// `None` when the file cannot be read or parsed.
fn ensure_struct_definitions(cache: &mut FileCache, path: &Path) -> Option<StructDefs> {
    let current_fp = get_fingerprint_cached(cache, path);

    if let Some(fp) = current_fp
        && let Some((cached_fp, _)) = cache.struct_definitions.get(path)
        && *cached_fp == fp
    {
        cache.struct_def_cache_hits += 1;
        return Some(StructDefs::Cached);
    }

    let file_ast = parse_file_cached(cache, path)?;

    // A struct the compiler drops (`#[cfg(any())]`, the inactive one of
    // cfg twins) is no definition; of the rest, the first of a name wins.
    let mut defs = HashMap::new();
    for item in &file_ast.items {
        if let syn::Item::Struct(struct_item) = item
            && !super::cfg_eval::compiled_out(&struct_item.attrs)
        {
            let name = struct_item.ident.to_string();
            defs.entry(name)
                .or_insert_with(|| quote::quote!(#struct_item).to_string());
        }
    }

    let Some(fp) = current_fp else {
        cache.struct_definitions.remove(path);
        return Some(StructDefs::Uncached(defs));
    };
    cache
        .struct_definitions
        .insert(path.to_path_buf(), (fp, defs));
    Some(StructDefs::Cached)
}

/// Get a struct definition string by name from a file, using cached extraction.
///
/// On first call for a file, parses via `syn::parse_file` and caches ALL struct
/// definitions as strings. Subsequent calls for the same file return from cache
/// without re-parsing.
///
/// The cached data contains no `proc_macro::Span` handles,
/// so it's safe to reuse across macro invocations.
pub fn get_struct_definition(path: &Path, struct_name: &str) -> Option<String> {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        match ensure_struct_definitions(&mut cache, path)? {
            StructDefs::Cached => cache
                .struct_definitions
                .get(path)?
                .1
                .get(struct_name)
                .cloned(),
            StructDefs::Uncached(mut defs) => defs.remove(struct_name),
        }
    })
}

/// Parse a struct definition string via `syn::parse_str`.
///
/// NOTE: Results are NOT cached across calls. `syn::ItemStruct` contains
/// `proc_macro::Span` handles that are tied to a specific macro invocation
/// context — caching them causes "use-after-free" panics in the proc_macro bridge.
/// File I/O caching (via `get_struct_definition`) is the primary performance win;
/// definition string parsing is fast (microseconds per struct).
pub fn parse_struct_cached(definition: &str) -> Result<syn::ItemStruct, syn::Error> {
    // Scope the `RefCell` borrow to the counter bump alone: holding it across
    // `syn::parse_str` would make any re-entrant cache access (directly, or from
    // a `Drop` running during the parse) panic with `BorrowMutError` inside a
    // proc macro.
    FILE_CACHE.with(|cache| cache.borrow_mut().struct_parses += 1);
    profile::bump(profile::Counter::StructParse);
    syn::parse_str(definition)
}

/// Print profiling summary to stderr if `VESPERA_PROFILE` env var is set.
///
/// Call this at the end of macro execution to output cache statistics.
/// Silent by default — only outputs when `VESPERA_PROFILE=1`.
pub fn print_profile_summary() {
    if let Some(report) = profile_summary_report() {
        eprint!("{report}");
    }
}

/// The text [`print_profile_summary`] writes, one line per counter; `None`
/// when `VESPERA_PROFILE` is unset.
fn profile_summary_report() -> Option<String> {
    if crate::env_access::var("VESPERA_PROFILE").is_err() {
        return None;
    }

    let lines = FILE_CACHE.with(|cache| {
        let cache = cache.borrow();
        [
            "[vespera-profile] File cache stats:".to_string(),
            format!("  epoch: {}", cache.epoch),
            format!(
                "  file I/O: {} disk reads, {} cache hits",
                cache.file_disk_reads, cache.content_cache_hits
            ),
            format!("  struct parses: {}", cache.struct_parses),
            format!("  AST parses: {}", cache.ast_parses),
            format!(
                "  cache entries: {} file lists, {} file contents",
                cache.file_lists.len(),
                cache.file_contents.len()
            ),
            format!(
                "  circular analysis: {} cache hits, {} entries",
                cache.circular_cache_hits,
                cache.circular_analysis.len()
            ),
            format!(
                "  struct lookup: {} cache hits, {} entries",
                cache.struct_lookup_cache_hits,
                cache.struct_lookup.len()
            ),
            format!(
                "  FK column lookup: {} cache hits, {} entries",
                cache.fk_column_cache_hits,
                cache
                    .fk_column_lookup
                    .values()
                    .map(HashMap::len)
                    .sum::<usize>()
            ),
            format!(
                "  struct definitions: {} cache hits, {} entries",
                cache.struct_def_cache_hits,
                cache.struct_definitions.len()
            ),
            retained_line(&cache),
        ]
    });
    let (derived_entries, derived_deps) = derived::retained();
    let (index_modules, index_bytes) = super::module_scope::retained_struct_indexes();
    let lines = lines
        .into_iter()
        .chain([
            format!("  retained derived: {derived_entries} entries, {derived_deps} deps"),
            format!(
                "  retained struct indexes: {index_modules} modules, {index_bytes} definition bytes"
            ),
        ])
        .chain(profile::report_lines());
    Some(lines.fold(String::new(), |mut report, line| {
        report.push_str(&line);
        report.push('\n');
        report
    }))
}

/// What this thread's caches keep alive: content bytes, entry counts and the
/// tracked dependencies stored with the path lookups.
fn retained_line(cache: &FileCache) -> String {
    // A file known by two names (see `absolute_name`) is one text.
    let texts = cache.file_contents.values();
    let texts: HashMap<_, _> = texts
        .map(|entry| (Arc::as_ptr(&entry.content), entry.content.len()))
        .collect();
    let content_bytes: usize = texts.values().sum();
    let definition_bytes: usize = cache
        .struct_definitions
        .values()
        .flat_map(|(_, defs)| defs.values())
        .map(String::len)
        .sum();
    let struct_deps: usize = cache.struct_lookup.values().map(|e| e.deps.count()).sum();
    let fk_deps: usize = cache
        .fk_column_lookup
        .values()
        .flat_map(HashMap::values)
        .map(|e| e.deps.count())
        .sum();
    format!(
        "  retained: {content_bytes} content bytes, {definition_bytes} definition bytes, \
         {struct_deps} struct-lookup deps, {fk_deps} FK-lookup deps, {} fingerprints, \
         {} missing-file entries",
        cache.mtime_epoch_cache.len(),
        cache.missing_file_content_epoch.len()
    )
}

/// Inject a fake struct definition into the cache for testing.
/// Uses the file's real mtime+len fingerprint so `ensure_struct_definitions`
/// won't invalidate the cache.
/// Enables tests to simulate scenarios where `get_struct_definition` succeeds
/// but `parse_struct_cached` fails (defensive code path).
#[cfg(test)]
pub fn inject_struct_definition_for_test(path: &std::path::Path, name: &str, definition: &str) {
    FILE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let fingerprint = std::fs::metadata(path)
            .ok()
            .and_then(|meta| FileFingerprint::of(&meta))
            .unwrap_or(FileFingerprint::stale_for_test(0));
        let entry = cache
            .struct_definitions
            .entry(path.to_path_buf())
            .or_insert_with(|| (fingerprint, HashMap::new()));
        entry.0 = fingerprint;
        entry.1.insert(name.to_string(), definition.to_string());
    });
}

/// Test-only: whether the FK-column lookup cache currently holds an entry
/// for `(schema_path, via_rel)`. Used to assert epoch-scoped invalidation.
#[cfg(test)]
pub fn fk_lookup_contains(schema_path: &str, via_rel: &str) -> bool {
    FILE_CACHE.with(|cache| {
        cache
            .borrow()
            .fk_column_lookup
            .get(schema_path)
            .is_some_and(|by_rel| by_rel.contains_key(via_rel))
    })
}

#[cfg(test)]
mod tests;
