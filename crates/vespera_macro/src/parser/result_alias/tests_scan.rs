//! The source pre-filter (`declares_type_named`) finds `type <name>` whatever
//! sits between the keyword and the name, comments included (sidecar of
//! `result_alias`; `use super::*` semantics).

use rstest::rstest;

use super::*;

#[rstest]
#[case::block_comment_between("type /* c */ Api = u8;", true)]
#[case::line_comment_between("type // c\nApi = u8;", true)]
#[case::comment_and_break("pub type /* a */\nApi<T> = T;", true)]
#[case::nested_module("mod inner { pub type Api = u8; }", true)]
#[case::string_mentions_pair("let s = \"type Api\";", false)]
#[case::comment_mentions_pair("// type Api = u8;", false)]
#[case::other_name_after_keyword("type Other = Api;", false)]
// Content the lexer rejects is not pre-filtered out: the parse decides.
#[case::unlexable_is_parsed("fn f() { \"unterminated", true)]
fn declares_type_named_reads_through_comments(#[case] content: &str, #[case] expected: bool) {
    assert_eq!(declares_type_named(content, "Api"), expected);
}

/// The crate-wide scan finds an alias declared with a comment between the
/// keyword and the name (`type /* c */ ApiResult<T> = ..`).
#[test]
fn crate_wide_lookup_reads_a_declaration_with_a_comment() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("error.rs"),
        "pub type /* c */ ApiResult<T> = Result<Json<T>, AppError>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();

    let mut sig: syn::Signature = syn::parse_str("fn h() -> ApiResult<User>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, None, Some(src)));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Result < Json < User > , AppError >"
    );
}

/// `use self::A as B; use self::B as A;` has no item behind either name: rustc
/// rejects the imports, and the expansion must stop instead of following the
/// renames forever (a proc-macro stack overflow). The return type stays as
/// written (R44-P1-L1, round 44).
#[test]
fn rename_cycle_without_an_item_stops_the_lookup() {
    let file: syn::File =
        syn::parse_str("use self::Api as Other; use self::Other as Api;").unwrap();
    let mut sig: syn::Signature = syn::parse_str("fn handler() -> Api<u8>").unwrap();
    assert!(!expand_return_type_alias(&mut sig, None, Some(&file), None));
    let output = &sig.output;
    assert_eq!(quote::quote!(#output).to_string(), "-> Api < u8 >");
}

/// The crate-wide scan reads a raw declaration (`pub type r#ApiResult<T>`)
/// as the alias `ApiResult`, so a handler in another file expands it (R59-P1-L1).
#[test]
fn crate_wide_lookup_reads_a_raw_alias_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("error.rs"),
        "pub type r#ApiResult<T> = Result<Json<T>, AppError>;",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();

    let mut sig: syn::Signature = syn::parse_str("fn h() -> ApiResult<User>").unwrap();
    assert!(expand_return_type_alias(&mut sig, None, None, Some(src)));
    let output = &sig.output;
    assert_eq!(
        quote::quote!(#output).to_string(),
        "-> Result < Json < User > , AppError >"
    );
}

/// Cargo's binary roots under `src/bin/` are separate crates: a same-named
/// alias there does not join the library's lookup. The binary being built
/// (`CARGO_BIN_NAME`) keeps its own, and a crate root declaring `mod bin;`
/// makes `src/bin/` part of the crate.
#[rstest]
#[case::other_binary_skipped("bin/admin.rs", "other", "", 1)]
#[case::built_binary_kept("bin/admin.rs", "admin", "", 2)]
#[case::other_binary_main_skipped("bin/admin/main.rs", "other", "", 1)]
#[case::built_binary_main_kept("bin/admin/main.rs", "admin", "", 2)]
#[case::declared_bin_module_kept("bin/admin.rs", "other", "mod bin;", 2)]
fn crate_wide_lookup_skips_other_binary_roots(
    #[case] bin_file: &str,
    #[case] built: &str,
    #[case] lib_rs: &str,
    #[case] expected: usize,
) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    let bin = src.join(bin_file);
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, "pub type ApiResult<T> = Result<T, String>;").unwrap();
    std::fs::write(
        src.join("api.rs"),
        "pub type ApiResult<T> = Result<Json<T>, ApiErr>;",
    )
    .unwrap();
    std::fs::write(src.join("lib.rs"), lib_rs).unwrap();
    let _bin = crate::env_access::test_env::set_var("CARGO_BIN_NAME", built);
    let found = scan_src_definitions(src, "ApiResult");
    assert_eq!(found.len(), expected, "{bin_file} {built} {lib_rs}");
    assert!(found.iter().any(|def| def.file.ends_with("api.rs")));
}
