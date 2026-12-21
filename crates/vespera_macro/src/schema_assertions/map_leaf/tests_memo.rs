//! The bounded memo of per-file bindings (`memoized_collector`).

use std::rc::Rc;

use super::{COLLECTOR_MEMO, COLLECTOR_MEMO_FILES, memoized_collector};
use crate::schema_macro::file_cache::bump_epoch;
use crate::trust::test_support::backdate;

/// Switching between files does not parse either again; an edited file is
/// parsed again; the least recently used file makes room for a new one.
///
/// The files are dated back: a file written inside the racy window is never
/// kept (its fingerprint may hide a rewrite), which is not what this checks.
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
    assert!(memoized_collector(None).declarations.is_none());
}

/// A file written inside the racy window of its read is not kept: a rewrite
/// within the same timestamp tick could keep its fingerprint, so each ask reads
/// it again. Once it is old enough its bindings are kept again.
#[test]
fn a_racy_file_is_read_again_until_it_is_old_enough() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("racy.rs");
    std::fs::write(&path, "pub struct Racy;").unwrap();
    bump_epoch();
    let first = memoized_collector(Some(&path));
    assert!(!Rc::ptr_eq(&first, &memoized_collector(Some(&path))));
    backdate(&path);
    bump_epoch();
    let kept = memoized_collector(Some(&path));
    assert!(Rc::ptr_eq(&kept, &memoized_collector(Some(&path))));
}
