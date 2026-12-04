//! The nominal and module lookups of the alias expansion read the same crate
//! as the definition scan: another binary's `src/bin/**` or beside-lib
//! `src/main.rs` items are not the library's, so they never stop a library
//! alias from expanding (R68-P1-L1). The reverse holds in a binary build: the
//! binary does not see `src/lib.rs`, so the library's alias does not expand
//! there (R89-P1-L1). A `[[bin]]` table's `path` decides which file is the
//! built binary's root (R91-PARSER1-M1). Sidecar of `result_alias`, `use
//! super::*` semantics.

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
    expand_in_manifest(None, files, built, handler, sig_src)
}

/// [`expand_in`] with `manifest` as the package's `Cargo.toml`. The crate's
/// `src/` is `<tempdir>/src`, so the manifest directory is the tempdir, as in
/// a real build.
fn expand_in_manifest(
    manifest: Option<&str>,
    files: &[(&str, &str)],
    built: Option<&str>,
    handler: Option<&str>,
    sig_src: &str,
) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    if let Some(manifest) = manifest {
        std::fs::write(dir.path().join("Cargo.toml"), manifest).unwrap();
    }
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
    let expanded = expand_return_type_alias(&mut sig, None, handler.as_ref(), Some(&src));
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
const BIN_ALIAS: &str = "pub type ApiResponse<T> = Result<Json<T>, BinErr>;";

/// The library's alias expands past a binary's same-named struct in a library
/// build (the other binary roots are not the library's, so they never stop
/// it). In a binary build the library is another crate (`lib.rs` is not the
/// binary's), so its alias does not expand there (R89-P1-L1): the row checks
/// that, a `lib.rs` wrongly kept in a binary build would expand it. The
/// binary-build rows that depend on which binary root is the crate are in
/// [`binary_build_crate_alias_is_the_built_root`].
#[rstest]
#[case::library_build_other_bin_file_ignored("bin/x.rs", None, true)]
#[case::library_build_main_beside_lib_ignored("main.rs", None, true)]
#[case::lib_is_not_the_binary_crate("bin/x.rs", Some("api"), false)]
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

