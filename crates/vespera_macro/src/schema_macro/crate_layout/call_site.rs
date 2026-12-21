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
    unpinned_call_site_file()
}

thread_local! {
    /// The compiler's answer for this thread, with the epoch it was asked in
    /// (see [`unpinned_call_site_file`]).
    static ASKED: std::cell::RefCell<Option<(u64, Option<PathBuf>)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static LOCAL_FILE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The compiler's call-site file on a thread that is not pinned, asked at most
/// once per macro invocation (epoch): the call site is the invocation's own,
/// and every `crate_layout` of the invocation would otherwise make one bridge
/// round trip for it.
fn unpinned_call_site_file() -> Option<PathBuf> {
    let epoch = file_cache::current_epoch();
    if let Some((at, file)) = ASKED.with(|asked| asked.borrow().clone())
        && at == epoch
    {
        return file;
    }
    let file = file_cache::profile::local_file();
    #[cfg(test)]
    LOCAL_FILE_CALLS.with(|calls| calls.set(calls.get() + 1));
    ASKED.with(|asked| *asked.borrow_mut() = Some((epoch, file.clone())));
    file
}

/// How many times this thread asked the compiler for its call-site file
/// (tests).
#[cfg(test)]
pub fn local_file_calls() -> usize {
    LOCAL_FILE_CALLS.with(std::cell::Cell::get)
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
///
/// The pin reads the file BEFORE it is set, so it can be `None` only when the
/// compiler's answer is `None` or a fallback force is held process-wide by
/// another thread at that moment. That second case cannot arise in a rustc
/// expansion, which is why it is not handled: the force is held only by an
/// expansion's own thread (it pins before forcing, see
/// `file_cache::force_fallback`) and by the workers it installs (pinned with
/// [`install_call_site`]); the spawning thread is blocked in the scope that joins
/// them, so it cannot pin meanwhile. Threads outside the proc-macro bridge
/// never see a call-site file anyway (their spans are fallback spans), so
/// their `None` is the right answer, not a racy one. A host that expanded
/// two invocations concurrently on two bridge threads would break this proof.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// On a thread that is not pinned the compiler is asked once per epoch.
    #[test]
    fn unpinned_answer_is_asked_once_per_epoch() {
        file_cache::bump_epoch();
        let before = local_file_calls();
        let _ = call_site_file();
        let _ = call_site_file();
        assert_eq!(local_file_calls() - before, 1);
        file_cache::bump_epoch();
        let _ = call_site_file();
        assert_eq!(local_file_calls() - before, 2);
    }
}
