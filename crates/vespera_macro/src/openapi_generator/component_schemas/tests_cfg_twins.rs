//! Ambiguous-alias checks against `#[route]` fns with cfg twins of the same name
//! (R56-MR2-L1): the stored route signature wins over a file twin.

use super::*;

/// A `cfg(test)` stub of a stored route, written before the production
/// `#[route]` fn of the same name, is not the route's signature: the stored
/// signature is used, so the stub's `Foo` is no false ambiguity (R56-MR2-L1).
#[test]
fn ambiguous_alias_ignores_a_cfg_twin_before_the_stored_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = vec![
        renamed("A", "Foo", "struct Foo { a: i32 }"),
        renamed("B", "Foo", "struct Foo { b: i32 }"),
    ];
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file_cache = HashMap::from([(
        "list.rs".to_string(),
        syn::parse_file(
            "#[cfg(test)] pub async fn list(Json(b): Json<Foo>) {}\n\
             #[cfg(not(test))] pub async fn list(Json(b): Json<Bar>) {}",
        )
        .unwrap(),
    )]);
    let storage = [crate::route_impl::StoredRouteInfo {
        own_test_only: false,
        fn_sig_str: "async fn list(Json(b): Json<Bar>)".to_string(),
        fn_name: "list".to_string(),
        method: Some("get".to_string()),
        ..Default::default()
    }];
    assert!(check_ambiguous_aliases(&metadata, &file_cache, &storage).is_ok());
}

/// A `cfg(test)` twin of a parsed route fn, written before the production fn,
/// is not read: with no stored route the file lookup must take the ungated fn,
/// not the stub's `Foo` (R57-MR2-L1).
#[test]
fn ambiguous_alias_skips_a_cfg_test_twin_of_a_parsed_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = vec![
        renamed("A", "Foo", "struct Foo { a: i32 }"),
        renamed("B", "Foo", "struct Foo { b: i32 }"),
    ];
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file_cache = HashMap::from([(
        "list.rs".to_string(),
        syn::parse_file(
            "#[cfg(test)] pub async fn list(Json(b): Json<Foo>) {}\n\
             pub async fn list(Json(b): Json<Bar>) {}",
        )
        .unwrap(),
    )]);
    assert!(check_ambiguous_aliases(&metadata, &file_cache, &[]).is_ok());
}

/// A statically inactive twin (`#[cfg(any())]`) of a parsed route fn is not
/// read either: the live fn's signature decides.
#[test]
fn ambiguous_alias_skips_a_statically_inactive_twin_of_a_parsed_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = vec![
        renamed("A", "Foo", "struct Foo { a: i32 }"),
        renamed("B", "Foo", "struct Foo { b: i32 }"),
    ];
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file_cache = HashMap::from([(
        "list.rs".to_string(),
        syn::parse_file(
            "#[cfg(any())] pub async fn list(Json(b): Json<Foo>) {}\n\
             pub async fn list(Json(b): Json<Bar>) {}",
        )
        .unwrap(),
    )]);
    assert!(check_ambiguous_aliases(&metadata, &file_cache, &[]).is_ok());
}
