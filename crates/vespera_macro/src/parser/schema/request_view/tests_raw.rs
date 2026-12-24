//! Raw-identifier type parameters (`struct W<r#T>`) and their uses (`r#T`) read
//! like their plain spellings (sidecar of `request_view`; `use super::*`
//! semantics preserved).

use rstest::rstest;

use super::test_support::kinds_by_ident;
use super::*;

/// A newtype or `transparent` wrapper reads what its parameter reads, so
/// `W<HashMap<..>>` is a map whether the parameter is spelled plain or raw.
#[rstest]
#[case::plain_newtype("struct W<T>(T);")]
#[case::raw_newtype("struct W<r#T>(r#T);")]
#[case::raw_optional_newtype("struct W<r#T>(Option<r#T>);")]
#[case::plain_transparent("#[serde(transparent)] struct W<T> { x: T }")]
#[case::raw_transparent("#[serde(transparent)] struct W<r#T> { x: r#T }")]
fn raw_type_parameter_reads_like_its_argument(#[case] wrapper: &str) {
    let items: Vec<syn::Item> = [
        wrapper,
        "struct Holds { #[serde(flatten)] w: W<std::collections::HashMap<String, u8>> }",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let kinds = kinds_by_ident(&items);
    assert_eq!(kinds.get("Holds"), Some(&FlatKind::Map), "{wrapper}");
}
