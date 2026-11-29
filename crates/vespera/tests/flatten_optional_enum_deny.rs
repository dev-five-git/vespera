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
