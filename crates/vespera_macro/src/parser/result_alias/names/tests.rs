//! The alias-name gate never changes a lookup's result: differential runs of
//! the gated and the ungated expansion over generated crates and the
//! repository's own sources, plus the token scan itself.

use std::path::Path;

use rstest::rstest;

use super::*;
use crate::parser::result_alias::expand_return_type_alias;

/// `sig` expanded with the gate on or off: whether it changed, and the
/// return type's tokens.
fn expand(
    sig: &syn::Signature,
    path: Option<&Path>,
    file: Option<&syn::File>,
    src: Option<&Path>,
    gate_off: bool,
) -> (bool, String) {
    GATE_OFF.with(|off| off.set(gate_off));
    let mut sig = sig.clone();
    let changed =
        crate::parser::with_parse_memo(|| expand_return_type_alias(&mut sig, path, file, src));
    GATE_OFF.with(|off| off.set(false));
    let output = &sig.output;
    (changed, quote::quote!(#output).to_string())
}

/// Every fn signature among `items` (inline modules and impls included).
fn signatures(items: &[syn::Item], out: &mut Vec<syn::Signature>) {
    for item in items {
        match item {
            syn::Item::Fn(function) => out.push(function.sig.clone()),
            syn::Item::Impl(item_impl) => {
                for item in &item_impl.items {
                    if let syn::ImplItem::Fn(function) = item {
                        out.push(function.sig.clone());
                    }
                }
            }
            syn::Item::Mod(syn::ItemMod {
                content: Some((_, inner)),
                ..
            }) => signatures(inner, out),
            _ => {}
        }
    }
}

/// Gated == ungated for every signature of `file` (under `src`), and a
/// `false` pre-check means the ungated expansion leaves it unchanged.
fn assert_same_for_file(path: &Path, src: &Path) -> usize {
    let Ok(content) = std::fs::read_to_string(path) else {
        return 0;
    };
    let Ok(file) = syn::parse_file(&content) else {
        return 0;
    };
    let mut sigs = Vec::new();
    signatures(&file.items, &mut sigs);
    for sig in &sigs {
        let gated = expand(sig, Some(path), Some(&file), Some(src), false);
        let ungated = expand(sig, Some(path), Some(&file), Some(src), true);
        assert_eq!(gated, ungated, "{} in {}", sig.ident, path.display());
        if !return_type_may_name_alias(sig, path, Some(src)) {
            assert!(
                !ungated.0,
                "pre-check missed {} in {}",
                sig.ident,
                path.display()
            );
        }
    }
    sigs.len()
}

/// The crate the generated cases resolve in: aliases, renames, re-exports,
/// globs, a nested module and a macro-generated alias (`mk!(MacroAlias)`,
/// which no lookup reads, gated or not).
const CRATE: &[(&str, &str)] = &[
    (
        "lib.rs",
        "pub mod error; pub mod models; pub mod api; mod gen; mod routes;\n\
         pub use error::AppResult as Reexported;\n\
         macro_rules! mk { ($n:ident) => { pub type $n<T> = Result<T, MacroErr>; } }\n\
         mk!(MacroAlias);",
    ),
    (
        "error.rs",
        "pub type AppResult<T> = Result<Json<T>, AppError>;\n\
         pub type Result<T, E = AppError> = std::result::Result<T, E>;\n\
         pub struct AppError;",
    ),
    (
        "models.rs",
        "pub struct User; pub type UserList = Vec<User>; pub use crate::error::*;",
    ),
    (
        "api/mod.rs",
        "pub mod v2; pub use crate::error::AppResult as ApiResponse;",
    ),
    (
        "api/v2.rs",
        "pub type ApiResult<T> = Json<Envelope<T>>; pub struct Envelope<T>(T);",
    ),
    ("gen.rs", "type Local = u8;"),
];

const PREAMBLES: &[&str] = &[
    "",
    "use crate::error::*;",
    "use crate::models::*;",
    "use crate::error::AppResult as R;",
    "use crate::api::v2;",
    "use crate::api::ApiResponse;",
    "use axum::response::Result;",
    "mod inner { pub type Inner = u8; } use self::inner::Inner as Renamed;",
    "use super::*;",
    "pub use crate::error::AppResult as Chained; use self::Chained as Again;",
];

const RETURNS: &[&str] = &[
    "AppResult<User>",
    "R<User>",
    "Result<User>",
    "Result<User, AppError>",
    "v2::ApiResult<User>",
    "crate::error::AppResult<User>",
    "super::AppResult<User>",
    "ApiResponse<User>",
    "Reexported<User>",
    "Again<User>",
    "MacroAlias<User>",
    "Json<UserList>",
    "Json<Vec<UserList>>",
    "(StatusCode, Json<UserList>)",
    "Renamed",
    "Local",
    "Inner",
    "User",
    "Unknown<User>",
];

#[test]
fn gated_lookup_matches_the_ungated_one_on_generated_crates() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir_all(src.join("api")).unwrap();
    for (name, content) in CRATE {
        std::fs::write(src.join(name), content).unwrap();
    }
    let routes = src.join("routes.rs");
    let mut expanded = 0;
    for preamble in PREAMBLES {
        for ret in RETURNS {
            std::fs::write(
                &routes,
                format!("{preamble}\npub async fn h() -> {ret} {{ todo!() }}"),
            )
            .unwrap();
            crate::schema_macro::file_cache::bump_epoch();
            assert_same_for_file(&routes, src);
            let sig: syn::Signature = syn::parse_str(&format!("fn h() -> {ret}")).unwrap();
            expanded += usize::from(expand(&sig, None, None, Some(src), false).0);
            // Without the handler's file, and without `src/`.
            assert_eq!(
                expand(&sig, None, None, Some(src), false),
                expand(&sig, None, None, Some(src), true),
                "{ret} without a file"
            );
            let file = syn::parse_file(preamble).unwrap();
            assert_eq!(
                expand(&sig, None, Some(&file), None, false),
                expand(&sig, None, Some(&file), None, true),
                "{preamble} {ret} without src"
            );
        }
    }
    // The cases do expand: the gate is not trivially closed.
    assert!(expanded > 0);
}

/// The repository's own crates: every fn of every source file, against its
/// crate's `src/`.
#[rstest]
#[case::axum_example("../../examples/axum-example/src")]
#[case::rust_jni_demo("../../examples/rust-jni-demo/src")]
#[case::vespera("../vespera/src")]
fn gated_lookup_matches_the_ungated_one_on_the_repository(#[case] relative: &str) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    crate::schema_macro::file_cache::bump_epoch();
    let mut checked = 0;
    let mut pending = vec![src.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                checked += assert_same_for_file(&path, &src);
            }
        }
    }
    assert!(checked > 0, "no signature under {}", src.display());
}

