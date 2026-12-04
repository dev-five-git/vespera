//! The real serde behaviour of an externally tagged enum flattened AFTER an
//! earlier taker (R85-P3-1): the earlier flattened struct takes its renamed key
//! from serde's buffer first, so the enum never sees that variant key. Each case
//! runs serde_json on a body and asserts the outcome the request schema documents
//! (the schema side is pinned by the unit tests in `vespera_macro`'s
//! `struct_schema/flatten/tests_leaving.rs`): a body the schema accepts is one
//! serde accepts, and the other way round for the refused ones.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
enum Ext {
    A(u8),
    B(String),
}

/// Takes the key `A` before the enum below reads the buffer.
#[derive(Deserialize)]
#[allow(dead_code)]
struct ANum {
    #[serde(rename = "A")]
    a: u8,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Open {
    #[serde(flatten)]
    a: ANum,
    #[serde(flatten)]
    e: Ext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Denied {
    #[serde(flatten)]
    a: ANum,
    #[serde(flatten)]
    e: Ext,
}

/// The enum has only the variant `A`, which the earlier taker took: no body
/// reaches it.
#[derive(Deserialize)]
#[allow(dead_code)]
enum OnlyA {
    A(u8),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OnlyAAfterTaker {
    #[serde(flatten)]
    a: ANum,
    #[serde(flatten)]
    only: OnlyA,
}

#[test]
fn enum_never_sees_the_key_an_earlier_taker_took() {
    // serde: `A` goes to the struct, the enum finds no variant for `{"A": 5}`.
    assert!(serde_json::from_str::<Open>(r#"{"A":5}"#).is_err());
    assert!(serde_json::from_str::<Open>(r#"{"A":5,"B":"x"}"#).is_ok());
    assert!(serde_json::from_str::<Denied>(r#"{"A":5}"#).is_err());
    assert!(serde_json::from_str::<Denied>(r#"{"A":5,"B":"x"}"#).is_ok());
}

#[test]
fn enum_whose_only_variant_was_taken_refuses_every_body() {
    assert!(serde_json::from_str::<OnlyAAfterTaker>(r#"{"A":5}"#).is_err());
    assert!(serde_json::from_str::<OnlyAAfterTaker>("{}").is_err());
}
