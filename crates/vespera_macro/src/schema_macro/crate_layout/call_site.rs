//! The call-site file of the current macro invocation, as every thread of it
//! sees it.

use std::path::PathBuf;

use super::file_cache;

/// The file of the macro call site (`Span::call_site().local_file()`), read
/// through one seam so unit tests can name a call site (`src/bin/` entries
/// need one; a fallback span has no file).
pub fn call_site_file() -> Option<PathBuf> {
    #[cfg(test)]
    {
        if let Some(file) = test_call_site::get() {
            return Some(file);
        }
    }
    if let Pin::Set(pinned) = PINNED.with(|pinned| pinned.borrow().clone()) {
        return pinned;
    }
    file_cache::profile::local_file()
}

/// What [`call_site_file`] answers on a thread that cannot ask the compiler.
#[derive(Clone)]
enum Pin {
    /// Nothing is pinned: the compiler is asked.
    Unset,
    /// This answer (`None`: the invocation has no call-site file).
    Set(Option<PathBuf>),
}

thread_local! {
    /// The answer [`call_site_file`] gives on this thread while it cannot ask
    /// the compiler: set while proc-macro2's fallback is forced on it
    /// ([`pin_call_site`]) and on a parallel worker ([`install_call_site`]).
    static PINNED: std::cell::RefCell<Pin> = const { std::cell::RefCell::new(Pin::Unset) };
}

/// Keeps [`call_site_file`] answering what it answered when the pin was
/// taken; released on drop (only by the pin that set it: a nested one, or
/// one taken on a worker, changes and releases nothing).
pub struct CallSitePin {
    set: bool,
}

impl Drop for CallSitePin {
    fn drop(&mut self) {
        if self.set {
            PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Unset);
        }
    }
}

/// Pin this thread's call-site file. Taken BEFORE proc-macro2's fallback is
/// forced: once forced, `Span::call_site()` is a fallback span with no file,
/// [`call_site_file`] answered `None`, and every `crate::` path resolved in
/// the `src/lib.rs` layout — wrong for a `vespera!` invoked from `tests/`,
/// `examples/`, `src/bin/` or a custom target.
pub fn pin_call_site() -> CallSitePin {
    if PINNED.with(|pinned| matches!(*pinned.borrow(), Pin::Set(_))) {
        return CallSitePin { set: false };
    }
    let file = call_site_file();
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
    CallSitePin { set: true }
}

/// Make `file` this worker thread's call-site file for good (a parallel
/// worker reads the file its caller captured with [`call_site_file`]; its own
/// span is a fallback span).
pub fn install_call_site(file: Option<PathBuf>) {
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
}

/// Unit-test override of [`call_site_file`] (per thread; cleared on drop).
#[cfg(test)]
pub mod test_call_site {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// Clears the override when dropped.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|value| *value.borrow_mut() = None);
        }
    }

    /// Makes [`super::call_site_file`] answer `file` on this thread.
    pub fn set(file: PathBuf) -> Guard {
        OVERRIDE.with(|value| *value.borrow_mut() = Some(file));
        Guard
    }

    /// The override, when one is set.
    pub(in super::super) fn get() -> Option<PathBuf> {
        OVERRIDE.with(|value| value.borrow().clone())
    }
}
