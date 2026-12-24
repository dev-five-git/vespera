//! The call-site file of the current macro invocation, as every thread of it
//! sees it.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::file_cache;

/// The file of the macro call site (`Span::call_site().local_file()`), read
/// through one seam so unit tests can name a call site (`src/bin/` entries
/// need one; a fallback span has no file).
pub fn call_site_file() -> Option<PathBuf> {
    call_site_path().as_deref().map(Path::to_path_buf)
}

/// The file `span` stands in, else the one of the macro call site: an attribute
/// a macro of another file writes has its call site in that file, while the
/// name the macro was given has its place in the file of the call.
pub fn file_of(span: proc_macro2::Span) -> Option<PathBuf> {
    span.local_file().or_else(call_site_file)
}

/// [`call_site_file`] as the shared path this thread keeps: every ask of one
/// macro invocation gets the same allocation, so two answers compare by
/// address.
pub(super) fn call_site_path() -> Option<Rc<Path>> {
    #[cfg(test)]
    {
        if let Some(file) = test_call_site::get() {
            return Some(file);
        }
    }
    if let Pin::Set(pinned) = PINNED.with(|pinned| pinned.borrow().clone()) {
        return pinned;
    }
    asked().map(|site| Rc::clone(&site.file))
}

/// Where the compiler says the current macro invocation is written.
pub struct CallSite {
    file: Rc<Path>,
    /// Asked when first needed: a bridge round trip of its own, which only a
    /// lookup of the module around the call makes.
    line: OnceCell<usize>,
}

impl CallSite {
    /// The file the macro is invoked in.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The line the macro is invoked on (it picks the inline `mod` the call
    /// sits in).
    pub fn line(&self) -> usize {
        *self.line.get_or_init(ask_line)
    }
}

/// The call site the compiler reports to this thread. `None` where it cannot
/// be asked: while proc-macro2's fallback is forced, on a parallel worker and
/// outside a macro, where `Span::call_site()` is a fallback span with no file.
pub fn expansion_site() -> Option<Rc<CallSite>> {
    if PINNED.with(|pinned| matches!(*pinned.borrow(), Pin::Set(_))) {
        return None;
    }
    asked()
}

/// An answer of the compiler with the epoch it was asked in.
type Asked = (u64, Option<Rc<CallSite>>);

