//! Same-method twins told apart by their stored signature (R64-MR1-T1): with
//! two candidates of one method the signature decides which one the entry is,
//! and a signature neither twin has is no test-only route.

use super::tests::crate_with;
use super::*;

/// A test-only `make(x)` and a production `make()`, both `#[route(post)]`.
#[test]
fn same_method_twins_are_told_apart_by_signature() {
    let krate = crate_with(&[(
        "sig_twins.rs",
        "#[cfg(test)]\n#[route(post)]\npub async fn make(x: u8) {}\n#[route(post)]\npub async fn make() {}\n",
    )]);
    let defs = fn_definitions(&krate.path().join("src").join("sig_twins.rs"));
    assert_eq!(defs.len(), 2);
    let test_signature = defs[0].signature.clone();
    let production_signature = defs[1].signature.clone();
    assert!(route_test_only(
        &defs,
        "make",
        "post",
        &test_signature,
        false
    ));
    // The production entry matches only the production twin, so the entry's
    // own `cfg` verdict (true here) must not be applied to it.
    assert!(!route_test_only(
        &defs,
        "make",
        "post",
        &production_signature,
        true
    ));
    // A signature neither twin has is no test-only route, whatever the
    // entry's own verdict says.
    assert!(!route_test_only(
        &defs,
        "make",
        "post",
        "async fn make (x : u8 , y : u8)",
        true
    ));
}
