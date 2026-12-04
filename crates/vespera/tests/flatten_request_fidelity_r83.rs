//! The real serde behaviour the request view of the flatten leaver, shadow and
//! earlier-enum rules is built on (R83-P3-1..3, see the flatten unit tests in
//! `vespera_macro`'s `struct_schema/flatten/tests_leaving.rs`). serde takes a
//! key for the first member that reads it: a flattened member with its own
//! flatten field reads the buffer by borrowing (so an earlier taker's key is
//! gone), an own named field consumes its key before any flattened member, and
//! an externally tagged enum takes only the first buffered variant key.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
struct TagPage {
    tag: String,
    page: u32,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OptBy {
    by: Option<String>,
}

/// Has its own flatten field, so it reads the buffer by borrowing.
#[derive(Deserialize)]
#[allow(dead_code)]
struct Meta2 {
    tag: String,
    #[serde(flatten)]
    opt: OptBy,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Req {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    meta: Meta2,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ReqDeny {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    meta: Meta2,
}

/// R83-P3-1: `TagPage` takes `tag` before `Meta2` borrows the buffer, so
/// `Meta2` never gets its required `tag`: every body with a `tag` is refused.
#[test]
fn leaver_never_gets_a_required_key_an_earlier_taker_took() {
    let body = r#"{"tag":"x","page":1}"#;
    assert!(serde_json::from_str::<Req>(body).is_err());
    assert!(serde_json::from_str::<ReqDeny>(body).is_err());
    assert!(serde_json::from_str::<Req>(r#"{"page":1}"#).is_err());
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct TagNum {
    tag: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Shadow {
    tag: String,
    #[serde(flatten)]
    num: TagNum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OptShadow {
    tag: String,
    #[serde(flatten)]
    num: Option<TagNum>,
}

/// R83-P3-2: the own `tag` field consumes the key, so `TagNum` (which requires
/// it) never sees it: every body with a `tag` is refused. An optional member is
/// `None` instead, so its shadowed key is accepted alone.
#[test]
fn own_field_shadows_a_required_key_of_a_flattened_member() {
    assert!(serde_json::from_str::<Shadow>(r#"{"tag":"x"}"#).is_err());
    assert!(serde_json::from_str::<Shadow>(r#"{"tag":"1"}"#).is_err());
    assert!(serde_json::from_str::<OptShadow>(r#"{"tag":"x"}"#).is_ok());
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum DataOnly {
    Text(String),
    Bytes(String),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Other {
    #[serde(rename = "Bytes")]
    bytes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct EnumThenOther {
    #[serde(flatten)]
    data: DataOnly,
    #[serde(flatten)]
    other: Other,
}

/// R83-P3-3: the enum takes only the FIRST buffered variant key (`Text`), so
/// `Other` still reads `Bytes` and the body is accepted. Only `Bytes` leaves the
/// enum without its variant, so that body is refused.
#[test]
fn enum_takes_only_its_first_variant_key() {
    assert!(
        serde_json::from_str::<EnumThenOther>(r#"{"Text":"a","Bytes":"b"}"#).is_ok(),
        "the enum takes Text, Other reads Bytes"
    );
    assert!(serde_json::from_str::<EnumThenOther>(r#"{"Bytes":"b"}"#).is_err());
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OwnBytes {
    #[serde(rename = "Bytes")]
    bytes: String,
    #[serde(flatten)]
    data: DataOnly,
}

/// An own field shadowing ONE listed variant key of an enum does not make the
/// key unusable: the enum takes the other variant (`Text`) and the own field
/// keeps `Bytes`. Only the enum's own `Bytes` branch is unreachable, so the
/// key cannot be documented as `{not: {}}`.
#[test]
fn own_field_shadowing_one_variant_key_keeps_the_other_variant() {
    assert!(serde_json::from_str::<OwnBytes>(r#"{"Text":"a","Bytes":"b"}"#).is_ok());
    assert!(serde_json::from_str::<OwnBytes>(r#"{"Bytes":"b"}"#).is_err());
}
