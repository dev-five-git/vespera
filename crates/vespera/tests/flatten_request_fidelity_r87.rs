//! The real serde behaviour of a flattened key two members declare (R87-P3-M1)
//! and of a later LEAVING member that requires a key an earlier externally
//! tagged enum takes (R87-P3-L1). Each case runs serde_json on a body and asserts
//! the outcome the request schema documents (the schema side is pinned by the
//! unit tests in `vespera_macro`'s `struct_schema/tests_serde_fidelity.rs`
//! (`request_schema_matches_serde_for_a_key_an_own_field_or_enum_takes`) and
//! `struct_schema/flatten/tests_leaving.rs`): a body the schema accepts is one
//! serde accepts, and the other way round for the refused ones.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
enum TagExt {
    #[serde(rename = "tag")]
    Tag(u8),
    Other(String),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Audit {
    #[serde(default)]
    by: Option<String>,
}

/// A LEAVING member (its own flattened `Audit`) that REQUIRES `tag`.
#[derive(Deserialize)]
#[allow(dead_code)]
struct MetaTag {
    tag: u8,
    #[serde(flatten)]
    audit: Audit,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LeaverAfterEnum {
    #[serde(flatten)]
    e: TagExt,
    #[serde(flatten)]
    m: MetaTag,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LeaverAfterEnumDenied {
    #[serde(flatten)]
    e: TagExt,
    #[serde(flatten)]
    m: MetaTag,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct MetaOpt {
    tag: Option<String>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OptionalTagAfterEnum {
    #[serde(flatten)]
    e: TagExt,
    #[serde(flatten)]
    m: MetaOpt,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct KindNum {
    kind: u8,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct KindOpt {
    kind: Option<u8>,
}

/// An own `kind` consumes the key before `KindNum` reads the buffer.
#[derive(Deserialize)]
#[allow(dead_code)]
struct OwnRequiredKey {
    kind: String,
    #[serde(flatten)]
    num: KindNum,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OwnRequiredKeyDenied {
    kind: String,
    #[serde(flatten)]
    num: KindNum,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OwnOptionalKey {
    kind: String,
    #[serde(flatten)]
    opt: KindOpt,
}

#[test]
fn a_required_key_an_own_field_consumes_refuses_every_body() {
    assert!(serde_json::from_str::<OwnRequiredKey>(r#"{"kind":"x"}"#).is_err());
    assert!(serde_json::from_str::<OwnRequiredKey>(r#"{"kind":5}"#).is_err());
    assert!(serde_json::from_str::<OwnRequiredKeyDenied>(r#"{"kind":"x"}"#).is_err());
}

#[test]
fn an_optional_key_an_own_field_consumes_keeps_the_own_schema() {
    // The own field takes `kind`; the optional member sees nothing and is `None`.
    assert!(serde_json::from_str::<OwnOptionalKey>(r#"{"kind":"x"}"#).is_ok());
    assert!(serde_json::from_str::<OwnOptionalKey>(r#"{"kind":5}"#).is_err());
}

#[test]
fn a_required_key_of_a_leaving_member_after_an_enum_refuses_it() {
    // The enum takes `tag` (its first buffered variant key), so `MetaTag` never
    // sees it. The other variant key lets the enum take `Other` instead.
    assert!(serde_json::from_str::<LeaverAfterEnum>(r#"{"tag":5}"#).is_err());
    assert!(serde_json::from_str::<LeaverAfterEnumDenied>(r#"{"tag":5}"#).is_err());
    assert!(serde_json::from_str::<LeaverAfterEnum>(r#"{"Other":"x","tag":5}"#).is_ok());
}

#[test]
fn an_optional_key_of_a_member_after_an_enum_keeps_the_enum_variant() {
    assert!(serde_json::from_str::<OptionalTagAfterEnum>(r#"{"tag":5}"#).is_ok());
    assert!(serde_json::from_str::<OptionalTagAfterEnum>(r#"{"tag":"x"}"#).is_err());
}
