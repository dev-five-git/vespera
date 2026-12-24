//! Plain data of one file, from ONE fallback parse and one walk over its text
//! per content version and process.
//!
//! Several readers need what only a parse with proc-macro2's fallback forced
//! reports (inside the compiler every token of re-parsed text carries the call
//! site's span): the index of a file's modules (`module_scope`: what the module
//! tree, the scopes and the struct lookups read), its test-gated items
//! (`collector::test_scope`) and the handler names several of its modules
//! declare (`route_impl`). A request for any of them
//! builds every facet from one parse and keeps them together: the parse is the
//! cost, the walks over the parsed file are cheap next to it. One value per
//! facet, each with a parse of its own, cost a 500-route crate twenty more parses
//! and a third of its expansion time.
//!
//! What a file imports and declares around a derive ([`bindings`]) and on which
//! lines its types and inline modules stand ([`file_lines`]) is kept here
//! too, but is no facet: every derive of a file and every stored type ask for
//! it, in builds where nobody asks for a facet, so both are read off the outline
//! of the file's text (`collector::outline`) and cost no parse.
//!
//! Every facet is a pure function of the parsed file (and of the feature set
//! its `#[cfg]`s are read with), so it is the value its reader would build from
//! a parse of its own. What none of them reads, most fn bodies and the fields
//! of the structs, is no token of that parse (`collector::facet_text`), which
//! halves it: a facet that reads more has to say so there
//! (`tests_facet_text.rs` holds the facets of what is left against those of the
//! whole file).
//!
//! ## One parse for every thread
//!
//! A thread keeps the facets it asked for (`super::derived`). The first ask of
//! a thread goes to the process-wide table of [`Versions`]: the workers of a
//! parallel `vespera!` find what the derives of the crate had parsed, and
//! rust-analyzer, which expands every macro on a fresh thread, parses a file
//! once per edit and not once per macro written in it. A thread that asks while
//! another one is parsing waits for that parse.
//!
//! A version answers for the text it was parsed from and for nothing else: the
//! text the asking thread read is compared with it (by address first), so a
//! stale version is never served and no fingerprint has to vouch for one. The
//! table holds the latest version of each file and starts over at
//! [`CAP_BYTES`] of source text, so an edit replaces what it edits and a
//! long-lived server stays bounded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use crate::collector::{outline, test_scope::GatedItems};
use crate::route_impl::AmbiguousHandlers;
use crate::schema_assertions::UseCollector;
use crate::schema_macro::cfg_eval::feature_set;
use crate::schema_macro::module_scope::{FileLines, ModuleIndex};

/// Every facet of one parsed file: plain data any thread may read.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug))]
pub struct Facets {
    module: Arc<ModuleIndex>,
    gated: Arc<GatedItems>,
    handlers: Arc<AmbiguousHandlers>,
}

impl Facets {
    fn of(file: &syn::File, content: &str) -> Self {
        #[cfg(test)]
        PARSES.with(|parses| parses.set(parses.get() + 1));
        Self {
            module: Arc::new(ModuleIndex::of_file(file, content)),
            gated: Arc::new(GatedItems::of(file)),
            handlers: Arc::new(AmbiguousHandlers::of(file)),
        }
    }
}

#[cfg(test)]
thread_local! {
    static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many files this thread has parsed for their facets.
#[cfg(test)]
pub fn facet_parses() -> usize {
    PARSES.with(std::cell::Cell::get)
}

/// A facet: where it is kept among the [`Facets`] of its file.
pub trait Facet: Sized + 'static {
    fn of(facets: &Facets) -> &Arc<Self>;
}

impl Facet for ModuleIndex {
    fn of(facets: &Facets) -> &Arc<Self> {
        &facets.module
    }
}

impl Facet for GatedItems {
    fn of(facets: &Facets) -> &Arc<Self> {
        &facets.gated
    }
}

impl Facet for AmbiguousHandlers {
    fn of(facets: &Facets) -> &Arc<Self> {
        &facets.handlers
    }
}

/// The facets of one content version, as a thread keeps them (`None`: it does
/// not parse).
struct Parsed(Option<Facets>);

