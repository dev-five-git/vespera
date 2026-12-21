//! Crash- and race-safe writes of the files `include_str!` reads.
//!
//! A package's lib, bin and test targets expand the same `vespera!` /
//! `export_app!` in parallel `rustc` processes.  Their specs can differ (e.g.
//! `#[cfg(test)]` routes), so a shared file rewritten in place could be read
//! half-written or with the other target's content.  Three measures prevent
//! it:
//!
//! * **atomic replace** — content goes to a unique temp file first and is
//!   renamed over the target, so a reader sees the old or the new file, never
//!   a torn one;
//! * **content addressing** — `include_str!` targets carry the content hash in
//!   their name, so each expansion embeds exactly the bytes it generated.
//!   Superseded files are pruned once they have been superseded for long
//!   enough that no in-flight compilation can still be about to read them.
//!   The grace period of each file runs from the selection move that
//!   superseded it, which a `<stem>.selected` marker records per file (see
//!   `record_selection`); a later move does not postpone it, and a file
//!   reselected without a move keeps its time;
//! * **per-variant names** — the library, a binary, the `--test` harness and
//!   rust-analyzer get their own file stems (`path_utils::target_variant`),
//!   so pruning only ever removes an older file of the SAME build variant.
//!   Sharing one stem, `cargo test` pruned the library's still-referenced
//!   file once it was ten minutes old (it is never rewritten while its
//!   content is unchanged), and the next `cargo build` failed to read it.
//!
//! A kept file's mtime is deliberately never refreshed: it is an
//! `include_str!` input in cargo's dep-info, and an mtime newer than the
//! build start makes cargo rebuild the crate on every invocation.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How long a superseded content-addressed file is kept for a parallel
/// compilation that may still `include_str!` it.
const PRUNE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Most supersession records a `<stem>.selected` marker keeps. The oldest go
/// first; a file without a record is dated by the later of the marker's mtime
/// from before the current move and the file's own mtime (R73-MR6-L1), which is
/// never too early, so the log stays bounded without a premature prune.
const SUPERSESSION_LOG_LIMIT: usize = 64;

/// Replace `path` with `content` atomically, skipping the write when it
/// already holds exactly that.
pub(super) fn write_atomic(path: &Path, content: impl AsRef<[u8]>) -> io::Result<()> {
    write_atomic_swept(path, content.as_ref(), true)
}

/// [`write_atomic`] of a `<stem>-<16 hex>.json` sidecar or a `<stem>.selected`
/// marker that [`prune_superseded`] of its stem runs after: that scan sweeps
/// its interrupted temp files ([`is_temp_leftover`]), so the write does not
/// scan the directory for them too.
pub(super) fn write_atomic_in_stem(path: &Path, content: impl AsRef<[u8]>) -> io::Result<()> {
    write_atomic_swept(path, content.as_ref(), false)
}

/// Replace a build record (`routes-*.cache`, `*.verdicts`) with `content`
/// atomically: the lib, bin and test builds of one package write the same
/// record in parallel, and two plain writes of different lengths can
/// interleave into a file that is neither. A record is rewritten because it
/// changed, so it is not compared first (nor counted as an output write);
/// best-effort like the record itself (a build that loses the rename to a
/// reader holding the file open recomputes next time).
pub(super) fn replace_record(path: &Path, content: impl AsRef<[u8]>) -> io::Result<()> {
    let file_name = file_name_of(path);
    let installed = install(path, content.as_ref(), &file_name);
    prune_interrupted_temps(path, &file_name);
    installed
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// How many fresh names [`create_temp`] tries when one is already taken.
const TEMP_ATTEMPTS: u32 = 8;

/// Renames [`rename_over`] makes before giving up: a reader that holds the
/// target open (Windows std opens without `FILE_SHARE_DELETE`) fails a rename
/// only for that moment.
const RENAME_ATTEMPTS: u32 = 5;

/// A per-process token in every temp file name, computed once: the process id
/// alone repeats across containers or hosts sharing one target volume, so two
/// rustc processes with the same pid could otherwise pick the same name. The
/// std hasher's random keys and the clock make it differ per process.
fn process_token() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static TOKEN: OnceLock<u64> = OnceLock::new();
    *TOKEN.get_or_init(|| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        hasher.finish()
    })
}

