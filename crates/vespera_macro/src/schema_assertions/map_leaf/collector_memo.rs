//! The bounded memo of per-file bindings, and of the call-site file's aliases.
//!
//! The type conversion asks for the call-site file's aliases on every type
//! path it converts, and each derive asks for its file's bindings: both come
//! from one fallback parse of the file, kept while the file reads the same.
//!
//! "Reads the same" is the content cache's word (`file_cache::get_file_content`
//! hands out the same allocation until the file changes): a file whose
//! fingerprint is racy is read again there once per macro invocation, and never
//! under rustc. Keying the memo by the fingerprint and bypassing it for a racy
//! one parsed the file again on EVERY ask: a file saved a moment before the
//! build (the usual edit-and-build loop) was parsed once per type path of every
//! derive in it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use syn::visit::Visit;

use super::UseCollector;
use crate::schema_macro::file_cache;

/// One memo entry: a file, the content its bindings were parsed from (`None`:
/// it could not be read) and those bindings.
type CollectorEntry = (PathBuf, Option<Arc<String>>, Rc<UseCollector>);

/// How many files' bindings the memo keeps (the most recently used last).
pub(super) const COLLECTOR_MEMO_FILES: usize = 8;

/// The call-site file's aliases of one macro invocation: the epoch and the
/// file they were read for.
type CallSiteAliases = (u64, Option<PathBuf>, Rc<[(String, String)]>);

thread_local! {
    /// The bindings of the last few files asked about, each with its path and
    /// content: the conversion asks for the aliases on every multi-segment
    /// path, and a long-lived proc-macro server may see a file edited. More
    /// than one file is kept: rustc does not expand a file's derives in one
    /// run (an unresolved one is retried after other files'), and with a
    /// single entry each switch back cost another fallback parse of the file.
    pub(super) static COLLECTOR_MEMO: RefCell<Vec<CollectorEntry>> =
        const { RefCell::new(Vec::new()) };
    /// The file-wide aliases of the call-site file, for the current epoch.
    static CALL_SITE_ALIASES: RefCell<Option<CallSiteAliases>> = const { RefCell::new(None) };
}

/// Whether two reads of a file gave the same content: the same allocation of
/// the content cache, or no content both times.
fn same_content(kept: Option<&Arc<String>>, now: Option<&Arc<String>>) -> bool {
    match (kept, now) {
        (Some(kept), Some(now)) => Arc::ptr_eq(kept, now),
        (None, None) => true,
        _ => false,
    }
}

/// The bindings of the file at `path`, parsed once per content version of the
/// file (`None`: no file is known). At most [`COLLECTOR_MEMO_FILES`] files are
/// kept, the least recently used one making room.
pub(super) fn memoized_collector(path: Option<&Path>) -> Rc<UseCollector> {
    let Some(path) = path else {
        return Rc::default();
    };
    let content = file_cache::get_file_content(path);
    COLLECTOR_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        // The usual case: the file asked about last.
        if let Some((cached, kept, collector)) = memo.last()
            && cached == path
            && same_content(kept.as_ref(), content.as_ref())
        {
            return Rc::clone(collector);
        }
        let kept = memo.iter().position(|(cached, _, _)| cached == path);
        // Taken out either way: put back as the most recent, or replaced.
        let current = kept
            .map(|index| memo.remove(index))
            .filter(|(_, kept, _)| same_content(kept.as_ref(), content.as_ref()));
        let entry = current.unwrap_or_else(|| {
            let collector = Rc::new(collector_of(content.as_deref()));
            (path.to_path_buf(), content, collector)
        });
        let collector = Rc::clone(&entry.2);
        if memo.len() >= COLLECTOR_MEMO_FILES {
            memo.remove(0);
        }
        memo.push(entry);
        collector
    })
}

/// The bindings of a file that reads `content` (empty when it cannot be read).
/// Parsed with the fallback forced, so each item's name carries its real position.
fn collector_of(content: Option<&String>) -> UseCollector {
    let mut collector = UseCollector::default();
    if let Some(text) = content {
        file_cache::with_fallback_parse(text.strip_prefix('\u{feff}').unwrap_or(text), |file| {
            collector.visit_file(file);
            // The same parse indexes the file's enum / struct declarations (`serde_repr`).
            collector.declarations = Some(Rc::new(
                crate::schema_impl::serde_repr::declarations_of(file),
            ));
        });
    }
    collector
}

/// The bindings of the file at `path`, parsed afresh (the unmemoised reference
/// the tests compare the memo with).
#[cfg(test)]
pub(super) fn collector_at(path: &Path) -> UseCollector {
    collector_of(file_cache::get_file_content(path).as_deref())
}

/// The file-wide crate aliases of the macro call-site file, built once per
/// macro invocation and thread (a parallel worker runs in its caller's epoch
/// with its caller's call-site file, `crate_layout::install_call_site`): the
/// conversion asks on every type path of every handler signature.
pub(super) fn call_site_file_aliases() -> Rc<[(String, String)]> {
    let epoch = file_cache::current_epoch();
    let file = crate::schema_macro::crate_layout::call_site_file();
    let kept = CALL_SITE_ALIASES.with(|aliases| {
        aliases
            .borrow()
            .as_ref()
            .filter(|(at, of, _)| *at == epoch && *of == file)
            .map(|(_, _, aliases)| Rc::clone(aliases))
    });
    kept.unwrap_or_else(|| {
        let aliases: Rc<[(String, String)]> = memoized_collector(file.as_deref())
            .crate_aliases(None)
            .into();
        CALL_SITE_ALIASES
            .with(|kept| *kept.borrow_mut() = Some((epoch, file, Rc::clone(&aliases))));
        aliases
    })
}
