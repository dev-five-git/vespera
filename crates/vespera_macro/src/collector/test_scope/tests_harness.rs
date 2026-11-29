//! Unit tests for the test-harness route rule of [`super::fn_definitions`]

use super::tests::crate_with;
use super::*;

/// R48-MR1-L1: a test harness fn (`#[test]`, `#[tokio::test]`) carrying a
/// `#[route]` is compiled only under `--test`, so it is test-only like a
/// `#[cfg(test)]` one; a production route beside it stays production.
#[test]
fn test_harness_routes_are_test_only() {
    let krate = crate_with(&[(
        "harness.rs",
        "#[tokio::test] #[route(get)] pub async fn t() {} #[test] #[route(post)] pub fn u() {} #[route(get)] pub async fn p() {}",
    )]);
    let src = krate.path().join("src");
    let defs = fn_definitions(&src.join("harness.rs"));
    let mut test_only: Vec<&str> = defs
        .iter()
        .filter(|def| def.test_only)
        .map(|def| def.name.as_str())
        .collect();
    test_only.sort_unstable();
    assert_eq!(test_only, ["t", "u"]);
    assert!(
        defs.iter()
            .any(|def| def.name == "p" && !def.test_only && def.method == "get"),
        "the production route `p` must not be test-only"
    );
}
