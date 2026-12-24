//! The bindings of a file, shared by its derives, and the call-site file's aliases.

use std::rc::Rc;
use std::sync::Arc;

use super::DeriveSite;
use super::collector_memo::{call_site_file_aliases, collector_at};
use crate::schema_macro::file_cache::{bump_epoch, facet_parses};
use crate::trust::test_support::backdate;

/// Every derive of a file shares its bindings and the facts read off them, whatever other
/// files are asked about in between, on any thread; an edit is read anew. A file that cannot
/// be read, or none, has no bindings.
#[test]
fn a_files_bindings_are_shared_until_it_is_edited() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = |index: usize| temp.path().join(format!("m{index}.rs"));
    for index in 0..20 {
        std::fs::write(file(index), format!("pub struct S{index};")).unwrap();
        backdate(&file(index));
    }
    bump_epoch();
    let first = collector_at(Some(&file(0)));
    let facts = first.facts_of(&DeriveSite::named("S0"));
    let parsed = facet_parses();
    for index in 1..20 {
        assert_eq!(collector_at(Some(&file(index))).declarations.len(), 1);
    }
    assert_eq!(facet_parses() - parsed, 19, "one parse per file");
    let again = || {
        let again = collector_at(Some(&file(0)));
        let facts = again.facts_of(&DeriveSite::named("S0"));
        (again, facts, facet_parses())
    };
    let elsewhere = std::thread::scope(|scope| scope.spawn(again).join().unwrap());
    for (bindings, read, _) in [again(), elsewhere.clone()] {
        assert!(Arc::ptr_eq(&first, &bindings) && Arc::ptr_eq(&facts, &read));
    }
    assert_eq!(elsewhere.2, 0, "known to the process");

    std::fs::write(file(0), "pub struct Edited; pub struct S0;").unwrap();
    backdate(&file(0));
    bump_epoch();
    assert_eq!(collector_at(Some(&file(0))).declarations.len(), 2);

    assert!(collector_at(None).declarations.is_empty());
    let gone = temp.path().join("gone.rs");
    assert!(collector_at(Some(&gone)).declarations.is_empty());
    std::fs::write(&gone, "pub struct Now;").unwrap();
    bump_epoch();
    assert_eq!(collector_at(Some(&gone)).declarations.len(), 1);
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
    let first = call_site_file_aliases();
    assert_eq!(
        &*first,
        [("sj".to_string(), "vespera::serde_json".to_string())]
    );
    assert!(Rc::ptr_eq(&first, &call_site_file_aliases()));
    bump_epoch();
    let next = call_site_file_aliases();
    assert!(!Rc::ptr_eq(&first, &next), "a new invocation asks again");
    assert_eq!(first, next);
}
