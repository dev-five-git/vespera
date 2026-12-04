//! Round 72: one name imported twice, once per namespace (R72-SM4-L1). A
//! struct and a fn (or a module and a fn) of one name each resolve in the
//! namespace the path uses, whichever `use` comes first.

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

/// `types.rs` defines a struct `Status`, `defaults.rs` a fn `Status`; `routes.rs`
/// imports both (in the order `imports` gives).
#[rstest]
#[case::struct_import_first("use crate::types::Status;\nuse crate::defaults::Status;")]
#[case::fn_import_first("use crate::defaults::Status;\nuse crate::types::Status;")]
fn struct_and_fn_imports_of_one_name_split_by_namespace(#[case] imports: &str) {
    let (_dir, _guard) = temp_crate(&[
        (
            "lib.rs",
            "pub mod types;\npub mod defaults;\npub mod routes;",
        ),
        ("types.rs", "pub struct Status { pub y: i32 }"),
        ("defaults.rs", "pub fn Status() -> i32 { 0 }"),
        ("routes.rs", imports),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs("Status"), &call_site),
        Resolved::Path(segs("crate::types::Status"))
    );
    assert_eq!(
        resolve_value_name(&segs("Status"), &call_site),
        Resolved::Path(segs("crate::defaults::Status"))
    );
}

/// R89-SM3-L1: a type import and a local fn of one name. The value path takes
/// the local fn (the imported struct is not a value); the type path takes the
/// import.
#[test]
fn local_fn_beats_a_type_import_of_its_name_in_the_value_namespace() {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod types;\npub mod routes;"),
        ("types.rs", "pub struct Status { pub y: i32 }"),
        (
            "routes.rs",
            "use crate::types::Status;\npub fn Status() -> i32 { 0 }",
        ),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_value_name(&segs("Status"), &call_site),
        Resolved::Path(segs("crate::routes::Status"))
    );
    assert_eq!(
        resolve_name(&segs("Status"), &call_site),
        Resolved::Path(segs("crate::types::Status"))
    );
}

/// `models.rs` defines a module `status`, `defaults.rs` a fn `status`;
/// `routes.rs` imports both (in the order `imports` gives).
#[rstest]
#[case::module_import_first("use crate::models::status;\nuse crate::defaults::status;")]
#[case::fn_import_first("use crate::defaults::status;\nuse crate::models::status;")]
fn module_and_fn_imports_of_one_name_split_by_namespace(#[case] imports: &str) {
    let (_dir, _guard) = temp_crate(&[
        (
            "lib.rs",
            "pub mod models;\npub mod defaults;\npub mod routes;",
        ),
        ("models.rs", "pub mod status { pub struct Inner; }"),
        ("defaults.rs", "pub fn status() -> i32 { 0 }"),
        ("routes.rs", imports),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs("status"), &call_site),
        Resolved::Path(segs("crate::models::status"))
    );
    assert_eq!(
        resolve_value_name(&segs("status"), &call_site),
        Resolved::Path(segs("crate::defaults::status"))
    );
}

/// Both imports are kept on the module scope, in source order.
#[test]
fn every_import_of_a_name_is_kept() {
    let (_dir, _guard) = temp_crate(&[
        (
            "lib.rs",
            "pub mod types;\npub mod defaults;\npub mod routes;",
        ),
        ("types.rs", "pub struct Status;"),
        ("defaults.rs", "pub fn Status() {}"),
        (
            "routes.rs",
            "use crate::types::Status;\nuse crate::defaults::Status;",
        ),
    ]);
    let scope = module_scope(&segs("crate::routes")).expect("scope");
    assert_eq!(
        scope.imports["Status"],
        vec![
            segs("crate::types::Status"),
            segs("crate::defaults::Status")
        ]
    );
}

/// A namespace no import's target defines falls back to the last import, the
/// choice made before namespaces were told apart: the external `serde` target
/// cannot be read, so it never answers, and the value path takes it.
#[test]
fn undecidable_imports_keep_the_last_import() {
    let (_dir, _guard) = temp_crate(&[
        ("lib.rs", "pub mod types;\npub mod routes;"),
        ("types.rs", "pub struct Status;"),
        (
            "routes.rs",
            "use crate::types::Status;\nuse serde::Serialize as Status;",
        ),
    ]);
    let call_site = segs("crate::routes");
    assert_eq!(
        resolve_name(&segs("Status"), &call_site),
        Resolved::Path(segs("crate::types::Status"))
    );
    assert_eq!(
        resolve_value_name(&segs("Status"), &call_site),
        Resolved::Path(segs("serde::Serialize"))
    );
}
