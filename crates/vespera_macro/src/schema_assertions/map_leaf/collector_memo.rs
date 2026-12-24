//! The bindings of a file, and the aliases of the call-site file.
//!
//! The type conversion asks for the call-site file's aliases on every type
//! path it converts, and each derive asks for its file's bindings: the process
//! reads them once while the file reads the same (`file_cache::bindings`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use super::UseCollector;
use crate::schema_macro::file_cache;

/// The call-site file's aliases of one macro invocation: the epoch and the
/// file they were read for.
type CallSiteAliases = (u64, Option<PathBuf>, Rc<[(String, String)]>);

thread_local! {
    /// The file-wide aliases of the call-site file, for the current epoch.
    static CALL_SITE_ALIASES: RefCell<Option<CallSiteAliases>> = const { RefCell::new(None) };
}

/// The bindings of the file at `path`: none when no file is known, or it cannot be read
/// or parsed.
pub(super) fn collector_at(path: Option<&Path>) -> Arc<UseCollector> {
    path.and_then(file_cache::bindings).unwrap_or_default()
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
        let aliases: Rc<[(String, String)]> =
            collector_at(file.as_deref()).crate_aliases(None).into();
        CALL_SITE_ALIASES
            .with(|kept| *kept.borrow_mut() = Some((epoch, file, Rc::clone(&aliases))));
        aliases
    })
}
