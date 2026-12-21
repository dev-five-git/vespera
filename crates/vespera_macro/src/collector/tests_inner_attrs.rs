//! L6: a route fn's leading INNER attributes (`#![cfg(..)]`, `//!` docs at the
//! top of its body) are attributes of the fn, in `syn::ItemFn::attrs` and for
//! rustc. The collector reads route files through a parse that skips fn
//! bodies: it must see them like the full parse does.

use std::fs;

use super::*;

const SOURCE: &str = r#"
pub struct NotAFn;

#[route(get)]
pub async fn list() -> String {
    #![cfg(not(test))]
    //! Lists the users.
    //!
    //! Only outside the test build.
    String::new()
}

#[route(post)]
pub async fn stub() -> String {
    #![cfg(test)]
    String::new()
}
"#;

/// The `not(test)` route the shallow facts document is the one the full parse
/// documents: same gate, same summary and description.
#[test]
fn inner_cfg_and_docs_reach_the_documented_twin() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("users.rs");
    fs::write(&file, SOURCE).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let place = ("src/routes/users.rs", "/users", "routes::users");

    let documented = unstored_not_test_routes(&file, place, &[], &[]);
    assert_eq!(documented.len(), 1, "the `not(test)` fn, not the test stub");
    assert_eq!(documented[0].function_name, "list");
    assert_eq!(documented[0].summary.as_deref(), Some("Lists the users."));
    assert_eq!(
        documented[0].description.as_deref(),
        Some("Only outside the test build.")
    );

    let full = syn::parse_file(SOURCE).unwrap();
    let route_fns: Vec<file_facts::RouteFn> = full
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Fn(function) => file_facts::RouteFn::of(function),
            _ => None,
        })
        .collect();
    let from_full = not_test_twin_routes(&route_fns, place, &[], &[]);
    assert_eq!(
        serde_json::to_string(&documented).unwrap(),
        serde_json::to_string(&from_full).unwrap(),
        "the shallow facts equal the full parse"
    );
}

/// The test-only verdict of each fn follows its inner `#![cfg(..)]` too.
#[test]
fn inner_cfg_decides_the_test_only_verdict() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join("users.rs");
    fs::write(&file, SOURCE).unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let defs = test_scope::fn_definitions(&file);
    let full = syn::parse_file(SOURCE).unwrap();
    let expected: Vec<bool> = full
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Fn(function) => Some(test_scope::fn_test_only(&function.attrs)),
            _ => None,
        })
        .collect();
    assert_eq!(expected, [false, true]);
    assert_eq!(
        defs.iter().map(|def| def.test_only).collect::<Vec<_>>(),
        expected
    );
}
