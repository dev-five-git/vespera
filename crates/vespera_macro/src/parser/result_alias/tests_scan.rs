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
/// makes `src/bin/` part of the crate. A file in a binary's subdirectory
/// (`bin/tool/report.rs`) belongs to the binary named by the directory
/// (R67-P1-M1).
#[rstest]
#[case::other_binary_skipped("bin/admin.rs", Some("other"), "", 1)]
#[case::built_binary_kept("bin/admin.rs", Some("admin"), "", 2)]
#[case::other_binary_main_skipped("bin/admin/main.rs", Some("other"), "", 1)]
#[case::built_binary_main_kept("bin/admin/main.rs", Some("admin"), "", 2)]
#[case::other_binary_module_skipped("bin/tool/report.rs", Some("other"), "", 1)]
#[case::built_binary_module_kept("bin/tool/report.rs", Some("tool"), "", 2)]
#[case::library_build_module_skipped("bin/tool/report.rs", None, "", 1)]
#[case::declared_bin_module_kept("bin/admin.rs", Some("other"), "mod bin;", 2)]
fn crate_wide_lookup_skips_other_binary_roots(
    #[case] bin_file: &str,
    #[case] built: Option<&str>,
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
    let _bin = built.map_or_else(
        || crate::env_access::test_env::remove_var("CARGO_BIN_NAME"),
        |name| crate::env_access::test_env::set_var("CARGO_BIN_NAME", name),
    );
    let found = scan_src_definitions(src, "ApiResult");
    assert_eq!(found.len(), expected, "{bin_file} {built:?} {lib_rs}");
    assert!(found.iter().any(|def| def.file.ends_with("api.rs")));
}

/// Beside a `src/lib.rs`, `src/main.rs` is the package's own binary crate (named
/// after the package): its alias does not join the library's `crate::` lookup,
/// and only the build of that binary keeps it. A crate with no library keeps
/// its `main.rs` as the crate root (R67-P1-L1).
#[rstest]
#[case::library_build_skips_main(true, None, 1)]
#[case::other_binary_skips_main(true, Some("other"), 1)]
#[case::own_binary_keeps_main(true, Some("vespera_app"), 2)]
#[case::main_only_crate_keeps_main(false, None, 2)]
fn crate_wide_lookup_skips_main_beside_lib(
    #[case] has_lib: bool,
    #[case] built: Option<&str>,
    #[case] expected: usize,
) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("main.rs"),
        "pub type ApiResult<T> = Result<T, CliError>;",
    )
    .unwrap();
    std::fs::write(
        src.join("api.rs"),
        "pub type ApiResult<T> = Result<Json<T>, ApiErr>;",
    )
    .unwrap();
    if has_lib {
        std::fs::write(src.join("lib.rs"), "").unwrap();
    }
    let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "vespera_app");
    let _bin = built.map_or_else(
        || crate::env_access::test_env::remove_var("CARGO_BIN_NAME"),
        |name| crate::env_access::test_env::set_var("CARGO_BIN_NAME", name),
    );
    let found = scan_src_definitions(src, "ApiResult");
    assert_eq!(found.len(), expected, "{has_lib} {built:?}");
    assert!(found.iter().any(|def| def.file.ends_with("api.rs")));
}

/// In a binary build `src/lib.rs` is the library crate's root, not a file of
/// the binary (R89-P1-L1): the library's `ApiResult` and the binary's own
/// `ApiResult` in `main.rs` are two roots, so only one may be read. A library
/// build keeps `lib.rs` and skips `main.rs` (beside it).
#[rstest]
#[case::library_build_keeps_lib(None, "lib.rs")]
#[case::binary_build_skips_lib(Some("api"), "main.rs")]
fn crate_wide_lookup_skips_lib_in_a_binary_build(
    #[case] built: Option<&str>,
    #[case] expected_file: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("lib.rs"),
        "pub type ApiResult<T> = Result<Json<T>, LibErr>;",
    )
    .unwrap();
    std::fs::write(
        src.join("main.rs"),
        "type ApiResult<T> = Result<Json<T>, BinErr>;",
    )
    .unwrap();
    let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "api");
    let _bin = built.map_or_else(
        || crate::env_access::test_env::remove_var("CARGO_BIN_NAME"),
        |name| crate::env_access::test_env::set_var("CARGO_BIN_NAME", name),
    );
    let found = scan_src_definitions(src, "ApiResult");
    assert_eq!(found.len(), 1, "{built:?}");
    assert!(found[0].file.ends_with(expected_file), "{built:?}");
}