/// Create a new temp file beside `path` (`.<file_name>.<pid>-<token>-<n>.tmp`,
/// see [`is_pid_and_counter`]), exclusively: a name another writer holds is
/// never truncated, the next one is tried.
fn create_temp(path: &Path, file_name: &str) -> io::Result<(PathBuf, std::fs::File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let token = process_token();
    let mut last = None;
    for _ in 0..TEMP_ATTEMPTS {
        let temp = path.with_file_name(format!(
            ".{file_name}.{}-{token:016x}-{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => return Ok((temp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("no free temp file name")))
}

/// `rename(from, to)`, retried briefly: another process may hold `to` open for
/// a moment (see [`RENAME_ATTEMPTS`]). The last failure is returned, so a
/// target that is really not replaceable still fails the write.
fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if attempt >= RENAME_ATTEMPTS => return Err(err),
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10 * u64::from(attempt)));
                attempt += 1;
            }
        }
    }
}

/// Write `content` to a unique temp file beside `path` and rename it over
/// `path`; the temp file never outlives a failure.
fn install(path: &Path, content: &[u8], file_name: &str) -> io::Result<()> {
    let (temp, mut file) = create_temp(path, file_name)?;
    // A partial write (disk full, permissions) must not leave the temp file.
    let written = file.write_all(content);
    drop(file);
    let installed = written.and_then(|()| rename_over(&temp, path));
    if installed.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    installed
}

fn write_atomic_swept(path: &Path, content: &[u8], sweep: bool) -> io::Result<()> {
    if super::openapi_io::content_unchanged(path, content) {
        return Ok(());
    }
    let file_name = file_name_of(path);
    super::profile::bump(super::profile::Counter::FileWrite);
    if let Err(err) = install(path, content, &file_name) {
        // A concurrent writer installed the same bytes first (Windows refuses
        // to replace a file another process holds open).
        if !super::openapi_io::content_unchanged(path, content) {
            return Err(err);
        }
    }
    if sweep {
        prune_interrupted_temps(path, &file_name);
    }
    Ok(())
}

/// Whether `path` is the first target of its kind swept by this process. The
/// sweep of a target runs at most once per process: a record rewritten on
/// every hit would otherwise list its directory on every expansion.
fn first_sweep_of(path: &Path) -> bool {
    static SWEPT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SWEPT
        .get_or_init(Mutex::default)
        .lock()
        .map_or(true, |mut swept| swept.insert(path.to_path_buf()))
}

/// Removes `.<file_name>.<pid>-<token>-<n>.tmp` siblings of `path`: the temp
/// files an interrupted [`write_atomic`] of that same file left behind
/// (R95-MR6-L1). Only ones older than [`PRUNE_AFTER`] go, so a live writer's
/// temp file stays. Once per process per target (see [`first_sweep_of`]).
/// Best-effort, like the rest of the pruning.
fn prune_interrupted_temps(path: &Path, file_name: &str) {
    if !first_sweep_of(path) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path.parent().unwrap_or(Path::new(""))) else {
        return;
    };
    super::profile::bump(super::profile::Counter::ReadDir);
    let prefix = format!(".{file_name}.");
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let leftover = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .is_some_and(is_pid_and_counter);
        // The name decides first: only a leftover's age is read.
        if leftover && is_aged(&entry, now, PRUNE_AFTER) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether `entry` was last modified at least `age` before `now` (one
/// `metadata()` call, counted for `VESPERA_PROFILE`).
fn is_aged(entry: &std::fs::DirEntry, now: SystemTime, age: Duration) -> bool {
    super::profile::bump(super::profile::Counter::EntryStat);
    entry
        .metadata()
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() >= age)
}

/// Extensions of content-addressed sidecars: `.json` for the spec texts the
/// generated code `include_str!`s, `.bin` for binary ones it `include_bytes!`
/// (the docs gzip bundle). A stem only ever uses one of them.
pub(super) const SIDECAR_EXTENSIONS: [&str; 2] = [".json", ".bin"];

/// `<dir>/<stem>-<hash>.json`, the content-addressed name for `content`.
pub(super) fn content_addressed(dir: &Path, stem: &str, hash: u64) -> PathBuf {
    dir.join(format!("{stem}-{hash:016x}.json"))
}

/// `<dir>/<stem>-<hash>.bin`: [`content_addressed`] for binary content.
pub(super) fn content_addressed_bin(dir: &Path, stem: &str, hash: u64) -> PathBuf {
    dir.join(format!("{stem}-{hash:016x}.bin"))
}

/// `name` without its [`SIDECAR_EXTENSIONS`] suffix, if it has one.
pub(super) fn strip_sidecar_extension(name: &str) -> Option<&str> {
    SIDECAR_EXTENSIONS
        .iter()
        .find_map(|extension| name.strip_suffix(extension))
}

