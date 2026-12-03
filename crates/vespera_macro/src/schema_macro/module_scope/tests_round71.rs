//! Round 71: a `#[cfg_attr(p, path = ..)]` module redirect follows the active
//! predicate (R71-MR1-L1), and a name is resolved in the namespace it is used
//! in: a fn never stands in for a type of the same name in a glob or the
//! module itself (R71-SM3-L1).

use rstest::rstest;
use tempfile::TempDir;

use super::*;

/// A temp crate: `files` are written below `src/`, `CARGO_MANIFEST_DIR` points
/// at it for the returned guard's lifetime.
fn temp_crate(files: &[(&str, &str)]) -> (TempDir, crate::env_access::test_env::EnvGuard) {
    let dir = TempDir::new().unwrap();
    for (path, content) in files {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());
    file_cache::bump_epoch();
    (dir, guard)
}

fn segs(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

fn struct_names(items: &[syn::Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Struct(s) => Some(s.ident.to_string()),
            _ => None,
        })
        .collect()
}

/// `lib.rs` redirects `m` to `redirect.rs` under the attribute `attr`; `m.rs`
/// holds `Own`, `redirect.rs` holds `Moved`.
fn redirected_crate(attr: &str) -> (TempDir, crate::env_access::test_env::EnvGuard) {
    temp_crate(&[
        (
            "lib.rs",
            &format!("#[cfg_attr({attr}, path = \"redirect.rs\")]\npub mod m;"),
        ),
        ("m.rs", "pub struct Own { pub id: i32 }"),
        ("redirect.rs", "pub struct Moved { pub id: i32 }"),
    ])
}

/// R71-MR1-L1: the module a statically true `cfg_attr` `path` names is the one
/// read; a statically false one leaves the module's own file.
#[rstest]
#[case::true_predicate("all()", Some(&["Moved"][..]))]
#[case::false_predicate("any()", Some(&["Own"][..]))]
fn cfg_attr_path_follows_a_decided_predicate(
    #[case] attr: &str,
    #[case] expected: Option<&[&str]>,
) {
    let (_dir, _guard) = redirected_crate(attr);
    let found = module_items(&segs("crate::m")).map(|items| struct_names(&items));
    assert_eq!(
        found,
        expected.map(|names| names
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>())
    );
}

/// R71-MR1-L1: a predicate the macro cannot decide (`unix`) leaves the module
/// unresolved instead of reading either file.
#[test]
fn cfg_attr_path_under_an_undecided_predicate_is_unresolved() {
    let (_dir, _guard) = redirected_crate("unix");
    assert!(module_items(&segs("crate::m")).is_none());
}

/// R71-SM3-L1: a fn `S` of one glob target does not stand in for the struct
/// `S` of the next one at a type path; the value path takes the fn.
#[test]
fn fn_only_glob_target_does_not_shadow_a_later_struct() {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod models;\npub mod routes;"),
        ("models.rs", "pub mod a;\npub mod b;"),
        ("models/a.rs", "pub fn S() {}"),
        ("models/b.rs", "pub struct S { pub y: i32 }"),
        (
            "routes.rs",
            "use crate::models::a::*;\nuse crate::models::b::*;",
        ),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs("S"), &call_site),
        Resolved::Path(segs("crate::models::b::S"))
    );
    assert_eq!(
        resolve_value_name(&segs("S"), &call_site),
        Resolved::Path(segs("crate::models::a::S"))
    );
}

/// R71-SM3-L1: a fn defined in the module does not stand in for a glob
/// imported struct of the same name at a type path (`explicitly_named` reads
/// the same split), while the value path still takes the local fn.
#[test]
fn local_fn_does_not_shadow_a_glob_struct_at_a_type_path() {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod models;\npub mod routes;"),
        ("models.rs", "pub struct S { pub y: i32 }"),
        ("routes.rs", "use crate::models::*;\npub fn S() {}"),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs("S"), &call_site),
        Resolved::Path(segs("crate::models::S"))
    );
    assert_eq!(
        resolve_value_name(&segs("S"), &call_site),
        Resolved::Path(segs("crate::routes::S"))
    );
}