thread_local! {
    /// The compiler's answer for this thread (see [`asked`]).
    static ASKED: std::cell::RefCell<Option<Asked>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static LOCAL_FILE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The compiler's call site on a thread that is not pinned, asked at most once
/// per macro invocation (epoch): the call site is the invocation's own, and
/// every lookup of the invocation would otherwise make a bridge round trip for
/// it (one `schema_type!` call made about fifteen).
fn asked() -> Option<Rc<CallSite>> {
    let epoch = file_cache::current_epoch();
    let known = ASKED.with(|asked| asked.borrow().clone());
    let previous = match known {
        Some((at, site)) if at == epoch => return site,
        Some((_, site)) => site,
        None => None,
    };
    let site = ask_file().map(|file| {
        Rc::new(CallSite {
            file: same_or(previous.as_deref(), file),
            line: OnceCell::new(),
        })
    });
    ASKED.with(|asked| *asked.borrow_mut() = Some((epoch, site.clone())));
    site
}

/// The compiler's answer for the file: one bridge round trip.
fn ask_file() -> Option<PathBuf> {
    #[cfg(test)]
    {
        LOCAL_FILE_CALLS.with(|calls| calls.set(calls.get() + 1));
        if let Some((file, _)) = test_call_site::expansion() {
            return Some(file);
        }
    }
    file_cache::profile::local_file()
}

/// The compiler's answer for the line: another one.
fn ask_line() -> usize {
    #[cfg(test)]
    if let Some((_, line)) = test_call_site::expansion() {
        return line;
    }
    proc_macro2::Span::call_site().start().line
}

/// `file` as a shared path: the `previous` call site's own when it is the same
/// file (a crate's macros are expanded file by file), so what is kept for the
/// call-site file is recognised by address in the next invocation too.
fn same_or(previous: Option<&CallSite>, file: PathBuf) -> Rc<Path> {
    let same = previous.filter(|site| site.file.as_os_str() == file.as_os_str());
    same.map_or_else(|| file.into(), |site| Rc::clone(&site.file))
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
    Set(Option<Rc<Path>>),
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
    let file = call_site_path();
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
    CallSitePin { set: true }
}

/// Make `file` this worker thread's call-site file for good (a parallel
/// worker reads the file its caller captured with [`call_site_file`]; its own
/// span is a fallback span).
pub fn install_call_site(file: Option<PathBuf>) {
    let file = file.map(Rc::from);
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
}

/// Unit-test override of [`call_site_file`] (per thread; cleared on drop).
#[cfg(test)]
pub mod test_call_site {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    thread_local! {
        static OVERRIDE: RefCell<Option<Rc<Path>>> = const { RefCell::new(None) };
        static EXPANSION: RefCell<Option<(PathBuf, usize)>> = const { RefCell::new(None) };
    }

    /// Clears the overrides when dropped.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|value| *value.borrow_mut() = None);
            report(None);
        }
    }

    /// The compiler reports `site` from now on, to an invocation that asked
    /// already too.
    fn report(site: Option<(PathBuf, usize)>) {
        EXPANSION.with(|value| *value.borrow_mut() = site);
        super::ASKED.with(|asked| *asked.borrow_mut() = None);
    }

    /// Makes [`super::call_site_file`] answer `file` on this thread.
    pub fn set(file: PathBuf) -> Guard {
        OVERRIDE.with(|value| *value.borrow_mut() = Some(file.into()));
        Guard
    }

    /// Makes the compiler report a macro invoked on `line` of `file` to this
    /// thread, as it does inside an expansion.
    pub fn expand_at(file: PathBuf, line: usize) -> Guard {
        report(Some((file, line)));
        Guard
    }

    /// The override, when one is set.
    pub(super) fn get() -> Option<Rc<Path>> {
        OVERRIDE.with(|value| value.borrow().clone())
    }

    /// The call site [`expand_at`] made up.
    pub(super) fn expansion() -> Option<(PathBuf, usize)> {
        EXPANSION.with(|value| value.borrow().clone())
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
        assert!(expansion_site().is_none(), "no macro is expanded here");
        assert_eq!(local_file_calls() - before, 2);
        let file = Path::new("a.rs").into();
        let line = OnceCell::new();
        let fallback = proc_macro2::Span::call_site().start().line;
        assert_eq!(CallSite { file, line }.line(), fallback);
    }

    /// The compiler is asked once per invocation, for the file and for the
    /// line, however many lookups ask; the next invocation in the same file
    /// gets the path already kept, one in another file its own.
    #[test]
    fn one_answer_per_invocation_and_one_path_per_file() {
        let expansion = test_call_site::expand_at("src/a.rs".into(), 7);
        file_cache::bump_epoch();
        let before = local_file_calls();
        let first = expansion_site().unwrap();
        assert_eq!((first.file(), first.line()), (Path::new("src/a.rs"), 7));
        assert!(Rc::ptr_eq(&first, &expansion_site().unwrap()));
        assert!(Rc::ptr_eq(&first.file, &call_site_path().unwrap()));
        assert_eq!(local_file_calls() - before, 1);

        file_cache::bump_epoch();
        let second = expansion_site().unwrap();
        assert!(!Rc::ptr_eq(&first, &second), "asked again");
        assert!(Rc::ptr_eq(&first.file, &second.file), "one path per file");
        assert_eq!(local_file_calls() - before, 2);
        let other = same_or(Some(&second), "src/b.rs".into());
        assert_eq!(&*other, Path::new("src/b.rs"));

        // Forced fallback: the file stays known, the compiler is not asked.
        let forced = file_cache::force_fallback();
        assert!(expansion_site().is_none());
        assert!(Rc::ptr_eq(&second.file, &call_site_path().unwrap()));
        drop(forced);
        assert!(expansion_site().is_some());
        drop(expansion);
        assert!(expansion_site().is_none());
    }
}