/// In a binary build the crate is the built binary's root, so `crate::
/// ApiResponse` expands the alias defined in that file and only there: an
/// alias in another binary's root (`bin/x.rs`, `bin/x/main.rs`, a beside-lib
/// `main.rs` that is not built) is not the crate's and does not expand. Each
/// row flips if the root classification of [`binary_roots`] flips
/// (R92-PARSER1-T1: the alias, not a struct, sits in the candidate root).
#[rstest]
#[case::other_bin_file_alias_ignored("bin/x.rs", Some("api"), false)]
#[case::other_built_bin_file_alias_ignored("bin/x.rs", Some("other"), false)]
#[case::built_bin_file_alias_is_the_crate("bin/x.rs", Some("x"), true)]
#[case::other_bin_dir_alias_ignored("bin/x/main.rs", Some("api"), false)]
#[case::built_bin_dir_alias_is_the_crate("bin/x/main.rs", Some("x"), true)]
#[case::main_beside_lib_built_alias_is_the_crate("main.rs", Some("api"), true)]
#[case::main_beside_lib_other_built_alias_ignored("main.rs", Some("other"), false)]
fn binary_build_crate_alias_is_the_built_root(
    #[case] bin_file: &str,
    #[case] built: Option<&str>,
    #[case] expanded: bool,
) {
    let files = [("lib.rs", "pub mod routes;"), (bin_file, BIN_ALIAS)];
    let (got, output) = expand_in(&files, built, None, "fn h() -> crate::ApiResponse<u8>");
    assert_eq!(got, expanded, "{bin_file} {built:?}: {output}");
    if expanded {
        assert_eq!(output, "-> Result < Json < u8 > , BinErr >");
    } else {
        assert_eq!(output, "-> crate :: ApiResponse < u8 >");
    }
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

/// R91-PARSER1-M1: a `[[bin]]` table whose `path` is the binary's root roots
/// that file even when its name differs from the file stem (`name =
/// "tool-cli"`, `path = "src/bin/tool.rs"`), and a declared directory root
/// roots its `main.rs`. `crate::ApiResponse` there names the struct, not the
/// library alias of `routes.rs`.
#[rstest]
#[case::declared_file("src/bin/tool.rs", "bin/tool.rs")]
#[case::declared_dir("src/bin/tool/main.rs", "bin/tool/main.rs")]
fn declared_bin_path_is_the_crate_root(#[case] declared: &str, #[case] bin_file: &str) {
    let manifest = format!("[[bin]]\nname = \"tool-cli\"\npath = \"{declared}\"\n");
    let files = [
        ("lib.rs", "pub mod routes;"),
        (
            "routes.rs",
            "pub type ApiResponse<T> = Result<Json<T>, RoutesErr>;",
        ),
        (bin_file, BIN_STRUCT),
    ];
    let (expanded, output) = expand_in_manifest(
        Some(&manifest),
        &files,
        Some("tool-cli"),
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

const SERVER_MANIFEST: &str = "[[bin]]\nname = \"server\"\npath = \"src/main.rs\"\n";

/// Without a `src/lib.rs` the package's `src/main.rs` is a root of its
/// own. A build of another binary keeps it out, and the package's own build
/// keeps it (R90-PARSER1-L1). A `[[bin]]` table whose `path` is `src/main.rs`
/// makes it the root of that binary, whatever the package is named
/// (R91-PARSER1-M1).
#[rstest]
#[case::other_binary_built(None, Some("admin"), false)]
#[case::package_binary_built(None, Some("api"), true)]
#[case::declared_binary_built(Some(SERVER_MANIFEST), Some("server"), true)]
#[case::declared_main_not_built(Some(SERVER_MANIFEST), Some("admin"), false)]
fn main_without_library_is_the_built_binary_only(
    #[case] manifest: Option<&str>,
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
    let (got, output) = expand_in_manifest(
        manifest,
        &files,
        built,
        None,
        "fn h() -> crate::ApiResponse<u8>",
    );
    assert_eq!(got, expanded, "{built:?}: {output}");
    if expanded {
        assert_eq!(output, "-> Result < Json < u8 > , AppError >");
    }
}

/// R93-PARSER1-M1: a `[[bin]]` `path` naming a file directly under `src/bin/`
/// roots that file's directory too. `tool/helper.rs`, loaded by the root's
/// `mod helper;`, is the built binary's module, not another binary's root, so
/// the alias it defines expands for `crate::helper::`.
#[test]
fn declared_bin_file_roots_its_directory_modules() {
    let manifest = "[[bin]]\nname = \"tool\"\npath = \"src/bin/tool.rs\"\n";
    let files = [
        ("bin/tool.rs", "mod helper;"),
        (
            "bin/tool/helper.rs",
            "pub type ApiResponse<T> = Result<Json<T>, ToolErr>;",
        ),
    ];
    let (expanded, output) = expand_in_manifest(
        Some(manifest),
        &files,
        Some("tool"),
        None,
        "fn h() -> crate::helper::ApiResponse<u8>",
    );
    assert!(expanded, "{output}");
    assert_eq!(output, "-> Result < Json < u8 > , ToolErr >");
}

/// R93-PARSER1-L1: the `[[bin]]` manifest is read through the file cache, so
/// the crate-wide scan memo sees a `path` edit alone. The same `src/` with a
/// new `Cargo.toml` makes the built root another file: the memoised alias is
/// not served any more.
#[test]
fn manifest_edit_invalidates_the_scan_memo() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let files = [
        ("bin/tool.rs", "mod helper;"),
        (
            "bin/tool/helper.rs",
            "pub type ApiResponse<T> = Result<Json<T>, ToolErr>;",
        ),
    ];
    for (path, content) in files {
        let path = src.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "api");
    let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", "tool");
    let expand = || {
        crate::schema_macro::file_cache::bump_epoch();
        let mut sig: syn::Signature = syn::parse_str("fn h() -> ApiResponse<u8>").unwrap();
        expand_return_type_alias(&mut sig, None, None, Some(src.as_path()));
        let output = &sig.output;
        quote::quote!(#output).to_string()
    };
    let manifest = dir.path().join("Cargo.toml");
    std::fs::write(
        &manifest,
        "[[bin]]\nname = \"tool\"\npath = \"src/bin/tool.rs\"\n",
    )
    .unwrap();
    assert_eq!(expand(), "-> Result < Json < u8 > , ToolErr >");
    std::fs::write(
        &manifest,
        "[[bin]]\nname = \"tool\"\npath = \"src/bin/other.rs\"\n",
    )
    .unwrap();
    assert_eq!(expand(), "-> ApiResponse < u8 >");
}
