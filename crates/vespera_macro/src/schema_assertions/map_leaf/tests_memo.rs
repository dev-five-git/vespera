//! The bounded memo of per-file bindings (`memoized_collector`).

use std::rc::Rc;

use super::collector_memo::{COLLECTOR_MEMO, COLLECTOR_MEMO_FILES};
use super::memoized_collector;
use crate::schema_macro::file_cache::bump_epoch;
use crate::trust::test_support::backdate;

/// Switching between files does not parse either again; an edited file is
/// parsed again; the least recently used file makes room for a new one.
///
/// The files are dated back, so the content cache trusts their metadata.
#[test]
fn keeps_the_last_few_files() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = |index: usize| temp.path().join(format!("m{index}.rs"));
    for index in 0..=COLLECTOR_MEMO_FILES {
        std::fs::write(file(index), format!("pub struct S{index};")).unwrap();
        backdate(&file(index));
    }
    bump_epoch();
    let first = memoized_collector(Some(&file(0)));
    let second = memoized_collector(Some(&file(1)));
    assert!(
        Rc::ptr_eq(&second, &memoized_collector(Some(&file(1)))),
        "the last file"
    );
    assert!(
        Rc::ptr_eq(&first, &memoized_collector(Some(&file(0)))),
        "switching back"
    );
    assert!(
        Rc::ptr_eq(&second, &memoized_collector(Some(&file(1)))),
        "and forth"
    );

    // An edit (another length) replaces the file's entry.
    std::fs::write(file(0), "pub struct Edited;").unwrap();
    backdate(&file(0));
    bump_epoch();
    assert!(!Rc::ptr_eq(&first, &memoized_collector(Some(&file(0)))));

    // Filling the memo drops the least recently used file (1), not the rest.
    let kept = memoized_collector(Some(&file(0)));
    for index in 2..=COLLECTOR_MEMO_FILES {
        memoized_collector(Some(&file(index)));
    }
    COLLECTOR_MEMO.with(|memo| assert_eq!(memo.borrow().len(), COLLECTOR_MEMO_FILES));
    assert!(Rc::ptr_eq(&kept, &memoized_collector(Some(&file(0)))));
    assert!(
        !Rc::ptr_eq(&second, &memoized_collector(Some(&file(1)))),
        "evicted"
    );
    // No file: no bindings, nothing kept for it.
    assert!(memoized_collector(None).declarations.is_empty());
}

/// A file written inside the racy window of its read (saved a moment before
/// the build) is parsed once, not on every ask: its bindings are kept while the
/// content cache hands out the same text. A rewrite within the same timestamp
/// tick keeps the fingerprint, not the text: the next invocation reads the
/// file again and its bindings are parsed anew.
#[test]
fn a_racy_file_is_parsed_once_per_content() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("racy.rs");
    std::fs::write(&path, "pub struct Racy;").unwrap();
    crate::trust::test_support::make_racy(&path);
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    bump_epoch();
    let first = memoized_collector(Some(&path));
    assert!(Rc::ptr_eq(&first, &memoized_collector(Some(&path))));
    bump_epoch();
    assert!(
        Rc::ptr_eq(&first, &memoized_collector(Some(&path))),
        "unchanged text: kept across invocations"
    );

    // The same length, the mtime restored: only the text tells.
    std::fs::write(&path, "pub struct Edit;").unwrap();
    crate::trust::test_support::set_mtime(&path, modified);
    bump_epoch();
    let edited = memoized_collector(Some(&path));
    assert!(!Rc::ptr_eq(&first, &edited));
    assert!(Rc::ptr_eq(&edited, &memoized_collector(Some(&path))));

    // A file that cannot be read has no bindings, and that answer is kept.
    let gone = temp.path().join("gone.rs");
    let none = memoized_collector(Some(&gone));
    assert!(none.declarations.is_empty());
    assert!(Rc::ptr_eq(&none, &memoized_collector(Some(&gone))));
    std::fs::write(&gone, "pub struct Now;").unwrap();
    bump_epoch();
    assert_eq!(memoized_collector(Some(&gone)).declarations.len(), 1);
}

/// The call-site aliases are built once per macro invocation and file.
#[test]
fn call_site_aliases_are_built_once_per_invocation() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("lib.rs");
    std::fs::write(&path, "use vespera::serde_json as sj;").unwrap();
    backdate(&path);
    let _site = crate::schema_macro::crate_layout::test_call_site::set(path.clone());
    bump_epoch();
    let first = super::collector_memo::call_site_file_aliases();
    assert_eq!(
        &*first,
        [("sj".to_string(), "vespera::serde_json".to_string())]
    );
    assert!(Rc::ptr_eq(
        &first,
        &super::collector_memo::call_site_file_aliases()
    ));
    bump_epoch();
    let next = super::collector_memo::call_site_file_aliases();
    assert!(!Rc::ptr_eq(&first, &next), "a new invocation asks again");
    assert_eq!(first, next);
}
