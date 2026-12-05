//! Round 92: a local item and an explicit import of one name never share a
//! namespace in valid Rust (E0255), so when the module both defines `name` in
//! `ns` and imports it from a target that cannot be read (an external crate),
//! the import is the other namespace's item and the local one is meant
//! (R92-SM3-L1).

use rstest::rstest;
use tempfile::TempDir;

use super::*;

/// A temp crate: `files` are written below `src/`, `CARGO_MANIFEST_DIR` points
/// at it for the returned guard's lifetime.
pub(super) fn temp_crate(
    files: &[(&str, &str)],
) -> (TempDir, crate::env_access::test_env::EnvGuard) {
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

pub(super) fn segs(path: &str) -> Vec<String> {
    path.split("::").map(str::to_string).collect()
}

/// `memo` imports `other_crate::Foo` (a braced struct, type namespace only) and
/// defines `fn Foo` (value namespace). The value path names the local fn; the
/// type path names the imported struct.
#[rstest]
#[case::local_fn_beats_external_type_import_in_value_ns(
    "Foo",
    Namespace::Value,
    "crate::memo::Foo"
)]
#[case::external_type_import_serves_type_ns("Foo", Namespace::Type, "other_crate::Foo")]
fn external_import_does_not_shadow_a_local_item_of_another_namespace(
    #[case] name: &str,
    #[case] ns: Namespace,
    #[case] expected: &str,
) {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod memo;"),
        (
            "memo.rs",
            "use other_crate::Foo;\npub fn Foo() -> i32 { 0 }",
        ),
    ]);
    assert_eq!(
        resolve_name_in(&segs(name), &segs("crate::memo"), ns),
        Resolved::Path(segs(expected))
    );
}

/// The mirror case: an external value import beside a local struct of the same
/// name. The type path takes the local struct; the value path takes the import.
#[rstest]
#[case::local_struct_beats_external_value_import_in_type_ns(
    "Bar",
    Namespace::Type,
    "crate::memo::Bar"
)]
#[case::external_value_import_serves_value_ns("Bar", Namespace::Value, "other_crate::Bar")]
fn external_value_import_does_not_shadow_a_local_type(
    #[case] name: &str,
    #[case] ns: Namespace,
    #[case] expected: &str,
) {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod memo;"),
        (
            "memo.rs",
            "use other_crate::Bar;\npub struct Bar { pub x: i32 }",
        ),
    ]);
    assert_eq!(
        resolve_name_in(&segs(name), &segs("crate::memo"), ns),
        Resolved::Path(segs(expected))
    );
}
