//! Line-accurate plain data of one file, from ONE fallback parse per content
//! version.
//!
//! Several readers need what only a parse with proc-macro2's fallback forced
//! reports (inside the compiler every token of re-parsed text carries the call
//! site's span): the inline `mod` chains and `mod` index of a file
//! (`module_scope`), its functions for `#[cron]` / `#[route]` placement
//! (`cron_impl`), its test-gated items (`collector::test_scope`) and the
//! handler names several of its modules declare (`route_impl`). A request for
//! any of them builds every facet from one parse and keeps them together
//! (`super::derived`): the parse is the cost (10 to 20 ms for a 60 KiB route
//! file in a debug build, the profile proc macros run in), the walks over the
//! parsed file are cheap next to it. A route file is asked for two to four of
//! them in one compilation (`#[derive(Schema)]`, `#[route]`, `vespera!`), so
//! one value per facet, each with a parse of its own, cost a 500-route crate
//! twenty more parses and a third of its expansion time.
//!
//! Every facet is a pure function of the parsed file, so it is the value its
//! reader would build from a parse of its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::collector::test_scope::GatedItems;
use crate::cron_impl::FnIndex;
use crate::route_impl::AmbiguousHandlers;
use crate::schema_macro::module_scope::FileLines;

/// Every facet of one parsed file. The line index is `Send + Sync` (it is
/// what a parallel fan-out shares, see [`SharedLines`]); the others stay `Rc`.
pub struct Facets {
    lines: Arc<FileLines>,
    fns: Rc<FnIndex>,
    gated: Rc<GatedItems>,
    handlers: Rc<AmbiguousHandlers>,
}

impl Facets {
    fn of(file: &syn::File) -> Self {
        Self {
            lines: Arc::new(FileLines::of(file)),
            fns: Rc::new(FnIndex::of(file)),
            gated: Rc::new(GatedItems::of(file)),
            handlers: Rc::new(AmbiguousHandlers::of(file)),
        }
    }
}

/// A facet: where it is kept among the [`Facets`] of its file, and the
/// pointer a reader holds (a clone of it).
pub trait Facet: Sized + 'static {
    type Ptr: Clone;
    fn of(facets: &Facets) -> Self::Ptr;
}

impl Facet for FileLines {
    type Ptr = Arc<Self>;
    fn of(facets: &Facets) -> Self::Ptr {
        Arc::clone(&facets.lines)
    }
}

impl Facet for FnIndex {
    type Ptr = Rc<Self>;
    fn of(facets: &Facets) -> Self::Ptr {
        Rc::clone(&facets.fns)
    }
}

impl Facet for GatedItems {
    type Ptr = Rc<Self>;
    fn of(facets: &Facets) -> Self::Ptr {
        Rc::clone(&facets.gated)
    }
}

impl Facet for AmbiguousHandlers {
    type Ptr = Rc<Self>;
    fn of(facets: &Facets) -> Self::Ptr {
        Rc::clone(&facets.handlers)
    }
}

/// The facets of one content version (`None`: it does not parse).
struct Parsed(Option<Facets>);

/// The facet `T` of the file at `path`: `None` when it cannot be read or does
/// not parse.
pub fn facet<T: Facet>(path: &Path) -> Option<T::Ptr> {
    let parsed = super::derived(path, |content| {
        Parsed(super::with_fallback_parse(content, Facets::of))
    })?;
    parsed.0.as_ref().map(|facets| T::of(facets))
}

/// The line index of the file at `path` (see [`FileLines`]): the table a
/// parallel fan-out installed on this thread ([`SharedLines`]) when there is
/// one, else this thread's facet cache.
pub fn line_index(path: &Path) -> Option<Arc<FileLines>> {
    let shared = SHARED.with(|table| table.borrow().clone());
    shared.map_or_else(|| facet::<FileLines>(path), |table| table.lines_of(path))
}

/// The line index of each file, derived once and shared by the workers of one
/// parallel fan-out.
///
/// The facet cache is thread-local, so every worker of a fan-out used to derive
/// the line index of each route file it touched: a route file is parsed about
/// six times per expansion, once per worker. A fan-out creates one table with
/// the indexes its caller keeps ([`Self::from_this_thread`]), its workers
/// install it ([`install_shared`]), and the first worker to need any other file
/// derives its line index while the others that need it wait for that value.
///
/// A slot is keyed by the path AND the address of the content it was derived
/// from, and keeps that content alive, so two workers share a value only when
/// they read the same content version; a worker that reads a different one (a
/// file edited mid-fan-out) derives its own. The table is dropped when the
/// fan-out ends: nothing is kept past the expansion.
#[derive(Default)]
pub struct SharedLines {
    slots: Mutex<HashMap<(PathBuf, usize), Arc<Slot>>>,
}

