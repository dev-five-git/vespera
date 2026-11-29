//! Unit tests for the `#[route]` method [`super::fn_definitions`] records. The
//! `#[route = "post"]` name-value form is no route (the expansion rejects it),
//! so it records the default `get` like a bare fn.

use rstest::rstest;

use super::tests::crate_with;
use super::*;

/// A `#[route = ..]` name-value fn is no route (R56-MR3-L1): it records `get`
/// like an undecorated fn, while the list form keeps its own method.
#[test]
fn name_value_route_is_recorded_as_no_route() {
    let krate = crate_with(&[(
        "named.rs",
        "#[route(post)]\npub async fn create() {}\n#[route = \"post\"]\npub async fn form() {}\n#[route = \"PATCH\"]\npub async fn patch() {}\n#[route]\npub async fn bare() {}\n",
    )]);
    let defs = fn_definitions(&krate.path().join("src").join("named.rs"));
    let methods: Vec<&str> = defs.iter().map(|def| def.method.as_str()).collect();
    assert_eq!(methods, ["post", "get", "get", "get"]);
}

/// `trace` is a `#[route]` method like the others (round-32 macrorest-0 R32-M1):
/// the list form records `trace`, so a `cfg(test)` TRACE twin is classified as
/// test-only against its production twin. The name-value form is no route.
#[rstest]
#[case::list_form("#[route(trace)]\npub async fn probe() {}\n", "trace")]
#[case::list_form_upper("#[route(TRACE)]\npub async fn probe() {}\n", "trace")]
#[case::name_value_form_is_no_route("#[route = \"trace\"]\npub async fn probe() {}\n", "get")]
#[case::name_value_upper_is_no_route("#[route = \"TRACE\"]\npub async fn probe() {}\n", "get")]
#[case::unknown_name_value("#[route = \"connect\"]\npub async fn probe() {}\n", "get")]
fn trace_route_method_is_recorded(#[case] source: &str, #[case] expected: &str) {
    let krate = crate_with(&[("traced.rs", source)]);
    let defs = fn_definitions(&krate.path().join("src").join("traced.rs"));
    let methods: Vec<&str> = defs.iter().map(|def| def.method.as_str()).collect();
    assert_eq!(methods, [expected]);
}

/// A `cfg(test)` `#[route(trace)]` twin is test-only beside a production
/// `#[route(trace)]` of the same name (the TRACE twin is not misread as `get`).
#[test]
fn cfg_test_trace_twin_is_test_only() {
    let source = "#[cfg(test)]\n#[route(trace)]\npub async fn probe() {}\n#[route(trace)]\npub async fn probe() {}\n";
    let krate = crate_with(&[("traced.rs", source)]);
    let defs = fn_definitions(&krate.path().join("src").join("traced.rs"));
    assert_eq!(defs.len(), 2);
    assert!(defs[0].test_only);
    assert!(!defs[1].test_only);
}
