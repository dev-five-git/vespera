//! The module the current macro call site resolves names in.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use crate::schema_macro::crate_layout::{CallSite, CrateLayout, crate_layout, expansion_site};
use crate::schema_macro::file_cache::Tracked;
use crate::schema_macro::module_scope::inline_chain_at;

/// The module of one macro invocation, kept with the call site it was read
/// for: the compiler's answer is one allocation per invocation
/// ([`expansion_site`]), so an ask compares an address.
struct Current {
    site: Rc<CallSite>,
    module: Tracked<Option<Rc<[String]>>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
    /// The caller's [`call_site_module`], handed to a parallel worker (its own
    /// `Span::call_site()` is a fallback span with no file).
    static INHERITED: RefCell<Option<Rc<[String]>>> = const { RefCell::new(None) };
}

/// The module the macro call site resolves names in (the call-site file's
/// module plus its enclosing inline `mod`s); `None` without a call-site
/// file (unit tests).
pub fn call_site_module() -> Option<Vec<String>> {
    shared_call_site_module().map(|module| module.to_vec())
}

/// [`call_site_module`] as this thread keeps it: one `schema_type!` asks once
/// per field type, serde path and relation, and copies nothing for it.
///
/// The files the answer was read from are its inputs: every ask reports them
/// to the enclosing tracked computation, as the computation itself did.
pub fn shared_call_site_module() -> Option<Rc<[String]>> {
    #[cfg(test)]
    if let Some(module) = TEST_CALL_SITE_MODULE.with(|module| module.borrow().clone()) {
        return Some(module);
    }
    if let Some(module) = INHERITED.with(|module| module.borrow().clone()) {
        return Some(module);
    }
    let site = expansion_site()?;
    let kept = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let current = current.as_mut()?;
        Rc::ptr_eq(&current.site, &site).then(|| current.module.get())?
    });
    if let Some(module) = kept {
        return module;
    }
    let module = Tracked::compute(|| {
        let layout = crate_layout()?;
        Some(module_at(&layout, site.file(), site.line()).into())
    });
    let found = module.peek().clone();
    CURRENT.with(|current| *current.borrow_mut() = Some(Current { site, module }));
    found
}

/// The module a macro invoked on `line` of `file` resolves names in: the
/// file's module plus the inline `mod`s enclosing that line.
pub(super) fn module_at(layout: &CrateLayout, file: &Path, line: usize) -> Vec<String> {
    let mut module = layout.module_path_of(file);
    module.extend(inline_chain_at(file, line));
    module
}

/// [`call_site_module`] as the calling thread sees it, for [`install_call_site_module`].
pub fn call_site_module_snapshot() -> Option<Vec<String>> {
    call_site_module()
}

/// Make `module` this worker thread's call-site module (a parallel worker
/// reads the module its caller captured with [`call_site_module_snapshot`]).
pub fn install_call_site_module(module: Option<Vec<String>>) {
    INHERITED.with(|current| *current.borrow_mut() = module.map(Rc::from));
}

#[cfg(test)]
thread_local! {
    /// [`call_site_module`]'s answer in unit tests (which have no call-site
    /// file), set through [`set_test_call_site_module`].
    static TEST_CALL_SITE_MODULE: RefCell<Option<Rc<[String]>>> = const { RefCell::new(None) };
}

/// Pretend the macro runs in `module` (unit tests) until the guard drops.
#[cfg(test)]
pub fn set_test_call_site_module(module: &str) -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_CALL_SITE_MODULE.with(|module| module.borrow_mut().take());
        }
    }
    let module = module.split("::").map(str::to_string).collect();
    TEST_CALL_SITE_MODULE.with(|current| *current.borrow_mut() = Some(module));
    Reset
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};
    use crate::schema_macro::crate_layout::test_call_site::expand_at;
    use crate::schema_macro::file_cache::{bump_epoch, force_fallback, tracked};

    /// A library with an inline module on lines 2 to 4 of `src/models.rs`.
    fn library() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "mod models;\n").unwrap();
        let models = "\nmod dto {\n    \n}\n";
        std::fs::write(dir.path().join("src/models.rs"), models).unwrap();
        dir
    }

    fn module() -> Option<String> {
        call_site_module().map(|module| module.join("::"))
    }

    /// One answer per invocation, the same allocation however often it is
    /// asked; the next invocation gets the module of its own line.
    #[rstest::rstest]
    #[case::other_host("target/debug/deps/tests")]
    #[case::compiler("rustc\n--crate-name\napp")]
    fn one_answer_per_invocation(#[case] args: &str) {
        let dir = library();
        let _manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        let _args = set_var(COMPILER_ARGS_KEY, args);
        let file = dir.path().join("src/models.rs");
        let site = expand_at(file.clone(), 3);
        bump_epoch();
        let first = shared_call_site_module().unwrap();
        assert_eq!(first.join("::"), "crate::models::dto");
        assert!(Rc::ptr_eq(&first, &shared_call_site_module().unwrap()));
        drop(site);
        let _site = expand_at(file, 5);
        bump_epoch();
        assert_eq!(module().as_deref(), Some("crate::models"));

        // Without a crate layout, and where the compiler cannot be asked.
        let forced = force_fallback();
        assert_eq!(module(), None);
        drop(forced);
        let _gone = crate::env_access::test_env::remove_var("CARGO_MANIFEST_DIR");
        bump_epoch();
        assert_eq!(module(), None);
    }

    /// The files the answer was read from are inputs of whatever computation
    /// asks, the first ask of the invocation or a later one, and an edit of one
    /// of them is a new answer in the next invocation.
    #[test]
    fn every_ask_reports_the_files_it_was_read_from() {
        let dir = library();
        let _manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        let _site = expand_at(dir.path().join("src/models.rs"), 3);
        bump_epoch();
        let (_, first) = tracked(module);
        let (_, again) = tracked(module);
        assert_eq!(first.describe(), again.describe());
        let reads = |file: &str| again.describe().iter().any(|line| line.contains(file));
        assert!(
            reads("models.rs") && reads("lib.rs"),
            "{:?}",
            again.describe()
        );

        let moved = "#[path = \"models.rs\"]\nmod entities;\n";
        std::fs::write(dir.path().join("src/lib.rs"), moved).unwrap();
        bump_epoch();
        assert!(!again.still_valid());
        assert_eq!(module().as_deref(), Some("crate::entities::dto"));
    }

    /// A worker answers the module its caller handed it.
    #[test]
    fn a_worker_answers_its_callers_module() {
        install_call_site_module(Some(vec!["crate".into(), "routes".into()]));
        assert_eq!(module().as_deref(), Some("crate::routes"));
        assert_eq!(call_site_module_snapshot().unwrap().len(), 2);
        let test = set_test_call_site_module("crate::b");
        assert_eq!(
            module().as_deref(),
            Some("crate::b"),
            "the test's own first"
        );
        drop(test);
        install_call_site_module(None);
        assert_eq!(module(), None);
    }
}