/// The crate-wide definition memo is keyed by the build identity too: one
/// process can expand the library (`CARGO_BIN_NAME` unset, `lib.rs` is the
/// root) and a binary (`admin`, `bin/admin.rs` is the root) over the same
/// `src/` unchanged, and each must read its own roots (R95-PARSER1-L1).
#[test]
fn crate_wide_memo_is_keyed_by_the_build_identity() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(
        src.join("lib.rs"),
        "pub type ApiResult<T> = Result<Json<T>, LibErr>;",
    )
    .unwrap();
    std::fs::create_dir_all(src.join("bin")).unwrap();
    std::fs::write(
        src.join("bin/admin.rs"),
        "pub type ApiResult<T> = Result<Json<T>, BinErr>;",
    )
    .unwrap();
    let _pkg = crate::env_access::test_env::set_var("CARGO_PKG_NAME", "api");
    let found_as = |built: Option<&str>| {
        let _bin = built.map_or_else(
            || crate::env_access::test_env::remove_var("CARGO_BIN_NAME"),
            |name| crate::env_access::test_env::set_var("CARGO_BIN_NAME", name),
        );
        crate::schema_macro::file_cache::bump_epoch();
        src_definitions(src, "ApiResult")
    };

    let library = found_as(None);
    assert_eq!(library.len(), 1);
    assert!(library[0].file.ends_with("lib.rs"));

    let admin = found_as(Some("admin"));
    assert_eq!(admin.len(), 1);
    assert!(admin[0].file.ends_with("admin.rs"));

    let library_again = found_as(None);
    assert!(library_again[0].file.ends_with("lib.rs"));
}

/// Inside [`with_parse_memo`] a file is parsed once however often it is asked
/// for (a nested scope shares the memo, a missing file is memoised as `None`),
/// a served parse still reports its file to an enclosing tracked computation,
/// and the memo ends with the outermost scope.
#[test]
fn parse_memo_parses_each_file_once_within_its_scope() {
    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("a.rs");
    let missing = dir.path().join("missing.rs");
    std::fs::write(&file, "pub type Api = u8;\nfn f() -> u8 { 1 }\n").unwrap();
    file_cache::bump_epoch();
    let tokens =
        |parsed: Option<Rc<syn::File>>| parsed.map(|file| quote::quote!(#file).to_string());
    let expected = tokens(file_cache::get_shallow_parsed_file(&file).map(Rc::new));
    assert!(expected.is_some());

    let tracked = with_parse_memo(|| {
        assert_eq!(tokens(parse_items(&file)), expected, "first parse");
        assert_eq!(tokens(parse_items(&file)), expected, "served from the memo");
        assert_eq!(
            with_parse_memo(|| tokens(parse_items(&file))),
            expected,
            "a nested scope shares the memo"
        );
        assert!(parse_items(&missing).is_none());
        assert!(
            parse_items(&missing).is_none(),
            "a missing file is memoised"
        );
        file_cache::Tracked::compute(|| parse_items(&file).is_some())
    });
    PARSE_MEMO.with(|memo| assert!(memo.borrow().is_none(), "the memo ends with the scope"));
    assert_eq!(
        tokens(parse_items(&file)),
        expected,
        "outside a scope: a plain parse"
    );

    // The served parse was recorded as an input: an edit invalidates it.
    let mut tracked = tracked;
    std::fs::write(&file, "pub type Api = u16;\n").unwrap();
    file_cache::bump_epoch();
    assert_eq!(tracked.get(), None);
}

/// A panic inside the outermost scope still ends the memo.
#[test]
fn parse_memo_ends_when_its_scope_unwinds() {
    let caught = std::panic::catch_unwind(|| with_parse_memo(|| panic!("boom")));
    assert!(caught.is_err());
    PARSE_MEMO.with(|memo| assert!(memo.borrow().is_none()));
}