/// Remove `<stem>-<16 hex>.json` / `.bin` siblings of `keep` that have been superseded
/// for at least [`PRUNE_AFTER`] (the age runs from the supersession time in the
/// marker, not from the file's creation). Best-effort: failures only leave a
/// stale file behind.
pub(super) fn prune_superseded(keep: &Path, stem: &str) {
    prune_superseded_older_than(keep, stem, PRUNE_AFTER);
}

/// The `<stem>.selected` marker. Its first line names the file `stem` last
/// selected. Each later line `<file> <unix secs>` records when `<file>` was
/// superseded by a selection move. A marker holding only a name (the format
/// before the log) has no such lines.
///
/// A move to `keep` appends the superseded file's record and drops the records
/// of `keep` itself (it is selected now). Rewritten only when the selection
/// moves: a kept file reselected without a move keeps the time it was
/// superseded at, not the reselection.
///
/// `None` when the marker could not be brought up to date: the supersession
/// times would then be unknown, so the caller prunes nothing this round.
/// Otherwise the marker's text as it now stands.
fn record_selection(dir: &Path, stem: &str, keep: &Path) -> Option<String> {
    let marker = dir.join(format!("{stem}.selected"));
    let name = keep
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let previous = std::fs::read_to_string(&marker).unwrap_or_default();
    let mut lines = previous.lines();
    let current = lines.next().unwrap_or_default();
    if current == name {
        return Some(previous);
    }
    let now = unix_secs(SystemTime::now());
    let mut log: Vec<(String, u64)> = lines.filter_map(parse_record).collect();
    log.retain(|(file, _)| *file != name && file != current);
    if !current.is_empty() {
        log.push((current.to_owned(), now));
    }
    let excess = log.len().saturating_sub(SUPERSESSION_LOG_LIMIT);
    log.drain(..excess);
    let mut text = format!("{name}\n");
    for (file, secs) in &log {
        let _ = writeln!(text, "{file} {secs}");
    }
    // Atomic: a reader (or a crash) never sees a truncated record (R52-MR6-L1).
    write_atomic_in_stem(&marker, &text).ok().map(|()| text)
}

/// One `<file> <unix secs>` line of a marker's supersession log.
fn parse_record(line: &str) -> Option<(String, u64)> {
    let (file, secs) = line.rsplit_once(' ')?;
    Some((file.to_owned(), secs.parse().ok()?))
}

/// When each file in the marker's supersession log was superseded. A record
/// whose time the clock cannot represent (a hand-edited or corrupt marker) is
/// left out, so its file is dated like one the log does not name (R50-MR6-L1).
fn supersession_times(marker: &str) -> HashMap<String, SystemTime> {
    marker
        .lines()
        .skip(1)
        .filter_map(parse_record)
        .filter_map(|(file, secs)| Some((file, UNIX_EPOCH.checked_add(Duration::from_secs(secs))?)))
        .collect()
}

