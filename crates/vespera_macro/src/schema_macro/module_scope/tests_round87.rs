//! Round 87: a glob import is followed through another module's glob only when
//! the importer can read that glob (R87-SM3-B3-L1). A private `use
//! crate::types::*;` in `models` re-exports nothing to `routes`, so a name
//! `routes` also globs from elsewhere is not shadowed by it.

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

/// `models` re-exports `types::Status` only privately, `routes` globs `models`
/// and `other` (both orders): rustc picks `other::Status`, the one `routes`
/// can see. The private glob used to win in the order it came first.
#[rstest]
#[case::private_glob_listed_first("use crate::models::*;\nuse crate::other::*;")]
#[case::private_glob_listed_last("use crate::other::*;\nuse crate::models::*;")]
fn private_nested_glob_is_not_followed(#[case] imports: &str) {
    let routes = format!("{imports}\npub struct Source {{ pub status: Status }}");
    let (_dir, _guard) = temp_crate(&[
        ("types.rs", "pub struct Status { pub a: i32 }"),
        ("other.rs", "pub struct Status { pub b: i32 }"),
        ("models.rs", "use crate::types::*;"),
        ("routes.rs", routes.as_str()),
    ]);
    assert_eq!(
        resolve_name(&segs("Status"), &segs("crate::routes")),
        Resolved::Path(segs("crate::other::Status"))
    );
}

/// The same chain with `models` re-exporting `types::*` publicly: `routes`
/// reads the glob, so the name still comes through `models`.
#[test]
fn pub_nested_glob_is_still_followed() {
    let (_dir, _guard) = temp_crate(&[
        ("types.rs", "pub struct Status { pub a: i32 }"),
        ("models.rs", "pub use crate::types::*;"),
        (
            "routes.rs",
            "use crate::models::*;\npub struct Source { pub status: Status }",
        ),
    ]);
    assert_eq!(
        resolve_name(&segs("Status"), &segs("crate::routes")),
        Resolved::Path(segs("crate::types::Status"))
    );
}
