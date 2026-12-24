//! What a pure function of a file's text gives, one value for every thread of
//! the process.
//!
//! A thread keeps the values it asked for ([`super::derived`]). The first ask
//! of a thread goes to a process-wide table: the workers of a parallel
//! `vespera!` find what its own thread computed, and rust-analyzer, which
//! expands every macro on a fresh thread, computes a value once per edit. A
//! thread that asks while another one computes waits for it.
//!
//! A version answers for the text it was computed from and for nothing else: the
//! text the asking thread read is compared with it (by address first), so a
//! stale value is never served and no fingerprint has to vouch for one. The
//! table holds the latest version of each file and starts over at [`CAP_BYTES`]
//! of source text, so a long-lived server stays bounded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use crate::schema_macro::cfg_eval::feature_set;

/// The source text a table keeps alive before it starts over: more than one
/// crate has.
const CAP_BYTES: usize = 16 << 20;

/// The latest `T` of each file (see the module docs), kept in a `static`.
pub struct Latest<T>(LazyLock<Mutex<Versions<T>>>);

/// The latest version of each file (absolute path) and the bytes of text they
/// hold.
struct Versions<T> {
    files: HashMap<PathBuf, Arc<Version<T>>>,
    bytes: usize,
}

/// One content version of a file and what its text gives.
struct Version<T> {
    content: Arc<String>,
    /// The feature set the `#[cfg]`s of the file are read with.
    features: Option<Vec<String>>,
    value: OnceLock<Arc<T>>,
}

/// The value as a thread keeps it.
struct Kept<T>(Arc<T>);

impl<T: 'static> Latest<T> {
    pub const fn new() -> Self {
        Self(LazyLock::new(|| Mutex::new(Versions::new())))
    }

    /// What `compute` makes of the text of the file at `path`; `None` when it
    /// cannot be read. `compute` may read nothing but the text and the features
    /// its `#[cfg]`s are evaluated with.
    pub fn of(&self, path: &Path, compute: impl FnOnce(&str) -> T) -> Option<Arc<T>> {
        let kept = super::derived::derived_from(path, |content| {
            let version = self.version(super::absolute(path), content, feature_set());
            // The table is not held while the value is computed: a thread that
            // needs this version waits for it, one that needs another does not.
            let value = version.value.get_or_init(|| Arc::new(compute(content)));
            Kept(Arc::clone(value))
        })?;
        Some(Arc::clone(&kept.0))
    }

    /// The version of `file` that reads `content`.
    fn version(
        &self,
        file: PathBuf,
        content: &Arc<String>,
        features: Option<Vec<String>>,
    ) -> Arc<Version<T>> {
        // A thread that died holding the table leaves it whole: every change is
        // one insert.
        let mut versions = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        versions.version(file, content, features)
    }
}

impl<T> Versions<T> {
    fn new() -> Self {
        Self {
            files: HashMap::new(),
            bytes: 0,
        }
    }

    /// [`Latest::version`]: new when the one kept reads something else.
    fn version(
        &mut self,
        file: PathBuf,
        content: &Arc<String>,
        features: Option<Vec<String>>,
    ) -> Arc<Version<T>> {
        let kept = self.files.get(&file).filter(|kept| {
            let same_text = Arc::ptr_eq(&kept.content, content) || kept.content == *content;
            same_text && kept.features == features
        });
        if let Some(kept) = kept {
            return Arc::clone(kept);
        }
        if self.bytes + content.len() > CAP_BYTES {
            *self = Self::new();
        }
        let version = Arc::new(Version {
            content: Arc::clone(content),
            features,
            value: OnceLock::new(),
        });
        self.bytes += content.len();
        let replaced = self.files.insert(file, Arc::clone(&version));
        self.bytes -= replaced.map_or(0, |old| old.content.len());
        version
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::bump_epoch;
    use super::*;
    use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};

    static WORDS: Latest<usize> = Latest::new();
    static COMPUTED: AtomicUsize = AtomicUsize::new(0);

    /// The words of `file`, asked for as rust-analyzer expands a macro: on a
    /// fresh thread, whose caches are empty, in a compiler started with `args`.
    fn words(file: &Path, args: &str) -> Option<Arc<usize>> {
        let read = || {
            let _args = set_var(COMPILER_ARGS_KEY, args);
            bump_epoch();
            let count = |text: &str| {
                COMPUTED.fetch_add(1, Ordering::Relaxed);
                text.split_whitespace().count()
            };
            let first = WORDS.of(file, count);
            let again = WORDS.of(file, |_| unreachable!("the thread has it"));
            assert_eq!(first, again);
            first
        };
        std::thread::scope(|scope| scope.spawn(read).join().unwrap())
    }

    /// One value for every thread; an edit and another feature set are other
    /// versions, and a file that cannot be read has none.
    #[test]
    fn a_text_is_read_once_whatever_threads_ask() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "one two").unwrap();
        let plain = "rustc\n--crate-name\napp";
        let first = words(&file, plain).unwrap();
        assert_eq!(*first, 2);
        assert!(Arc::ptr_eq(&first, &words(&file, plain).unwrap()));
        assert_eq!(COMPUTED.load(Ordering::Relaxed), 1);
        let with_pg = "rustc\n--crate-name\napp\n--cfg\nfeature=\"pg\"";
        assert!(!Arc::ptr_eq(&first, &words(&file, with_pg).unwrap()));
        std::fs::write(&file, "one two three").unwrap();
        assert_eq!(*words(&file, plain).unwrap(), 3);
        assert_eq!(COMPUTED.load(Ordering::Relaxed), 3);
        assert!(words(&dir.path().join("gone.rs"), plain).is_none());
    }

    /// The table replaces a file's old version and starts over when it is full;
    /// the bytes it counts are those it holds. A thread that dies with it does
    /// not take it along.
    #[test]
    fn the_table_is_bounded_and_outlives_a_thread() {
        static TABLE: Latest<()> = Latest::new();
        let version = |file: &str, len: usize| {
            TABLE.version(file.into(), &Arc::new(" ".repeat(len)), None);
            let table = TABLE.0.lock().unwrap_or_else(PoisonError::into_inner);
            (table.files.len(), table.bytes)
        };
        assert_eq!(version("a.rs", 10), (1, 10));
        assert_eq!(version("a.rs", 10), (1, 10));
        assert_eq!(version("b.rs", 5), (2, 15));
        assert_eq!(version("a.rs", 30), (2, 35));
        let died = std::panic::catch_unwind(|| {
            let _held = TABLE.0.lock();
            panic!("died holding the table");
        });
        assert!(died.is_err());
        assert_eq!(version("c.rs", CAP_BYTES - 35), (3, CAP_BYTES));
        assert_eq!(version("d.rs", 10), (1, 10), "starts over");
    }
}
