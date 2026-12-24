//! The temp file an atomic write goes through (a sidecar of `sidecar_write`):
//! its name, its exclusive creation and the rename over the target.

use std::{
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How many fresh names [`create_temp`] tries when one is already taken.
pub(super) const TEMP_ATTEMPTS: u32 = 8;

/// Renames [`rename_over`] makes before giving up: a reader that holds the
/// target open (Windows std opens without `FILE_SHARE_DELETE`) fails a rename
/// only for that moment. The waits between them add up to 100 ms, spent inside
/// rustc, so only a failure that can pass is retried ([`may_pass`]).
const RENAME_ATTEMPTS: u32 = 5;

/// Whether a failed rename over an existing file can succeed a moment later.
/// On Windows a target another process holds open fails with a sharing or
/// lock violation, or with access denied (a scanner, a reader without
/// `FILE_SHARE_DELETE`); nothing else is transient.
#[cfg(windows)]
fn may_pass(error: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Elsewhere a rename replaces a file whoever holds it open, so a failure (the
/// target is a directory, the volume is read-only or full) stays one: waiting
/// for it only stalls the compiler.
#[cfg(not(windows))]
const fn may_pass(_: &io::Error) -> bool {
    false
}

/// A per-process token in every temp file name, computed once: the process id
/// alone repeats across containers or hosts sharing one target volume, so two
/// rustc processes with the same pid could otherwise pick the same name. The
/// std hasher's random keys and the clock make it differ per process.
pub(super) fn process_token() -> u64 {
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
/// see [`super::is_pid_and_counter`]), exclusively: a name another writer holds is
/// never truncated, the next one is tried.
pub(super) fn create_temp(path: &Path, file_name: &str) -> io::Result<(PathBuf, std::fs::File)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    create_temp_counted(path, file_name, &COUNTER)
}

/// [`create_temp`] with the counter its names end in given.
pub(super) fn create_temp_counted(
    path: &Path,
    file_name: &str,
    counter: &AtomicU64,
) -> io::Result<(PathBuf, std::fs::File)> {
    let token = process_token();
    let mut last = None;
    for _ in 0..TEMP_ATTEMPTS {
        let temp = path.with_file_name(format!(
            ".{file_name}.{}-{token:016x}-{}.tmp",
            std::process::id(),
            counter.fetch_add(1, Ordering::Relaxed)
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

/// `rename(from, to)`, retried briefly while the failure is one that can pass
/// ([`may_pass`]: another process holding `to` open for a moment, see
/// [`RENAME_ATTEMPTS`]). The last failure is returned, so a target that is
/// really not replaceable still fails the write, at once where no wait helps.
pub(super) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    rename_retrying(from, to, may_pass)
}

/// [`rename_over`] with the test of a transient failure given (the tests pass
/// one that retries everything, so the loop is exercised on every platform).
pub(super) fn rename_retrying(
    from: &Path,
    to: &Path,
    transient: fn(&io::Error) -> bool,
) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if attempt >= RENAME_ATTEMPTS || !transient(&err) => return Err(err),
            Err(_) => {
                std::thread::sleep(Duration::from_millis(10 * u64::from(attempt)));
                attempt += 1;
            }
        }
    }
}

/// Write `content` to a unique temp file beside `path` and rename it over
/// `path`; the temp file never outlives a failure.
pub(super) fn install(path: &Path, content: &[u8], file_name: &str) -> io::Result<()> {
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