/// The facet `T` of the file at `path`: `None` when it cannot be read or does
/// not parse.
pub fn facet<T: Facet>(path: &Path) -> Option<Arc<T>> {
    let parsed = super::derived::derived_from(path, |content| {
        let version = versions().version(super::absolute(path), content, feature_set());
        // No lock is held while the file is parsed: a thread that needs this
        // version waits for it, one that needs another file does not.
        Parsed(version.facets().cloned())
    })?;
    parsed.0.as_ref().map(|facets| Arc::clone(T::of(facets)))
}

/// What the outline of a file's text tells.
#[derive(Clone)]
struct Outline {
    bindings: Arc<UseCollector>,
    lines: Arc<FileLines>,
}

impl Outline {
    /// `None` for a text that does not parse: one the walk cannot cut is parsed.
    fn of(content: &str) -> Option<Self> {
        let new = |bindings, lines| Self {
            bindings: Arc::new(bindings),
            lines: Arc::new(lines),
        };
        let read = || {
            let items = outline(content)?;
            Some(new(UseCollector::read(&items)?, FileLines::read(&items)?))
        };
        read().or_else(|| {
            super::with_fallback_parse(content, |file| {
                new(UseCollector::of(file), FileLines::of(file))
            })
        })
    }
}

/// The [`Outline`] of one content version, as a thread keeps it.
struct Outlined(Option<Outline>);

/// The part `of` the [`Outline`] of the file at `path`.
fn outlined<T>(path: &Path, of: impl Fn(&Outline) -> &Arc<T>) -> Option<Arc<T>> {
    let read = super::derived::derived_from(path, |content| {
        let version = versions().version(super::absolute(path), content, feature_set());
        Outlined(version.outline().cloned())
    })?;
    read.0.as_ref().map(|outline| Arc::clone(of(outline)))
}

/// What the file at `path` imports and declares: `None` when it cannot be read or
/// does not parse.
pub fn bindings(path: &Path) -> Option<Arc<UseCollector>> {
    outlined(path, |outline| &outline.bindings)
}

/// Where the types and the inline modules of the file at `path` stand: `None` when
/// it cannot be read or does not parse.
pub fn file_lines(path: &Path) -> Option<Arc<FileLines>> {
    outlined(path, |outline| &outline.lines)
}

/// The source text the table keeps alive before it starts over: about half a
/// million lines, more than one crate has, so only a server that has seen many
/// crates gets there.
const CAP_BYTES: usize = 16 << 20;

/// One content version of a file and what was read off it.
struct Version {
    content: Arc<String>,
    /// The feature set the `#[cfg]`s of the file are read with.
    features: Option<Vec<String>>,
    facets: OnceLock<Option<Facets>>,
    outline: OnceLock<Option<Outline>>,
}

impl Version {
    /// Whether this is the version of `content` read with `features`.
    fn is_of(&self, content: &Arc<String>, features: Option<&Vec<String>>) -> bool {
        let same_text = Arc::ptr_eq(&self.content, content) || self.content == *content;
        same_text && self.features.as_ref() == features
    }

    /// The facets, parsed by the first thread that asks.
    fn facets(&self) -> Option<&Facets> {
        let parsed = self.facets.get_or_init(|| {
            let text = crate::collector::facet_text(&self.content);
            super::with_fallback_parse(&text, |file| Facets::of(file, &self.content))
        });
        parsed.as_ref()
    }

    /// The outline, read by the first thread that asks.
    fn outline(&self) -> Option<&Outline> {
        let read = || Outline::of(&self.content);
        self.outline.get_or_init(read).as_ref()
    }
}

/// The latest version of each file (absolute path) and the bytes of text they
/// hold.
#[derive(Default)]
struct Versions {
    files: HashMap<PathBuf, Arc<Version>>,
    bytes: usize,
}

/// The process-wide table. A thread that died holding it leaves it whole:
/// every change is one insert.
fn versions() -> std::sync::MutexGuard<'static, Versions> {
    static VERSIONS: LazyLock<Mutex<Versions>> = LazyLock::new(Mutex::default);
    VERSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Versions {
    /// The version of `file` that reads `content`, new when the one kept reads
    /// something else.
    fn version(
        &mut self,
        file: PathBuf,
        content: &Arc<String>,
        features: Option<Vec<String>>,
    ) -> Arc<Version> {
        let kept = self.files.get(&file);
        if let Some(kept) = kept.filter(|kept| kept.is_of(content, features.as_ref())) {
            return Arc::clone(kept);
        }
        if self.bytes + content.len() > CAP_BYTES {
            *self = Self::default();
        }
        let version = Arc::new(Version {
            content: Arc::clone(content),
            features,
            facets: OnceLock::new(),
            outline: OnceLock::new(),
        });
        self.bytes += content.len();
        let replaced = self.files.insert(file, Arc::clone(&version));
        self.bytes -= replaced.map_or(0, |old| old.content.len());
        version
    }
}