fn unix_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn prune_superseded_older_than(keep: &Path, stem: &str, age: Duration) {
    // The marker's mtime BEFORE this selection rewrites it (R49-MR6-L1): the
    // latest move that ran before this call. With no marker yet, this call is
    // the first move, so it is the supersession time of what it replaces.
    let previous_move = keep
        .parent()
        .and_then(|dir| {
            std::fs::metadata(dir.join(format!("{stem}.selected")))
                .and_then(|meta| meta.modified())
                .ok()
        })
        .unwrap_or_else(SystemTime::now);
    let Some((marker, entries)) = keep.parent().and_then(|dir| {
        Some((
            record_selection(dir, stem, keep)?,
            std::fs::read_dir(dir).ok()?,
        ))
    }) else {
        return;
    };
    super::profile::bump(super::profile::Counter::ReadDir);
    let prefix = format!("{stem}-");
    let now = SystemTime::now();
    let times = supersession_times(&marker);
    let sibling = |name: &str| {
        name.strip_prefix(&prefix)
            .and_then(strip_sidecar_extension)
            .is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    // A file the log does not name (an old marker, or a record dropped past
    // the limit) was superseded no later than the latest move before this
    // call, `previous_move`: it is dated by that move, or by its own mtime when
    // that is later, so never too early. Dating it by this call's own rewrite
    // of the marker would keep it forever.
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // The name decides first: an entry of another stem is never stat'ed.
        let stale = if is_temp_leftover(&name, stem) {
            // An interrupted write's temp file is superseded by nothing: only
            // its own age counts, so a live writer's temp file stays.
            is_aged(&entry, now, age)
        } else {
            sibling(&name) && {
                super::profile::bump(super::profile::Counter::EntryStat);
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
                let superseded_at = times
                    .get(&name)
                    .copied()
                    .unwrap_or_else(|| modified.map_or(previous_move, |at| previous_move.max(at)));
                now.duration_since(superseded_at).unwrap_or_default() >= age
            }
        };
        if stale && path != keep {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether `name` is a temp file of `write_atomic` for this stem: one of a
/// `<stem>-<16 hex>.json` sidecar (`.<stem>-<16 hex>.json.<pid>-<token>-<n>.tmp`) or of
/// the `<stem>.selected` marker (`.<stem>.selected.<pid>-<token>-<n>.tmp`, R53-MR6-L1),
/// left behind when the process died between the write and the rename. The
/// temp files of a plain file (the stable `<App>.openapi.json` export, a user
/// `openapi` output) are swept by [`prune_interrupted_temps`] instead, from
/// `write_atomic` of that file.
fn is_temp_leftover(name: &str, stem: &str) -> bool {
    let Some(rest) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(stem))
    else {
        return false;
    };
    if let Some(counter) = rest.strip_prefix(".selected.") {
        return counter.strip_suffix(".tmp").is_some_and(is_pid_and_counter);
    }
    let Some(rest) = rest
        .strip_prefix('-')
        .and_then(|rest| rest.strip_suffix(".tmp"))
    else {
        return false;
    };
    rest.get(..16)
        .is_some_and(|hash| hash.bytes().all(|b| b.is_ascii_hexdigit()))
        && SIDECAR_EXTENSIONS.iter().any(|extension| {
            rest[16..]
                .strip_prefix(extension)
                .is_some_and(|tail| tail.starts_with('.'))
        })
}

/// `<pid>-<token>-<n>` (`process::id()`, the 16-hex [`process_token`] and the
/// counter `create_temp` puts in a temp file name), or the `<pid>-<n>` of the
/// names written before the token existed, which are still ours to sweep.
fn is_pid_and_counter(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match text.split('-').collect::<Vec<_>>().as_slice() {
        [pid, count] => digits(pid) && digits(count),
        [pid, token, count] => {
            digits(pid)
                && digits(count)
                && token.len() == 16
                && token.bytes().all(|b| b.is_ascii_hexdigit())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn atomic_write_replaces_and_skips_identical_content() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("spec.json");
        write_atomic(&path, "one").unwrap();
        write_atomic(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        write_atomic(&path, "two").unwrap();
        // No temp file is left behind.
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn atomic_write_reports_an_unwritable_target() {
        let temp = TempDir::new().unwrap();
        // The parent "directory" is a file: the temp write fails.
        let blocker = temp.path().join("blocker");
        fs::write(&blocker, "").unwrap();
        assert!(write_atomic(&blocker.join("spec.json"), "x").is_err());
        // The target is a directory: the rename fails and is reported.
        let dir_target = temp.path().join("taken");
        fs::create_dir(&dir_target).unwrap();
        fs::write(dir_target.join("inner"), "").unwrap();
        assert!(write_atomic(&dir_target, "x").is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    /// A selection whose marker cannot be written (here the marker path is a
    /// directory) prunes nothing this round: the superseded file is old, but
    /// the supersession time is unknown.
    #[test]
    fn failed_marker_write_skips_the_prune() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let keep = content_addressed(dir, "vespera_spec-app", 1);
        let old = content_addressed(dir, "vespera_spec-app", 2);
        fs::write(&keep, "{}").unwrap();
        fs::write(&old, "{}").unwrap();
        set_age(&old, Duration::from_secs(60 * 60));
        fs::create_dir(dir.join("vespera_spec-app.selected")).unwrap();

        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::ZERO);
        assert!(old.exists());
    }

    #[test]
    fn prune_removes_only_old_superseded_siblings() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let keep = content_addressed(dir, "vespera_spec-app", 1);
        let old = content_addressed(dir, "vespera_spec-app", 2);
        let other_stem = content_addressed(dir, "vespera_spec-app-x", 3);
        for path in [&keep, &old, &other_stem] {
            fs::write(path, "{}").unwrap();
        }
        fs::write(dir.join("vespera_spec-app-short.json"), "{}").unwrap();

        // Fresh files survive the default grace period.
        prune_superseded(&keep, "vespera_spec-app");
        assert!(old.exists());

        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::ZERO);
        assert!(keep.exists());
        assert!(!old.exists());
        assert!(other_stem.exists());
        assert!(dir.join("vespera_spec-app-short.json").exists());

        // A missing directory is a no-op, and so is a lone file with no
        // superseded siblings.
        prune_superseded(&dir.join("missing").join("x.json"), "x");
        let lone = content_addressed(dir, "lone", 9);
        fs::write(&lone, "{}").unwrap();
        prune_superseded(&lone, "lone");
        assert!(lone.exists());
    }

    /// A temp file a process left behind (killed between the write and the
    /// rename) is pruned once it is older than the age; a fresh one (a live
    /// writer) and a temp file of another stem are not this stem's leftovers.
    #[test]
    fn prune_removes_old_interrupted_temp_files_only() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let keep = content_addressed(dir, "vespera_spec-app", 1);
        fs::write(&keep, "{}").unwrap();
        let leftover = dir.join(".vespera_spec-app-0000000000000002.json.123-4.tmp");
        let live = dir.join(".vespera_spec-app-0000000000000003.json.123-5.tmp");
        let other = dir.join(".vespera_spec-app-x-0000000000000004.json.1-1.tmp");
        for path in [&leftover, &live, &other] {
            fs::write(path, "{}").unwrap();
        }
        for path in [&leftover, &other] {
            set_age(path, Duration::from_secs(60 * 60));
        }

        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::from_secs(600));
        assert!(keep.exists());
        assert!(!leftover.exists());
        assert!(live.exists());
        assert!(other.exists());
    }

    /// A binary (`.bin`) stem prunes like a `.json` one: superseded siblings
    /// and old interrupted temp files go, other names stay.
    #[test]
    fn prune_handles_binary_sidecars() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_gzip-app";
        let keep = content_addressed_bin(dir, stem, 1);
        let old = content_addressed_bin(dir, stem, 2);
        let leftover = dir.join(format!(".{stem}-{:016x}.bin.123-4.tmp", 3));
        let not_a_sidecar = dir.join(format!("{stem}-{:016x}.gz", 4));
        let not_a_temp = dir.join(format!(".{stem}-{:016x}.binx.1-2.tmp", 5));
        for path in [&keep, &old, &leftover, &not_a_sidecar, &not_a_temp] {
            fs::write(path, "x").unwrap();
            set_age(path, Duration::from_secs(60 * 60));
        }
        assert_eq!(
            keep.file_name().unwrap(),
            "vespera_gzip-app-0000000000000001.bin"
        );

        prune_superseded_older_than(&keep, stem, Duration::ZERO);
        assert!(keep.exists());
        assert!(!old.exists());
        assert!(!leftover.exists());
        assert!(not_a_sidecar.exists());
        assert!(not_a_temp.exists());
        assert_eq!(strip_sidecar_extension("a.json"), Some("a"));
        assert_eq!(strip_sidecar_extension("a.bin"), Some("a"));
        assert_eq!(strip_sidecar_extension("a.gz"), None);
    }

    /// R53-MR6-L1: the `<stem>.selected` marker is rewritten through
    /// `write_atomic`, so a crash between its write and its rename leaves
    /// `.<stem>.selected.<pid>-<n>.tmp`. An old one is pruned; a fresh one (a
    /// live writer) and the temp of a longer stem's marker are not.
    #[test]
    fn prune_removes_old_interrupted_marker_temp_files_only() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let keep = content_addressed(dir, "vespera_spec-app", 1);
        fs::write(&keep, "{}").unwrap();
        let leftover = dir.join(".vespera_spec-app.selected.123-4.tmp");
        let live = dir.join(".vespera_spec-app.selected.123-5.tmp");
        let other = dir.join(".vespera_spec-app-x.selected.1-1.tmp");
        for path in [&leftover, &live, &other] {
            fs::write(path, "{}").unwrap();
        }
        for path in [&leftover, &other] {
            set_age(path, Duration::from_secs(60 * 60));
        }

        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::from_secs(600));
        assert!(keep.exists());
        assert!(!leftover.exists());
        assert!(live.exists());
        assert!(other.exists());
    }

    /// R95-MR6-L1: a write of a plain file sweeps the temp files an interrupted
    /// write of that same file left behind, once they are older than the grace
    /// period. A fresh one (a live writer) stays, and so does the temp file of
    /// another target. A missing directory is a no-op.
    #[test]
    fn write_atomic_sweeps_old_interrupted_temps_of_its_own_target() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let path = dir.join("App.openapi.json");
        let old = dir.join(".App.openapi.json.123-4.tmp");
        let live = dir.join(".App.openapi.json.123-5.tmp");
        let other_target = dir.join(".Other.openapi.json.1-1.tmp");
        let not_a_counter = dir.join(".App.openapi.json.x.tmp");
        for file in [&old, &live, &other_target, &not_a_counter] {
            fs::write(file, "{}").unwrap();
        }
        set_age(&old, Duration::from_secs(60 * 60));
        set_age(&other_target, Duration::from_secs(60 * 60));
        set_age(&not_a_counter, Duration::from_secs(60 * 60));

        write_atomic(&path, "{}").unwrap();
        assert!(!old.exists());
        assert!(live.exists());
        assert!(other_target.exists());
        assert!(not_a_counter.exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");

        prune_interrupted_temps(
            &dir.join("missing").join("App.openapi.json"),
            "App.openapi.json",
        );
    }

    /// A dot-file of this stem that is neither a sidecar temp nor a marker
    /// temp (no `-<hash>` and no `.selected.` after the stem) is not a
    /// leftover.
    #[test]
    fn other_dot_files_of_the_stem_are_not_temp_leftovers() {
        assert!(!is_temp_leftover(
            ".vespera_spec-app.lock",
            "vespera_spec-app"
        ));
        assert!(!is_temp_leftover(
            ".vespera_spec-app.selected",
            "vespera_spec-app"
        ));
        assert!(is_temp_leftover(
            ".vespera_spec-app.selected.1-2.tmp",
            "vespera_spec-app"
        ));
    }

    fn set_age(path: &Path, ago: Duration) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - ago)
            .unwrap();
    }

    /// Sets when `file` was superseded, in the marker's log, to `ago` before
    /// now (a test's clock).
    fn age_record(marker: &Path, file: &Path, ago: Duration) {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let at = unix_secs(SystemTime::now() - ago);
        let mut text = String::new();
        for line in fs::read_to_string(marker).unwrap().lines() {
            match parse_record(line) {
                Some((record, _)) if record == name => {
                    let _ = writeln!(text, "{record} {at}");
                }
                _ => {
                    let _ = writeln!(text, "{line}");
                }
            }
        }
        fs::write(marker, text).unwrap();
    }

    /// The grace period of a superseded file runs from the selection that
    /// superseded it, not from its own creation: a file written an hour ago,
    /// superseded just now, is kept.
    #[test]
    fn prune_grace_runs_from_supersession_not_creation() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let keep = content_addressed(dir, "vespera_spec-app", 1);
        let old = content_addressed(dir, "vespera_spec-app", 2);
        fs::write(&old, "{}").unwrap();
        set_age(&old, Duration::from_secs(60 * 60));
        fs::write(&keep, "{}").unwrap();

        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::from_secs(10 * 60));
        assert!(old.exists());

        // Once it has been superseded for the whole grace period, it goes.
        set_age(
            &dir.join("vespera_spec-app.selected"),
            Duration::from_secs(60 * 60),
        );
        prune_superseded_older_than(&keep, "vespera_spec-app", Duration::from_secs(10 * 60));
        assert!(!old.exists());
        assert!(keep.exists());
    }

    /// Reselecting a kept file without rewriting it moves the supersession
    /// time of the file it replaced: `b` superseded by `a`'s reselection just
    /// now survives its grace period, though `b` and `a` were both selected
    /// long ago.
    #[test]
    fn reselecting_an_unchanged_file_restarts_the_grace_of_the_one_it_replaced() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let a = content_addressed(dir, stem, 1);
        let b = content_addressed(dir, stem, 2);
        let marker = dir.join("vespera_spec-app.selected");
        let grace = Duration::from_secs(10 * 60);
        fs::write(&a, "{}").unwrap();
        fs::write(&b, "{}").unwrap();

        // `a` selected, then `b` selected (`a` superseded 30 minutes ago).
        prune_superseded_older_than(&a, stem, Duration::MAX);
        prune_superseded_older_than(&b, stem, Duration::MAX);
        age_record(&marker, &a, Duration::from_secs(30 * 60));
        // `a` is reselected, which supersedes `b` just now.
        prune_superseded_older_than(&a, stem, Duration::MAX);
        age_record(&marker, &b, Duration::from_secs(2 * 60));
        prune_superseded_older_than(&a, stem, grace);
        assert!(b.exists(), "superseded just now, inside its grace period");

        age_record(&marker, &b, Duration::from_secs(20 * 60));
        prune_superseded_older_than(&a, stem, grace);
        assert!(!b.exists());
        assert!(a.exists());
    }

    /// Several selection moves inside one grace window: each superseded file
    /// keeps its own record, so the marker's refreshed mtime (the latest move)
    /// does not postpone a file superseded longer ago.
    #[test]
    fn quick_moves_do_not_postpone_each_superseded_file() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let (a, b, c) = (
            content_addressed(dir, stem, 1),
            content_addressed(dir, stem, 2),
            content_addressed(dir, stem, 3),
        );
        let marker = dir.join("vespera_spec-app.selected");
        for file in [&a, &b, &c] {
            fs::write(file, "{}").unwrap();
            prune_superseded_older_than(file, stem, Duration::MAX);
        }
        age_record(&marker, &a, Duration::from_secs(30 * 60));
        age_record(&marker, &b, Duration::from_secs(5 * 60));
        let grace = Duration::from_secs(10 * 60);

        prune_superseded_older_than(&c, stem, grace);
        assert!(!a.exists(), "superseded 30 minutes ago");
        assert!(b.exists(), "superseded 5 minutes ago");
        assert!(c.exists());

        age_record(&marker, &b, Duration::from_secs(11 * 60));
        prune_superseded_older_than(&c, stem, grace);
        assert!(!b.exists());
        assert!(c.exists());
    }

    /// The log keeps at most [`SUPERSESSION_LOG_LIMIT`] records, the newest.
    #[test]
    fn supersession_log_stays_bounded() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let marker = dir.join("vespera_spec-app.selected");
        let moves = u64::try_from(SUPERSESSION_LOG_LIMIT + 10).unwrap();
        for hash in 1..=moves {
            let file = content_addressed(dir, stem, hash);
            fs::write(&file, "{}").unwrap();
            prune_superseded_older_than(&file, stem, Duration::MAX);
        }
        let text = fs::read_to_string(&marker).unwrap();
        assert_eq!(text.lines().count(), SUPERSESSION_LOG_LIMIT + 1, "{text}");
        let oldest = content_addressed(dir, stem, 1);
        let oldest = oldest.file_name().unwrap().to_string_lossy();
        assert!(!text.contains(oldest.as_ref()), "{text}");
    }

    /// A marker from before the log (one name, no newline) still selects: its
    /// superseded file is dated by the marker's mtime, and log lines that do
    /// not parse are dropped on the next move.
    #[test]
    fn old_single_line_marker_still_parses() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let keep = content_addressed(dir, stem, 1);
        let old = content_addressed(dir, stem, 2);
        let marker = dir.join("vespera_spec-app.selected");
        fs::write(&keep, "{}").unwrap();
        fs::write(&old, "{}").unwrap();
        fs::write(
            &marker,
            keep.file_name().unwrap().to_string_lossy().as_bytes(),
        )
        .unwrap();
        set_age(&marker, Duration::from_secs(60 * 60));
        set_age(&old, Duration::from_secs(2 * 60 * 60));

        prune_superseded_older_than(&keep, stem, Duration::from_secs(10 * 60));
        assert!(!old.exists());
        assert!(keep.exists());
    }

    #[test]
    fn log_lines_that_are_not_records_are_dropped() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let keep = content_addressed(dir, stem, 1);
        let next = content_addressed(dir, stem, 2);
        let marker = dir.join("vespera_spec-app.selected");
        fs::write(&keep, "{}").unwrap();
        fs::write(&marker, "stale\nnot a record\n\nfile-x 12x\n").unwrap();

        prune_superseded_older_than(&next, stem, Duration::MAX);
        let text = fs::read_to_string(&marker).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.contains("stale "), "{text}");
    }

    /// A hand-edited or corrupt marker record whose time the clock cannot hold
    /// does not panic the prune (R50-MR6-L1): the file it names is dated like one
    /// the log does not name, so a zero grace still prunes it.
    #[test]
    fn overflowing_supersession_record_does_not_panic() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let keep = content_addressed(dir, stem, 1);
        let old = content_addressed(dir, stem, 2);
        let marker = dir.join("vespera_spec-app.selected");
        fs::write(&keep, "{}").unwrap();
        fs::write(&old, "{}").unwrap();
        let keep_name = keep.file_name().unwrap().to_string_lossy().into_owned();
        let old_name = old.file_name().unwrap().to_string_lossy().into_owned();
        fs::write(&marker, format!("{keep_name}\n{old_name} {}\n", u64::MAX)).unwrap();

        prune_superseded_older_than(&keep, stem, Duration::ZERO);
        assert!(keep.exists());
        assert!(!old.exists());
    }

    /// A prune in a directory that has no marker yet creates it, naming `keep`.
    #[test]
    fn first_selection_writes_the_marker() {
        let temp = TempDir::new().unwrap();
        let keep = content_addressed(temp.path(), "vespera_spec-app", 1);
        fs::write(&keep, "{}").unwrap();
        prune_superseded(&keep, "vespera_spec-app");
        let text = fs::read_to_string(temp.path().join("vespera_spec-app.selected")).unwrap();
        assert_eq!(
            text,
            format!("{}\n", keep.file_name().unwrap().to_string_lossy())
        );
    }

    /// R52-MR6-L1: the marker is rewritten through `write_atomic`, so a move
    /// leaves no temp file behind and the marker is replaced as a whole.
    #[test]
    fn marker_rewrite_is_atomic_and_leaves_no_temp_file() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        for hash in 1..=3 {
            let file = content_addressed(dir, stem, hash);
            fs::write(&file, "{}").unwrap();
            prune_superseded_older_than(&file, stem, Duration::MAX);
        }
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut expected: Vec<String> = (1..=3)
            .map(|hash| content_addressed(dir, stem, hash))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .chain(std::iter::once(format!("{stem}.selected")))
            .collect();
        expected.sort();
        assert_eq!(names, expected);
        let text = fs::read_to_string(dir.join(format!("{stem}.selected"))).unwrap();
        assert_eq!(text.lines().count(), 3, "{text}");
    }

    /// R49-MR6-L1: a superseded file whose record the capped log dropped is
    /// dated by the marker's mtime from BEFORE the move that prunes it. Dating
    /// it by that move's own rewrite kept it, and every later one, forever.
    #[test]
    fn capped_out_supersession_is_pruned_after_the_grace_period() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let stem = "vespera_spec-app";
        let marker = dir.join("vespera_spec-app.selected");
        let grace = Duration::from_secs(10 * 60);
        // The setup moves leave the log full (records of files 1..=64). The
        // next move records file 65, which pushes out the oldest record: file
        // 1's, in the very move that prunes it.
        let last = u64::try_from(SUPERSESSION_LOG_LIMIT + 1).unwrap();
        for hash in 1..=last {
            let file = content_addressed(dir, stem, hash);
            fs::write(&file, "{}").unwrap();
            prune_superseded_older_than(&file, stem, Duration::MAX);
        }
        // File 1 was superseded long ago, and the latest move before the next
        // one is an hour old (the marker's mtime). File 2 is superseded just
        // now and still has its record, but its own mtime is two hours old: only
        // the log keeps it, so its record must be read, not the mtime fallback.
        let oldest = content_addressed(dir, stem, 1);
        let second = content_addressed(dir, stem, 2);
        set_age(&oldest, Duration::from_secs(2 * 60 * 60));
        set_age(&second, Duration::from_secs(2 * 60 * 60));
        set_age(&marker, Duration::from_secs(60 * 60));
        let text = fs::read_to_string(&marker).unwrap();
        let oldest_name = oldest.file_name().unwrap().to_string_lossy().into_owned();
        assert!(text.contains(&oldest_name), "{text}");

        let next = content_addressed(dir, stem, last + 1);
        fs::write(&next, "{}").unwrap();
        prune_superseded_older_than(&next, stem, grace);
        let text = fs::read_to_string(&marker).unwrap();
        assert!(!text.contains(&oldest_name), "{text}");
        assert!(
            !oldest.exists(),
            "superseded an hour ago, past the grace period"
        );
        assert!(
            second.exists(),
            "its record is in the log, superseded just now"
        );
        assert!(next.exists());
    }

    /// A prune stats only its own stem's entries (by name first), and a stem
    /// write leaves the directory scan to that prune: one scan per write.
    #[test]
    fn prune_stats_only_its_stem_and_stem_writes_do_not_scan() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        for unrelated in [
            "other-0000000000000000.json",
            "routes-x.cache",
            ".other.json.1-2.tmp",
        ] {
            fs::write(dir.join(unrelated), "").unwrap();
        }
        let stem = "vespera_spec-app";
        let keep = content_addressed(dir, stem, 1);
        let _ = crate::vespera_impl::profile::take_summary();
        write_atomic_in_stem(&keep, "{}").unwrap();
        assert!(crate::vespera_impl::profile::take_summary().contains("read_dir=0 entry_stat=0"));
        fs::write(content_addressed(dir, stem, 2), "{}").unwrap();
        fs::write(dir.join(format!(".{stem}-{:016x}.json.1-2.tmp", 3)), "").unwrap();
        prune_superseded(&keep, stem);
        let counters = crate::vespera_impl::profile::take_summary();
        // One scan; the stem's other sibling and its temp file are stat'ed (the
        // kept file too), the three unrelated entries and the marker are not.
        assert!(counters.contains("read_dir=1 entry_stat=3"), "{counters}");
        write_atomic(&dir.join("plain.json"), "{}").unwrap();
        let counters = crate::vespera_impl::profile::take_summary();
        assert!(
            counters.contains("read_dir=1"),
            "a plain write sweeps its temps: {counters}"
        );
    }
}

#[cfg(test)]
mod tests_temp;