#[rstest]
#[case::type_items("pub type A = u8; mod m { type r#B<T> = T; }", &["A", "B"], &[], &["m"])]
#[case::renames("use a::{X as Y, r#Z as r#W}; pub use b::{c::{D as E}, F};", &[], &["Y", "W", "E"], &[])]
#[case::casts_rename_nothing("use a::B; fn f() { <T as Trait>::g(x as u64); } use c::D as E;", &[], &["E"], &[])]
#[case::renames_in_a_body("macro_rules! m { () => { use a::B as C; x as u64 } }", &[], &["C"], &[])]
#[case::keyword_then_punct("type = ; as ; mod {}", &[], &[], &[])]
#[case::raw_keyword_is_no_keyword("r#type A; r#as B; r#mod C;", &[], &[], &[])]
#[case::raw_module("mod r#api;", &[], &[], &["api"])]
fn file_names_reads_types_renames_and_modules(
    #[case] content: &str,
    #[case] types: &[&str],
    #[case] renames: &[&str],
    #[case] mods: &[&str],
) {
    let names = FileNames::read(content);
    let set = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    assert!(names.lexed);
    assert_eq!(names.types, set(types));
    assert_eq!(names.renames, set(renames));
    assert_eq!(names.mods, set(mods));
}

/// A file the lexer rejects, or one that cannot be read, may declare any
/// `type` / `mod`; a lexed one only what it spells.
#[test]
fn module_and_type_checks_fall_back_on_unknown_files() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.rs");
    let good = dir.path().join("good.rs");
    std::fs::write(&bad, "mod a; \"unterminated").unwrap();
    std::fs::write(&good, "mod a; type T = u8;").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert!(may_declare_mod(&bad, "z"));
    assert!(may_declare_mod(&dir.path().join("missing.rs"), "z"));
    assert!(may_declare_mod(&good, "a"));
    assert!(!may_declare_mod(&good, "z"));
    assert!(file_names(&bad).unwrap().may_declare_type("Z"));
    assert!(!file_names(&good).unwrap().may_declare_type("Z"));
}

