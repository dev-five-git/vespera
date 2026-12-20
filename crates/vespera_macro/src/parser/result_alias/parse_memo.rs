//! The per-scope parse memo of the alias lookup (sidecar of `result_alias`):
//! one parse per file within a [`with_parse_memo`] scope, shared (never
//! deep-copied), and the item-name index that lives as long as those parses.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use super::item_index;
use crate::schema_macro::file_cache;

thread_local! {
    /// The shallow parses [`parse_items`] made inside [`with_parse_memo`].
    pub(super) static PARSE_MEMO: RefCell<Option<HashMap<PathBuf, Option<Rc<syn::File>>>>> =
        const { RefCell::new(None) };
}

/// Ends a [`with_parse_memo`] scope on drop (also while unwinding) when it
/// opened the memo; declared outside the generic function, so it is one
/// non-generic `Drop` impl.
pub(super) struct MemoScope(bool);

impl Drop for MemoScope {
    fn drop(&mut self) {
        if self.0 {
            PARSE_MEMO.with(|memo| *memo.borrow_mut() = None);
            item_index::set_open(false);
        }
    }
}

/// Run `compute` with the parses of [`parse_items`] kept for its duration: one
/// alias resolution, and more so a file's batch of handler signatures, reads
/// the same few files of `src/` again and again (each nominal / glob check
/// walks them). Nothing outlives `compute`, so no `syn` value leaves the
/// invocation that parsed it, and the files cannot change meanwhile (the file
/// cache revalidates once per invocation). A nested call shares the outer memo.
pub fn with_parse_memo<T>(compute: impl FnOnce() -> T) -> T {
    let owner = PARSE_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        memo.is_none() && memo.replace(HashMap::new()).is_none()
    });
    if owner {
        item_index::set_open(true);
    }
    let _scope = MemoScope(owner);
    compute()
}

/// The items of the file at `path`. Function bodies are skipped: only item
/// names, `use` trees and inline modules are ever read here.
pub(super) fn parse_items(path: &Path) -> Option<Rc<syn::File>> {
    let memoized =
        PARSE_MEMO.with(|memo| memo.borrow().as_ref().map(|memo| memo.get(path).cloned()));
    match memoized {
        None => file_cache::get_shallow_parsed_file(path).map(Rc::new),
        Some(Some(parsed)) => {
            // The read a parse makes is an input of an enclosing tracked
            // computation: a memoised parse reports it the same way.
            file_cache::get_file_fingerprint(path);
            parsed
        }
        Some(None) => {
            let parsed = file_cache::get_shallow_parsed_file(path).map(Rc::new);
            PARSE_MEMO.with(|memo| {
                if let Some(memo) = memo.borrow_mut().as_mut() {
                    memo.insert(path.to_path_buf(), parsed.clone());
                }
            });
            // The memo now holds the file until the scope ends: its item
            // lists may be indexed.
            if let Some(file) = &parsed {
                item_index::register(file);
            }
            parsed
        }
    }
}
