//! The documented twins of a test build, end to end: the route document a
//! `cargo test` build writes (`documented_view` over the collected metadata,
//! the path builder reading the file ASTs the collector returns) describes the
//! `cfg(not(test))` route of a file and the production signature of a route
//! whose test-only twin shares its name (R96-MR0-M1, R96-MR0-M2).

use std::fs;

use tempfile::TempDir;

use super::*;
use crate::collector::{collect_metadata, test_scope};
use crate::route_impl::{StoredRouteInfo, stored_signature};

/// The stored entry `#[route]` would register for `fn_item` of `source`, the
/// signature the test build keeps.
fn stored_route(source: &str, index: usize, file: &std::path::Path) -> StoredRouteInfo {
    let parsed: syn::File = syn::parse_str(source).expect("valid source");
    let syn::Item::Fn(item) = &parsed.items[index] else {
        panic!("item {index} is not a fn");
    };
    let sig = stored_signature(&item.sig, None);
    StoredRouteInfo {
        fn_name: item.sig.ident.to_string(),
        method: Some("get".to_string()),
        file_path: Some(file.display().to_string()),
        fn_sig_str: quote::quote!(#sig).to_string(),
        own_test_only: test_scope::attrs_test_only(&item.attrs),
        ..Default::default()
    }
}

fn write_routes(dir: &TempDir, source: &str) -> std::path::PathBuf {
    let file = dir.path().join("users.rs");
    fs::write(&file, source).expect("write route file");
    crate::schema_macro::file_cache::bump_epoch();
    file
}

/// `list` is compiled in the test build; its `#[cfg(not(test))]` sibling
/// `legacy` is not, so only the collected metadata's twin documents it. The
/// test-build document describes `/users/legacy`, as `cargo build` does.
#[test]
fn not_test_route_is_documented_in_the_test_build_document() {
    const SOURCE: &str = "#[route(get)] pub async fn list() {}\n\
        #[cfg(not(test))]\n\
        #[route(get, path = \"/legacy\")]\n\
        pub async fn legacy() {}\n";
    let temp_dir = TempDir::new().expect("temp dir");
    let file = write_routes(&temp_dir, SOURCE);
    let stored = stored_route(SOURCE, 0, &file);

    let (metadata, file_asts) =
        collect_metadata(temp_dir.path(), "routes", std::slice::from_ref(&stored)).unwrap();
    let documented = test_scope::documented_view(&metadata);
    let doc = try_generate_openapi_doc_with_metadata(
        None,
        None,
        None,
        None,
        &documented,
        Some(file_asts),
        std::slice::from_ref(&stored),
    )
    .expect("document builds");

    let json = serde_json::to_value(&doc).expect("document serializes");
    let paths: Vec<&str> = json["paths"]
        .as_object()
        .expect("paths")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(paths, ["/users", "/users/legacy"]);
}

/// A `cfg(test)` stub and its production twin share a name. The stored test
/// entry must not stand in for the twin's signature: the document describes the
/// production `Path<u32>` parameter, not the test stub's `Path<String>`.
#[test]
fn test_only_twin_documents_the_production_signature() {
    const SOURCE: &str = "#[cfg(test)]\n\
        #[route(get, path = \"/{id}\")]\n\
        pub async fn stub(Path(id): Path<String>) -> String { id }\n\
        #[cfg(not(test))]\n\
        #[route(get, path = \"/{id}\")]\n\
        pub async fn stub(Path(id): Path<u32>) -> u32 { id }\n";
    let temp_dir = TempDir::new().expect("temp dir");
    let file = write_routes(&temp_dir, SOURCE);
    let stored = stored_route(SOURCE, 0, &file);

    let (metadata, file_asts) =
        collect_metadata(temp_dir.path(), "routes", std::slice::from_ref(&stored)).unwrap();
    let documented = test_scope::documented_view(&metadata);
    let doc = try_generate_openapi_doc_with_metadata(
        None,
        None,
        None,
        None,
        &documented,
        Some(file_asts),
        std::slice::from_ref(&stored),
    )
    .expect("document builds");

    let json = serde_json::to_value(&doc).expect("document serializes");
    let parameter = &json["paths"]["/users/{id}"]["get"]["parameters"][0];
    assert_eq!(parameter["schema"]["type"], "integer", "{parameter}");
}
