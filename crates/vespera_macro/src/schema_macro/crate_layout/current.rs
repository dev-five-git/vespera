//! [`crate_layout`]: the layout of the crate the current macro invocation
//! compiles, kept while nothing it is computed from can have changed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use super::call_site::call_site_path;
use super::{CrateLayout, crate_var, file_cache, layout_for};
use crate::env_access::test_env;

/// The layout this thread was handed last and what it holds for.
struct Current {
    epoch: u64,
    /// The call-site file as the thread keeps it (`call_site_path` answers the
    /// same allocation while the file is the same one).
    call_site: Option<Rc<Path>>,
    /// The environment overrides of a unit test (never any outside them).
    overrides: test_env::Overrides,
    layout: CrateLayout,
}

impl Current {
    fn new(epoch: u64, call_site: Option<Rc<Path>>, layout: CrateLayout) -> Self {
        let overrides = test_env::snapshot();
        Self {
            epoch,
            call_site,
            overrides,
            layout,
        }
    }

    /// Whether the layout is the one of `call_site`, by address.
    fn is_for(&self, call_site: Option<&Rc<Path>>) -> bool {
        let same_site = match (&self.call_site, call_site) {
            (Some(kept), Some(asked)) => Rc::ptr_eq(kept, asked),
            (None, None) => true,
            _ => false,
        };
        same_site && (!cfg!(test) || Arc::ptr_eq(&self.overrides, &test_env::snapshot()))
    }
}

/// Every input of [`layout_for`]: the manifest directory, the call-site file,
/// `CARGO_BIN_NAME` and `CARGO_CRATE_NAME`.
type Key = (String, Option<Rc<Path>>, Option<String>, Option<String>);

/// The layouts of one generation.
type Memo = (u64, HashMap<Key, CrateLayout>);

thread_local! {
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
    static MEMO: RefCell<Memo> = RefCell::new((0, HashMap::new()));
}

/// The layout of the crate the current macro invocation compiles.
///
/// One `schema_type!` call asks a few dozen times and the call-site file is the
/// same each time: the answer is kept with the file it was given for and
/// compared by address. It holds for the macro invocation (epoch), or for the
/// whole process when the sources cannot change
/// (`file_cache::sources_stable`: inside rustc the files the computation
/// probes, the compiler arguments and the environment are fixed).
pub fn crate_layout() -> Option<CrateLayout> {
    file_cache::profile::bump(file_cache::profile::Counter::CrateLayout);
    let (epoch, stable) = file_cache::epoch_and_stability();
    let call_site = call_site_path();
    let current = CURRENT.with(|current| {
        let current = current.borrow();
        let current = current.as_ref()?;
        let holds = (stable || current.epoch == epoch) && current.is_for(call_site.as_ref());
        holds.then(|| current.layout.clone())
    });
    if current.is_some() {
        return current;
    }
    let layout = keyed_layout(epoch, stable, call_site.clone())?;
    let kept = Current::new(epoch, call_site, layout.clone());
    CURRENT.with(|current| *current.borrow_mut() = Some(kept));
    Some(layout)
}

/// [`crate_layout`] by the value of its inputs: a crate's macros are expanded
/// file by file, but the call site does come back to a file already seen. Every
/// call-site file of the crate has its own entry; the layouts that are equal
/// (one per target) share one handle, so a memo key holding one compares by
/// address whatever file asked.
fn keyed_layout(epoch: u64, stable: bool, call_site: Option<Rc<Path>>) -> Option<CrateLayout> {
    let key: Key = (
        file_cache::get_manifest_dir()?,
        call_site,
        crate_var("CARGO_BIN_NAME"),
        crate_var("CARGO_CRATE_NAME"),
    );
    // `u64::MAX` is no epoch: a stable process keeps one generation.
    let generation = if stable { u64::MAX } else { epoch };
    let hit = MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.0 != generation {
            *memo = (generation, HashMap::new());
        }
        memo.1.get(&key).cloned()
    });
    if hit.is_some() {
        return hit;
    }
    let layout = layout_for(Path::new(&key.0), key.1.as_deref());
    Some(MEMO.with(|memo| {
        let layouts = &mut memo.borrow_mut().1;
        let equal = layouts.values().find(|kept| **kept == layout).cloned();
        let layout = equal.unwrap_or(layout);
        layouts.insert(key, layout.clone());
        layout
    }))
}

