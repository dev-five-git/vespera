//! Ambiguous-alias checks against `#[route]` fns with cfg twins of the same name
//! (R56-MR2-L1): the stored route signature wins over a file twin.

use rstest::rstest;

use super::*;

/// A `cfg(test)` stub of a stored route, written before the production
/// `#[route]` fn of the same name, is not the route's signature: the stored
/// signature is used, so the stub's `Foo` is no false ambiguity (R56-MR2-L1).
#[test]
fn ambiguous_alias_ignores_a_cfg_twin_before_the_stored_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = renamed_twins();
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file = "#[cfg(test)] pub async fn list(Json(b): Json<Foo>) {}\n\
                #[cfg(not(test))] pub async fn list(Json(b): Json<Bar>) {}";
    let storage = [crate::route_impl::StoredRouteInfo {
        own_test_only: false,
        fn_sig_str: "async fn list(Json(b): Json<Bar>)".to_string(),
        fn_name: "list".to_string(),
        method: Some("get".to_string()),
        ..Default::default()
    }];
    let result = document(&metadata, &[("list.rs", file)], &storage);
    assert!(result.is_ok(), "{result:?}");
}

/// A `cfg(test)` twin of a parsed route fn, written before the production fn,
/// is not read: with no stored route the file lookup must take the ungated fn,
/// not the stub's `Foo` (R57-MR2-L1).
#[test]
fn ambiguous_alias_skips_a_cfg_test_twin_of_a_parsed_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = renamed_twins();
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file = "#[cfg(test)] pub async fn list(Json(b): Json<Foo>) {}\n\
                pub async fn list(Json(b): Json<Bar>) {}";
    let result = document(&metadata, &[("list.rs", file)], &[]);
    assert!(result.is_ok(), "{result:?}");
}

/// A statically inactive twin (`#[cfg(any())]`) of a parsed route fn is not
/// read either: the live fn's signature decides.
#[test]
fn ambiguous_alias_skips_a_statically_inactive_twin_of_a_parsed_route() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = renamed_twins();
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file = "#[cfg(any())] pub async fn list(Json(b): Json<Foo>) {}\n\
                pub async fn list(Json(b): Json<Bar>) {}";
    let result = document(&metadata, &[("list.rs", file)], &[]);
    assert!(result.is_ok(), "{result:?}");
}

/// Two cfg-undecided twins of a parsed route fn, `cfg(not(test))` (`Foo`) and
/// `cfg(test)` (`Bar`): which one the compiler keeps is not known, so no
/// operation is built from either and `Foo` is never documented as one of the
/// renames (R58-MR2-1), in either order.
#[rstest]
#[case::production_twin_first(
    "#[cfg(not(test))] pub async fn list(Json(b): Json<Foo>) {}\n\
     #[cfg(test)] pub async fn list(Json(b): Json<Bar>) {}"
)]
#[case::test_twin_first(
    "#[cfg(test)] pub async fn list(Json(b): Json<Bar>) {}\n\
     #[cfg(not(test))] pub async fn list(Json(b): Json<Foo>) {}"
)]
fn undecided_cfg_twins_document_no_operation_in_either_order(#[case] source: &str) {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = renamed_twins();
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let document = document(&metadata, &[("list.rs", source)], &[]).unwrap();
    assert_eq!(document["paths"], json!({}));
}

/// An ungated fn wins over an undecided `cfg(test)` stub that names `Foo`,
/// wherever the stub is written, so the stub adds no false ambiguity
/// (R58-MR2-1 keeps the R57-MR2-L1 behaviour).
#[test]
fn ambiguous_alias_prefers_an_ungated_fn_over_an_undecided_stub() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs = renamed_twins();
    metadata.routes.push(route_meta("/list", "list", "list.rs"));
    let file = "pub async fn list(Json(b): Json<Bar>) {}\n\
                #[cfg(test)] pub async fn list(Json(b): Json<Foo>) {}";
    let result = document(&metadata, &[("list.rs", file)], &[]);
    assert!(result.is_ok(), "{result:?}");
}
