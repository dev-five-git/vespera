//! The nominal and module lookups of the alias expansion read the same crate
//! as the definition scan: another binary's `src/bin/**` or beside-lib
//! `src/main.rs` items are not the library's, so they never stop a library
//! alias from expanding (R68-P1-L1). The reverse holds in a binary build: the
//! binary does not see `src/lib.rs`, so the library's alias does not expand
//! there (R89-P1-L1). Sidecar of `result_alias`, `use super::*` semantics.

use rstest::rstest;

use super::*;

/// Expands `sig_src` (a handler's signature, with the `handler` file when
/// given) in a crate laid out as `files`, with `CARGO_BIN_NAME` `built` and
/// `CARGO_PKG_NAME` `api`: whether it expanded, and the return type after it.
fn expand_in(
    files: &[(&str, &str)],
    built: Option<&str>,
    handler: Option<&str>,
    sig_src: &str,
) -> (bool, String) {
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
    let handler = handler.map(|src| syn::parse_str::<syn::File>(src).unwrap());
    let mut sig: syn::Signature = syn::parse_str(sig_src).unwrap();
    let expanded = expand_return_type_alias(&mut sig, None, handler.as_ref(), Some(src));
    let output = &sig.output;
    (expanded, quote::quote!(#output).to_string())
}

/// Whether `ret` of a handler in `routes.rs` (a `use super::ApiResponse;`
/// file) expands in a crate laid out as `files` (see [`expand_in`]).
fn expands(files: &[(&str, &str)], built: Option<&str>) -> bool {
    expand_in(
        files,
        built,
        Some("use super::ApiResponse;"),
        "fn h() -> ApiResponse<User>",
    )
    .0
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

/// In a binary build the binary's own root (`src/bin/<name>.rs` or
/// `src/bin/<name>/main.rs`) is the crate root: `crate::ApiResponse` names
/// its struct, never the library's alias in `routes.rs` (R90-PARSER1-L1).
#[rstest]
#[case::bin_file("bin/admin.rs")]
#[case::bin_dir("bin/admin/main.rs")]
fn own_binary_root_is_the_crate_root(#[case] bin_file: &str) {
    let files = [
        ("lib.rs", "pub mod routes;"),
        (
            "routes.rs",
            "pub type ApiResponse<T> = Result<Json<T>, RoutesErr>;",
        ),
        (bin_file, BIN_STRUCT),
    ];
    // The handler lives in the binary's root file, as a real one does.
    let (expanded, output) = expand_in(
        &files,
        Some("admin"),
        Some(BIN_STRUCT),
        "fn h() -> crate::ApiResponse<u8>",
    );
    assert!(!expanded, "{bin_file}: {output}");
    assert_eq!(output, "-> crate :: ApiResponse < u8 >");
}

/// The binary's own root alias is the `crate::` target too (its file is
/// the root, so the alias is found there, not in a module).
#[test]
fn own_binary_root_alias_expands_for_crate_path() {
    let files = [
        ("lib.rs", "pub mod routes;"),
        (
            "bin/admin.rs",
            "pub type ApiResponse<T> = Result<Json<T>, AdminErr>;",
        ),
    ];
    let (expanded, output) = expand_in(
        &files,
        Some("admin"),
        None,
        "fn h() -> crate::ApiResponse<u8>",
    );
    assert!(expanded, "{output}");
    assert_eq!(output, "-> Result < Json < u8 > , AdminErr >");
}

/// Without a `src/lib.rs` the package's `src/main.rs` is a root of its
/// own: a build of another binary (`CARGO_BIN_NAME` differs from
/// `CARGO_PKG_NAME`) keeps it out, while the package's own build keeps it
/// (R90-PARSER1-L1).
#[rstest]
#[case::other_binary_built(Some("admin"), false)]
#[case::package_binary_built(Some("api"), true)]
fn main_without_library_is_the_package_binary_only(
    #[case] built: Option<&str>,
    #[case] expanded: bool,
) {
    let files = [
        (
            "main.rs",
            "pub type ApiResponse<T> = Result<Json<T>, AppError>;",
        ),
        ("bin/admin.rs", BIN_STRUCT),
    ];
    let (got, output) = expand_in(&files, built, None, "fn h() -> crate::ApiResponse<u8>");
    assert_eq!(got, expanded, "{built:?}: {output}");
}