/// Make `layout` this worker thread's answer for the call site its caller
/// handed it (`install_call_site`), in the caller's `epoch`.
pub fn install_layout(epoch: u64, layout: Option<CrateLayout>) {
    let current = layout.map(|layout| Current::new(epoch, call_site_path(), layout));
    CURRENT.with(|kept| *kept.borrow_mut() = current);
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::super::{install_call_site, test_call_site};
    use super::*;
    use crate::env_access::{COMPILER_ARGS_KEY, test_env::set_var};

    /// A crate in a temp dir whose library root reads `lib`.
    fn crate_with(lib: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), lib).unwrap();
        dir
    }

    /// Whether `a` and `b` are one handle.
    fn same(a: &CrateLayout, b: &CrateLayout) -> bool {
        std::ptr::eq::<super::super::handle::Parts>(&**a, &**b)
    }

    /// The layout memo lives for one invocation, or for the whole process
    /// when the sources are stable (inside rustc nothing it probes changes).
    #[test]
    fn layout_memo_lives_per_epoch_or_per_stable_process() {
        let dir = crate_with("");
        let _manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        let roots = || {
            file_cache::bump_epoch();
            crate_layout().unwrap().roots.len()
        };
        assert_eq!(roots(), 2, "lib.rs and main.rs");
        std::fs::write(dir.path().join("src/lib.rs"), "mod main;").unwrap();
        assert_eq!(roots(), 1, "a new invocation probes again");
        let _args = set_var(COMPILER_ARGS_KEY, "rustc\n--crate-name\napp");
        assert_eq!(roots(), 1);
        std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        assert_eq!(roots(), 1, "stable sources: the process keeps it");
    }

    /// One handle answers for as long as the call site is one file (every
    /// invocation of a stable process), the files of one target share it, and
    /// another target's file or an environment that changed is asked again.
    #[test]
    fn one_handle_per_target_and_none_across_call_sites() {
        let dir = crate_with("");
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/api.rs"), "").unwrap();
        let _manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        let _name = set_var("CARGO_CRATE_NAME", "api");
        let _args = set_var(COMPILER_ARGS_KEY, "rustc\n--crate-name\napp");
        let at = |file: &str| {
            let site = test_call_site::set(dir.path().join(file));
            file_cache::bump_epoch();
            let first = crate_layout().unwrap();
            file_cache::bump_epoch();
            assert!(same(&first, &crate_layout().unwrap()), "the next epoch");
            drop(site);
            first
        };
        let (users, posts) = (at("src/users.rs"), at("src/posts.rs"));
        assert!(same(&users, &posts), "two files of one target");
        assert_eq!(at("tests/api.rs").module_dir, dir.path().join("tests"));
        assert!(same(&users, &at("src/users.rs")), "and back");

        let other = crate_with("");
        let _other = set_var("CARGO_MANIFEST_DIR", other.path());
        file_cache::bump_epoch();
        assert_eq!(crate_layout().unwrap().module_dir, other.path().join("src"));
    }

    /// A worker answers its caller's layout, the same handle, for its caller's
    /// call site, and asks for itself once the call site is another one.
    #[test]
    fn a_worker_is_handed_its_callers_layout() {
        let dir = crate_with("");
        let file = dir.path().join("src/lib.rs");
        let _manifest = set_var("CARGO_MANIFEST_DIR", dir.path());
        let _site = test_call_site::set(file.clone());
        file_cache::bump_epoch();
        let callers = crate_layout().unwrap();
        let overrides = test_env::snapshot();
        let files = file_cache::share::snapshot();
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    test_env::install(overrides);
                    install_call_site(Some(file));
                    file_cache::share::install(&files);
                    assert!(same(&callers, &crate_layout().unwrap()));
                    install_call_site(None);
                    let own = crate_layout().unwrap();
                    assert!(!same(&callers, &own), "computed here");
                    assert_eq!(callers, own);
                })
                .join()
                .unwrap();
        });
    }
}