/// Content the lexer rejects makes the crate's names unknown: every name may
/// then be an alias, from the crate and from the file pre-check alike.
#[test]
fn an_unlexable_file_lets_every_name_through() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(src.join("lib.rs"), "fn f() { \"unterminated").unwrap();
    std::fs::write(src.join("ok.rs"), "pub type A = u8;").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let names = AliasNames::new(None, Some(src));
    assert!(names.may_be_alias("Anything"));
    let sig: syn::Signature = syn::parse_str("fn h() -> Anything").unwrap();
    assert!(return_type_may_name_alias(
        &sig,
        &src.join("lib.rs"),
        Some(src)
    ));
}

/// The pre-check: no return type, a name nobody declares, one the handler's
/// file or the crate declares, a nested position, an unreadable file.
#[rstest]
#[case::no_return_type("fn h()", "", false)]
#[case::unknown_name("fn h() -> Json<User>", "", false)]
#[case::cast_target("fn h() -> Json<u64>", "fn f(n: usize) -> u64 { n as u64 }", false)]
#[case::file_alias("fn h() -> Api<User>", "type Api<T> = T;", true)]
#[case::file_rename("fn h() -> Api<User>", "use x::Y as Api;", true)]
#[case::crate_alias("fn h() -> Shared<User>", "", true)]
#[case::nested_result_argument("fn h() -> Result<Json<u8>, Shared>", "", true)]
#[case::nested_body_container("fn h() -> Json<Vec<Option<Shared>>>", "", true)]
#[case::nested_body_array("fn h() -> Json<[Shared; 2]>", "", true)]
#[case::nested_tuple("fn h() -> (StatusCode, Shared)", "", true)]
#[case::nested_paren("fn h() -> (Shared)", "", true)]
#[case::top_level_array_no_position("fn h() -> [Shared; 2]", "", false)]
#[case::opaque_wrapper_no_position("fn h() -> Html<Shared>", "", false)]
fn pre_check_reads_file_and_crate_names(
    #[case] sig: &str,
    #[case] file: &str,
    #[case] expected: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(src.join("lib.rs"), "pub type Shared = u8;").unwrap();
    let handler = src.join("handler.rs");
    std::fs::write(&handler, file).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let sig: syn::Signature = syn::parse_str(sig).unwrap();
    assert_eq!(
        return_type_may_name_alias(&sig, &handler, Some(src)),
        expected
    );
    // Without `src/`, only the file's own names count.
    if file.is_empty() && expected {
        assert!(!return_type_may_name_alias(&sig, &handler, None));
    }
    // An unreadable file may declare anything (at a position an alias can
    // apply to).
    if crate::parser::needs_alias_expansion(&sig) {
        assert!(return_type_may_name_alias(
            &sig,
            &src.join("missing.rs"),
            None
        ));
    }
}

/// The union is scanned once while `src/` is unchanged, and again after an
/// edit adds a name (seen by the next invocation).
#[test]
fn crate_names_are_memoised_until_src_changes() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::write(src.join("lib.rs"), "pub type A = u8;").unwrap();
    let scans = || NAME_SCANS.with(std::cell::Cell::get);
    let before = scans();
    for _ in 0..3 {
        crate::schema_macro::file_cache::bump_epoch();
        let names = AliasNames::new(None, Some(src));
        assert!(names.may_be_alias("A"));
        assert!(!names.may_be_alias("B"));
    }
    assert_eq!(scans() - before, 1);
    std::fs::write(src.join("lib.rs"), "pub type A = u8; use x::Y as B;").unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    assert!(AliasNames::new(None, Some(src)).may_be_alias("B"));
    assert_eq!(scans() - before, 2);
}
