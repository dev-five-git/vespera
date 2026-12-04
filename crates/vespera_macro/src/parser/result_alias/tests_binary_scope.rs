//! The nominal and module lookups of the alias expansion read the same crate
//! as the definition scan: another binary's `src/bin/**` or beside-lib
//! `src/main.rs` items are not the library's, so they never stop a library
//! alias from expanding (R68-P1-L1). The reverse holds in a binary build: the
//! binary does not see `src/lib.rs`, so the library's alias does not expand
//! there (R89-P1-L1). Sidecar of `result_alias`, `use super::*` semantics.

use rstest::rstest;

use super::*;

/// Whether `ret` of a handler in `routes.rs` (a `use super::ApiResponse;`
/// file) expands in a crate laid out as `files`, with `CARGO_BIN_NAME` `built`
/// and `CARGO_PKG_NAME` `api`.
fn expands(files: &[(&str, &str)], built: Option<&str>) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    for (path, content) in files {
        let path = src.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "api");
    let _bin = built.map_or_else(
        || crate::env_access::test_env::remove_var("CARGO_BIN_NAME"),
        |name| crate::env_access::test_env::set_var("CARGO_BIN_NAME", name),
    );
    crate::schema_macro::file_cache::bump_epoch();
    let handler: syn::File = syn::parse_str("use super::ApiResponse;").unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn h() -> ApiResponse<User>").unwrap();
    expand_return_type_alias(&mut sig, None, Some(&handler), Some(src))
}

const LIB: &str = "mod routes; pub type ApiResponse<T> = Result<Json<T>, AppError>;";
const BIN_STRUCT: &str = "pub struct ApiResponse<T>(pub T);";

/// The library's alias expands past a binary's same-named struct in a library
/// build. In a binary build the library is another crate (`lib.rs` is not
/// the binary's), so its alias does not expand there (R89-P1-L1); a
/// binary's own same-named struct then stops the lookup too.
#[rstest]
#[case::library_build_other_bin_file_ignored("bin/x.rs", None, true)]
#[case::other_bin_file_hides_lib_when_built("bin/x.rs", Some("api"), false)]
#[case::other_bin_file_hides_lib_when_other_built("bin/x.rs", Some("other"), false)]
#[case::built_bin_file_is_the_crate("bin/x.rs", Some("x"), false)]
#[case::other_bin_dir_hides_lib_when_built("bin/x/main.rs", Some("api"), false)]
#[case::built_bin_dir_is_the_crate("bin/x/main.rs", Some("x"), false)]
#[case::main_beside_lib_ignored("main.rs", None, true)]
#[case::main_beside_lib_built_is_the_crate("main.rs", Some("api"), false)]
fn library_alias_expands_past_other_binary_items(
    #[case] bin_file: &str,
    #[case] built: Option<&str>,
    #[case] expanded: bool,
) {
    let files = [
        ("lib.rs", LIB),
        ("routes.rs", "use super::ApiResponse;"),
        (bin_file, BIN_STRUCT),
    ];
    assert_eq!(expands(&files, built), expanded, "{bin_file} {built:?}");
}
