//! Where `#[route]` finds its handler (`module_fns::inline_module_of`, what it
//! stores as the handler's inline module), and what it reads for one. Split
//! out of `route_impl.rs` to keep that file under the 1000-line cap.

use std::fmt::Write as _;

use proc_macro2::LineColumn;
use quote::quote;

use super::*;
use crate::schema_macro::file_cache;

/// `inline_module_of` — what `#[route]` stores as the handler's
/// inline-module path — finds a route handler's enclosing inline module
/// (and the file root) in its source.  `#[route]` itself has no
/// call-site file under unit tests (`inline_module` is `None` there),
/// so this exercises the lookup, not the attribute.
#[test]
fn test_inline_module_of_locates_route_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("scoped_users.rs");
    let module_of = |line, column| {
        module_fns::inline_module_of(Some(&file), "scoped_list", LineColumn { line, column })
    };
    std::fs::write(
        &file,
        "pub mod v2 {\n    #[route(get)]\n    pub async fn scoped_list() {}\n}\n",
    )
    .unwrap();
    file_cache::bump_epoch();
    assert_eq!(module_of(3, 17), Some("v2".to_string()));
    std::fs::write(&file, "pub async fn scoped_list() {}\n").unwrap();
    file_cache::bump_epoch();
    assert_eq!(module_of(1, 13), Some(String::new()));
}

/// A budget: what `#[route]` derives from the crate's files for all handlers
/// of a file together. No return type here names an alias, so the file is
/// never parsed (a parse is what one `#[route]` per file used to pay most
/// for), only read once as tokens for the facts the collector needs of it too,
/// and once per file of the crate for the names an alias could have.
#[test]
fn handlers_that_name_no_alias_parse_no_file() {
    const HANDLERS: [&str; 4] = [
        "async fn list(Query(page): Query<Page>) -> Json<Vec<User>>",
        "async fn show(Path(id): Path<UserId>) -> Result<Json<User>, StatusCode>",
        "async fn index() -> &'static str",
        "async fn count() -> Json<u64>",
    ];
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "mod users;\ntype Ids = Vec<u32>;\n").unwrap();
    let file = src.join("users.rs");
    let mut text = String::from("mod tests { fn list() {} }\n");
    for handler in HANDLERS {
        let _ = writeln!(text, "pub {handler} {{ 1_usize as u64; todo!() }}");
    }
    std::fs::write(&file, text).unwrap();
    let _manifest = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir.path());

    let before = file_cache::derived_computes();
    for (index, handler) in HANDLERS.iter().enumerate() {
        file_cache::bump_epoch();
        let sig: syn::Signature = syn::parse_str(handler).unwrap();
        let line = index + 2;
        let at = LineColumn { line, column: 13 };
        let module = module_fns::inline_module_of(Some(&file), &sig.ident.to_string(), at);
        assert_eq!(module.as_deref(), Some(""), "{handler}");
        path_check::check_path_extractors(&sig, Some("/{id}"), Some(&file), module.as_deref())
            .unwrap();
        assert_eq!(
            ambiguous_handlers::stored_signature_for_handler(&sig, Some(&file), module.as_deref()),
            quote!(#sig).to_string()
        );
    }
    // `users.rs`: its facts, its struct index (`Path<UserId>`; empty, as the file
    // spells no `deny_unknown_fields`), its names; `lib.rs`: its names.
    assert_eq!(file_cache::derived_computes() - before, 4);
}
