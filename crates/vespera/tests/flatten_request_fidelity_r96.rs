//! The real serde behaviour of an OPTIONAL externally tagged enum whose variant
//! key a later non-optional taker REQUIRES (R96-P3-L1). serde takes the enum's
//! first buffered variant key (its payload failing does not give the key back:
//! the `Option` becomes `None`), so the taker sees its own key only when the
//! enum took a different one. The request schema side is pinned by
//! `optional_enum_key_a_later_taker_requires_needs_another_key` in
//! `vespera_macro`'s `struct_schema/flatten/tests_leaving.rs`: each body the
//! schema refuses must be refused by serde_json too, and the accepted ones
//! accepted.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
enum ExtAK {
    A(u8),
    K(u8),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct MK {
    #[allow(non_snake_case)]
    K: u8,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Open {
    #[serde(flatten)]
    e: Option<ExtAK>,
    #[serde(flatten)]
    m: MK,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Denied {
    #[serde(flatten)]
    e: Option<ExtAK>,
    #[serde(flatten)]
    m: MK,
}

#[test]
fn open_optional_enum_taking_the_taker_key_refuses_the_body() {
    assert!(serde_json::from_str::<Open>(r#"{"K":2}"#).is_err());
    assert!(serde_json::from_str::<Open>(r#"{"A":1,"K":2}"#).is_ok());
}

#[test]
fn denied_optional_enum_taking_the_taker_key_refuses_the_body() {
    assert!(serde_json::from_str::<Denied>(r#"{"K":2}"#).is_err());
    assert!(serde_json::from_str::<Denied>(r#"{"A":1,"K":2}"#).is_ok());
    assert!(serde_json::from_str::<Denied>(r#"{"A":1}"#).is_err());
}