#[cfg(test)]
mod tests_facet_text;

#[cfg(test)]
mod tests {
    use super::super::{bump_epoch, get_file_content};
    use super::*;
    use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};

    /// One parse serves every facet; an unparsable file has none; an
    /// unreadable file is `None`.
    #[test]
    fn one_parse_serves_every_facet() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "mod a { pub struct S; }\n#[test] fn t() {}\n").unwrap();
        bump_epoch();
        let before = facet_parses();
        assert!(facet::<GatedItems>(&file).is_some());
        assert!(facet::<ModuleIndex>(&file).is_some());
        assert!(facet::<AmbiguousHandlers>(&file).is_some());
        assert_eq!(facet_parses() - before, 1, "one parse");
        assert!(bindings(&file).is_some() && file_lines(&file).is_some());
        assert_eq!(facet_parses() - before, 1, "none for the outline");

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(facet::<GatedItems>(&bad).is_none());
        assert!(bindings(&bad).is_none());
        assert!(facet::<GatedItems>(&temp.path().join("gone.rs")).is_none());
        assert!(bindings(&temp.path().join("gone.rs")).is_none());
        assert!(file_lines(&temp.path().join("gone.rs")).is_none());
    }

    /// A text the walk cannot cut is parsed, one that does not parse gives nothing.
    #[rstest::rstest]
    #[case::by_the_walk("struct A;\nmod b {\n struct C;\n}", true, true)]
    #[case::by_the_parser("#!/usr/bin/env run\nmod b {\n struct C;\n}", false, true)]
    #[case::by_neither("struct A {", false, false)]
    #[case::an_attribute_that_does_not_parse("#[cfg(any())] #[cfg = ] struct A;", true, false)]
    #[case::an_item_that_does_not_parse("fn a(b c) { struct D; }", true, false)]
    fn an_outline_only_the_parser_can_give(
        #[case] source: &str,
        #[case] cut: bool,
        #[case] parses: bool,
    ) {
        assert_eq!(outline(source).is_some(), cut);
        let read = Outline::of(source);
        assert_eq!(read.is_some(), parses);
        if let Some(read) = read {
            assert_eq!(read.lines.modules_at(3), ["b"]);
        }
    }

    /// Runs `read` as rust-analyzer runs an expansion: on a fresh thread, whose
    /// caches are empty. Its answer, and how many files it parsed for it.
    fn expansion<T: Send>(read: impl Fn() -> T + Sync) -> (T, usize) {
        let run = || {
            bump_epoch();
            (read(), facet_parses())
        };
        std::thread::scope(|scope| scope.spawn(run).join().unwrap())
    }

    /// Every expansion of a process shares the one parse of a file, a thread
    /// that inherited its caller's read as much as one that read the file
    /// itself; an edit is parsed once more, by the first that reads it, even
    /// when it leaves the file's length and time as they were.
    #[test]
    fn a_file_is_parsed_once_per_edit_whatever_threads_ask() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "pub mod short {}").unwrap();
        crate::trust::test_support::backdate(&file);
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        let lines = || facet::<ModuleIndex>(&file).unwrap();

        let (first, parses) = expansion(lines);
        assert_eq!(parses, 1);
        for _ in 0..3 {
            let (again, parses) = expansion(lines);
            assert!(Arc::ptr_eq(&first, &again));
            assert_eq!(parses, 0, "known to the process");
        }
        bump_epoch();
        assert!(get_file_content(&file).is_some());
        let files = super::super::share::snapshot();
        let worker = || {
            super::super::share::install(&files);
            lines()
        };
        let (shared, parses) = std::thread::scope(|scope| {
            let run = || (worker(), facet_parses());
            scope.spawn(run).join().unwrap()
        });
        assert!(Arc::ptr_eq(&first, &shared) && parses == 0);

        std::fs::write(&file, "pub mod other {}").unwrap();
        crate::trust::test_support::set_mtime(&file, modified);
        let (edited, parses) = expansion(lines);
        assert!(!Arc::ptr_eq(&first, &edited));
        assert_eq!(parses, 1, "an edit");
        assert_eq!(expansion(lines).1, 0);

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        let unparsable = || facet::<ModuleIndex>(&bad).is_none();
        assert_eq!(expansion(unparsable), (true, 0));
        assert_eq!(expansion(unparsable), (true, 0));
    }

    /// The call-site file as the compiler spells it (relative to its current
    /// directory) and as the crate's module tree does (absolute) is one file.
    #[test]
    fn a_relative_and_an_absolute_path_are_one_file() {
        bump_epoch();
        let relative = Path::new("src/schema_macro/file_cache/facets.rs");
        let absolute = std::env::current_dir().unwrap().join(relative);
        let index = facet::<ModuleIndex>(relative).unwrap();
        assert!(Arc::ptr_eq(&index, &facet(&absolute).unwrap()));
        let lines = file_lines(relative).unwrap();
        assert!(Arc::ptr_eq(&lines, &file_lines(&absolute).unwrap()));
    }

    /// Two crates may read one file with different features (a workspace in one
    /// proc-macro server): what its `#[cfg]`s leave is part of the version.
    #[test]
    fn a_version_belongs_to_its_feature_set() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("lib.rs");
        std::fs::write(&file, "#[cfg(feature = \"pg\")]\nmod pg;\nmod my;\n").unwrap();
        let loads_pg = |args: &str| {
            let _args = set_var(COMPILER_ARGS_KEY, args);
            let declares = crate::schema_macro::module_scope::declares_sibling_file;
            expansion_with(args, || (declares(&file, "pg"), declares(&file, "my")))
        };
        assert_eq!(loads_pg("rustc\n--crate-name\napp"), (false, true));
        let with_pg = "rustc\n--crate-name\napp\n--cfg\nfeature=\"pg\"";
        assert_eq!(loads_pg(with_pg), (true, true));
        assert_eq!(loads_pg("rustc\n--crate-name\napp"), (false, true));
    }

    /// [`expansion`] in a compiler started with `args`.
    fn expansion_with<T: Send>(args: &str, read: impl Fn() -> T + Sync) -> T {
        let read = || {
            let _args = set_var(COMPILER_ARGS_KEY, args);
            read()
        };
        expansion(read).0
    }

    /// The table replaces a file's old version and starts over when it is full;
    /// the bytes it counts are those it holds.
    #[test]
    fn the_table_is_bounded() {
        let mut table = Versions::default();
        let text = |len: usize| Arc::new(" ".repeat(len));
        let small = text(10);
        let first = table.version("a.rs".into(), &small, None);
        assert!(Arc::ptr_eq(
            &first,
            &table.version("a.rs".into(), &small, None)
        ));
        assert!(Arc::ptr_eq(
            &first,
            &table.version("a.rs".into(), &text(10), None)
        ));
        table.version("b.rs".into(), &text(5), None);
        assert_eq!((table.files.len(), table.bytes), (2, 15));
        let edited = table.version("a.rs".into(), &text(30), None);
        assert!(!Arc::ptr_eq(&first, &edited));
        assert_eq!((table.files.len(), table.bytes), (2, 35));
        table.version("c.rs".into(), &text(CAP_BYTES - 35), None);
        assert_eq!((table.files.len(), table.bytes), (3, CAP_BYTES));
        table.version("d.rs".into(), &small, None);
        assert_eq!((table.files.len(), table.bytes), (1, 10), "starts over");
    }

    /// A parse that panics leaves its version empty (`OnceLock` does not
    /// poison): the next thread that needs the file parses it. A thread that
    /// dies holding the table's lock poisons the `Mutex`; the table recovers
    /// it instead of panicking every later expansion.
    #[test]
    fn a_dead_thread_leaves_the_table_usable() {
        let content = Arc::new(String::from("pub mod short {}"));
        let file = PathBuf::from("a_dead_thread_leaves_the_table_usable.rs");
        let version = versions().version(file, &content, None);
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            version.facets.get_or_init(|| panic!("the parse died"));
        }));
        assert!(died.is_err() && version.facets.get().is_none());
        assert!(version.facets().is_some(), "the next thread parses it");

        let died = std::panic::catch_unwind(|| {
            let _held = versions();
            panic!("died holding the table");
        });
        assert!(died.is_err());
        assert!(!versions().files.is_empty(), "still answers");
    }
}