/// One file content version's line index, derived on first use.
struct Slot {
    /// The content the key's address belongs to, kept alive with the slot.
    _content: Arc<String>,
    lines: OnceLock<Option<Arc<FileLines>>>,
}

thread_local! {
    static SHARED: RefCell<Option<Arc<SharedLines>>> = const { RefCell::new(None) };
}

/// Install `table` on this thread (`None` removes the one installed).
pub fn install_shared(table: Option<Arc<SharedLines>>) {
    SHARED.with(|slot| *slot.borrow_mut() = table);
}

/// The line index of `content`, from a fallback parse (`None` when it does not
/// parse).
fn derive_lines(content: &str) -> Option<Arc<FileLines>> {
    super::with_fallback_parse(content, |file| Arc::new(FileLines::of(file)))
}

impl SharedLines {
    /// A table that starts with the line index this thread keeps of each file:
    /// a worker that reads the same content (`super::share`) takes it instead of
    /// parsing the file again.
    pub fn from_this_thread() -> Self {
        let kept = super::derived::kept::<Parsed>().into_iter();
        let slots = kept.map(|(path, content, parsed)| {
            let lines = parsed.0.as_ref().map(|facets| Arc::clone(&facets.lines));
            let key = (path, Arc::as_ptr(&content).addr());
            let slot = Slot {
                _content: content,
                lines: OnceLock::from(lines),
            };
            (key, Arc::new(slot))
        });
        Self {
            slots: Mutex::new(slots.collect()),
        }
    }

    /// The line index of `path`'s current content, derived at most once per
    /// content version across the threads holding this table.
    fn lines_of(&self, path: &Path) -> Option<Arc<FileLines>> {
        let (slot, content) = self.slot(path)?;
        // The derivation runs with no lock held: a waiting worker blocks on
        // this slot only, never on the table.
        slot.lines.get_or_init(|| derive_lines(&content)).clone()
    }

