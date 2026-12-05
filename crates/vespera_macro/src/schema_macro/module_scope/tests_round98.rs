//! Round 98: an import's readable scope belongs to that import. A name that
//! one module imports in two namespaces (a `pub` fn beside a private struct,
//! in either order) reads each namespace at its own import's visibility
//! (R98-SM3-L1).

use rstest::rstest;

use super::tests_round92::{segs, temp_crate};
use super::*;

/// `memo` imports `Status` twice: a `pub` fn from `defaults` and a private
/// struct from `types`. From `routes` (outside `memo`) the struct is not
/// nameable (type namespace, `memo::Status` at index 2) and the fn is (value
/// namespace), whichever import comes first.
#[rstest]
#[case::pub_fn_import_first("pub use crate::defaults::Status;\nuse crate::types::Status;")]
#[case::private_struct_import_first("use crate::types::Status;\npub use crate::defaults::Status;")]
fn each_namespace_reads_its_own_import_scope(#[case] memo: &str) {
    let (_dir, _guard) = temp_crate(&[
        (
            "lib.rs",
            "pub mod defaults;\npub mod memo;\npub mod routes;\npub mod types;",
        ),
        ("defaults.rs", "pub fn Status() -> i32 { 0 }"),
        ("types.rs", "pub struct Status { pub x: i32 }"),
        ("memo.rs", memo),
        ("routes.rs", ""),
    ]);
    let path = segs("crate::memo::Status");
    let call_site = segs("crate::routes");
    assert_eq!(
        first_unreadable_segment(&path, Namespace::Type, Some(&call_site)),
        Some(2)
    );
    assert_eq!(
        first_unreadable_segment(&path, Namespace::Value, Some(&call_site)),
        None
    );
}
