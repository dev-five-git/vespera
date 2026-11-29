//! The real serde behaviour the request view of an optional flattened enum
//! under `deny_unknown_fields` is built on (R48-P3-M1, see the flatten unit
//! tests `deny_optional_enum_takes_exactly_one_key`): serde takes one variant
//! key, the outer struct rejects a second one, and zero or one key is valid.

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Req {
    id: i32,
    #[serde(flatten)]
    data: Option<DataOnly>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum DataOnly {
    Text(String),
    Bytes(String),
}

#[test]
fn two_variant_keys_are_rejected_and_zero_or_one_accepted() {
    assert!(serde_json::from_str::<Req>(r#"{"id":1,"Text":"a","Bytes":"b"}"#).is_err());
    assert!(serde_json::from_str::<Req>(r#"{"id":1,"Text":"a"}"#).is_ok());
    assert!(serde_json::from_str::<Req>(r#"{"id":1}"#).is_ok());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct NestedReq {
    id: i32,
    #[serde(flatten)]
    nested: Nested,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Nested {
    #[serde(flatten)]
    data: Option<DataOnly>,
}

/// R49-P3-M1: the same shape one level down, inside a REQUIRED flattened
/// struct, takes NO variant key under the outer `deny_unknown_fields`: the
/// nested struct reads its member through `deserialize_map`, so the keys stay
/// in the buffer and the outer struct rejects every one of them (one key or
/// two). Only an absent enum is accepted.
#[test]
fn nested_optional_enum_rejects_every_variant_key() {
    assert!(serde_json::from_str::<NestedReq>(r#"{"id":1,"Text":"a","Bytes":"b"}"#).is_err());
    assert!(serde_json::from_str::<NestedReq>(r#"{"id":1,"Text":"a"}"#).is_err());
    assert!(serde_json::from_str::<NestedReq>(r#"{"id":1}"#).is_ok());
}