    /// The slot of `path`'s current content, with that content (`None` when
    /// the file cannot be read). The tests make a derivation panic on the slot
    /// this returns, the one [`Self::lines_of`] fills.
    fn slot(&self, path: &Path) -> Option<(Arc<Slot>, Arc<String>)> {
        let content = super::get_file_content(path)?;
        let key = (path.to_path_buf(), Arc::as_ptr(&content).addr());
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = Arc::clone(slots.entry(key).or_insert_with(|| {
            Arc::new(Slot {
                _content: Arc::clone(&content),
                lines: OnceLock::new(),
            })
        }));
        drop(slots);
        Some((slot, content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One parse serves every facet; an unparsable file has none; an
    /// unreadable file is `None`.
    #[test]
    fn one_parse_serves_every_facet() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "mod a { pub struct S; }\n#[test] fn t() {}\n").unwrap();
        super::super::bump_epoch();
        let before = super::super::derived::derived_computes();
        assert!(facet::<FnIndex>(&file).is_some());
        assert!(facet::<GatedItems>(&file).is_some());
        assert!(facet::<FileLines>(&file).is_some());
        assert!(facet::<AmbiguousHandlers>(&file).is_some());
        assert_eq!(
            super::super::derived::derived_computes() - before,
            1,
            "one parse"
        );

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(facet::<FnIndex>(&bad).is_none());
        assert!(facet::<FnIndex>(&temp.path().join("gone.rs")).is_none());
    }

    /// Derives `file`'s line index on a worker that installs `snapshot`
    /// (the caller's file data) and `table`.
    fn derive_on_worker(
        file: &Path,
        table: &Arc<SharedLines>,
        snapshot: &super::super::share::Snapshot,
    ) -> Option<Arc<FileLines>> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    super::super::share::install(snapshot);
                    install_shared(Some(Arc::clone(table)));
                    line_index(file)
                })
                .join()
                .unwrap()
        })
    }

    /// A fan-out derives a file's line index once per content version: every
    /// worker that reads the caller's content shares the value; a worker that
    /// reads its own allocation of the same content derives its own; an
    /// edited file is a new version. An unparsable or missing file is `None`
    /// through the table too, and removing the table falls back to the
    /// thread's own facet.
    #[test]
    fn a_fan_out_shares_one_line_index_per_content_version() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "pub struct Short;").unwrap();
        super::super::bump_epoch();
        assert!(super::super::get_file_content(&file).is_some());
        let snapshot = super::super::share::snapshot();
        let table = Arc::new(SharedLines::default());

        let first = derive_on_worker(&file, &table, &snapshot).unwrap();
        let second = derive_on_worker(&file, &table, &snapshot).unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "one value per content version"
        );

        // A thread that did not inherit the caller's read has its own
        // allocation of the content: its own key, its own value.
        let reread = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    install_shared(Some(Arc::clone(&table)));
                    line_index(&file)
                })
                .join()
                .unwrap()
        })
        .unwrap();
        assert!(!Arc::ptr_eq(&first, &reread));

        // An edit is a new content version: a new value, shared again.
        std::fs::write(&file, "pub struct Edited { pub id: i32 }").unwrap();
        super::super::bump_epoch();
        assert!(super::super::get_file_content(&file).is_some());
        let edited_snapshot = super::super::share::snapshot();
        let edited_table = Arc::new(SharedLines::default());
        let edited = derive_on_worker(&file, &edited_table, &edited_snapshot).unwrap();
        assert!(!Arc::ptr_eq(&first, &edited));
        let edited_again = derive_on_worker(&file, &edited_table, &edited_snapshot).unwrap();
        assert!(Arc::ptr_eq(&edited, &edited_again));

        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        install_shared(Some(Arc::clone(&table)));
        assert!(line_index(&bad).is_none());
        assert!(line_index(&bad).is_none());
        assert!(line_index(&temp.path().join("gone.rs")).is_none());
        install_shared(None);
        assert!(line_index(&file).is_some());
    }

    /// A fan-out starts with the indexes its caller keeps: a worker reading the
    /// same content parses nothing, an edited file is a content of its own, and
    /// a file that does not parse is known not to.
    #[test]
    fn a_fan_out_starts_with_its_callers_line_indexes() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        let bad = temp.path().join("bad.rs");
        std::fs::write(&file, "pub struct Short;").unwrap();
        std::fs::write(&bad, "mod {").unwrap();
        super::super::bump_epoch();
        let own = line_index(&file).unwrap();
        assert!(line_index(&bad).is_none());
        let table = Arc::new(SharedLines::from_this_thread());
        let filled = |table: &SharedLines| {
            let slots = table.slots.lock().unwrap();
            slots
                .values()
                .filter(|slot| slot.lines.get().is_some())
                .count()
        };
        assert_eq!(filled(&table), 2);
        let snapshot = super::super::share::snapshot();
        let shared = derive_on_worker(&file, &table, &snapshot).unwrap();
        assert!(Arc::ptr_eq(&own, &shared), "the caller's index");
        assert!(derive_on_worker(&bad, &table, &snapshot).is_none());
        assert_eq!(filled(&table), 2, "nothing was derived");

        std::fs::write(&file, "pub struct Edited { pub id: i32 }").unwrap();
        super::super::bump_epoch();
        let table = Arc::new(SharedLines::from_this_thread());
        assert!(super::super::get_file_content(&file).is_some());
        let snapshot = super::super::share::snapshot();
        let edited = derive_on_worker(&file, &table, &snapshot).unwrap();
        assert!(!Arc::ptr_eq(&own, &edited));
    }

    /// A derivation that panics leaves its slot empty (`OnceLock` does not
    /// poison): the next worker that needs the file derives it, and the table
    /// still answers. A worker that dies holding the table's lock poisons the
    /// `Mutex`; the table recovers it instead of panicking the expansion.
    #[test]
    fn a_dead_worker_leaves_the_table_usable() {
        let temp = tempfile::TempDir::new().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "pub struct Short;").unwrap();
        super::super::bump_epoch();
        let table = Arc::new(SharedLines::default());

        // A derivation that panics on the slot `lines_of` fills: the slot
        // stays empty and the next worker derives the value.
        let (slot, _content) = table.slot(&file).unwrap();
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            slot.lines.get_or_init(|| panic!("derivation died")).clone()
        }));
        assert!(died.is_err());
        assert!(
            table
                .slots
                .lock()
                .unwrap()
                .values()
                .all(|slot| slot.lines.get().is_none()),
            "the slot stays empty"
        );
        assert!(
            table.lines_of(&file).is_some(),
            "the next worker derives it"
        );

        // A worker that dies holding the table's lock.
        let poisoner = Arc::clone(&table);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = poisoner.slots.lock().unwrap();
            panic!("worker died holding the table");
        }));
        assert!(table.slots.is_poisoned());
        let bad = temp.path().join("bad.rs");
        std::fs::write(&bad, "mod {").unwrap();
        assert!(
            table.lines_of(&bad).is_none(),
            "a poisoned table still answers"
        );
        assert!(table.lines_of(&file).is_some());
    }
}
