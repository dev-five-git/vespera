//! The real serde behaviour the request-view rules for shadowed flattened keys
//! (R84-P2-M1 and its addendum), optional takers (R84-P3-M2), earlier enums
//! versus later takers (R84-P3-M3) and taker-before-enum strictness (R84-P3-M4)
//! are built on. Each case runs serde_json on a body and asserts the outcome the
//! request schema documents (the schema side is pinned structurally by the unit
//! tests in `vespera_macro`'s `struct_schema/flatten/tests_leaving.rs` and the
//! inline tests of `struct_schema/flatten/shadow.rs`): a body the schema accepts
//! is one serde accepts, and the other way round for the refused ones.
//!
//! The same rule for a LEAVING later member (its own flattened struct) that
//! requires a key an earlier enum takes (R87-P3-L1) is pinned by
//! `flatten_request_fidelity_r87.rs`, next to the own-field key sharing of
//! R87-P3-M1.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
enum Ext {
    A(u8),
    B(String),
}

/// An own `A` shadows the variant `A`: serde's enum finds no variant for `{"A": 5}`.
#[derive(Deserialize)]
#[allow(dead_code)]
struct ShadowOne {
    #[serde(rename = "A")]
    a: u8,
    #[serde(flatten)]
    e: Ext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ShadowOneDeny {
    #[serde(rename = "A")]
    a: u8,
    #[serde(flatten)]
    e: Ext,
}

/// Every variant key of `Ext` is shadowed: no body can be accepted.
#[derive(Deserialize)]
#[allow(dead_code)]
struct ShadowAll {
    #[serde(rename = "A")]
    a: u8,
    #[serde(rename = "B")]
    b: String,
    #[serde(flatten)]
    e: Ext,
}

#[test]
fn one_shadowed_variant_key_leaves_the_other_variant() {
    // The own `A` takes its key, so the enum has no variant for `{"A": 5}`.
    assert!(serde_json::from_str::<ShadowOne>(r#"{"A":5}"#).is_err());
    // The enum takes `B`; the own `A` keeps its key.
    assert!(serde_json::from_str::<ShadowOne>(r#"{"A":5,"B":"x"}"#).is_ok());
    assert!(serde_json::from_str::<ShadowOneDeny>(r#"{"A":5}"#).is_err());
    assert!(serde_json::from_str::<ShadowOneDeny>(r#"{"A":5,"B":"x"}"#).is_ok());
}

#[test]
fn every_variant_key_shadowed_refuses_every_body() {
    for body in [r#"{"A":5,"B":"x"}"#, r#"{"A":5}"#, r#"{"B":"x"}"#, "{}"] {
        assert!(
            serde_json::from_str::<ShadowAll>(body).is_err(),
            "{body} must be refused"
        );
    }
}

/// An own `t` consumes the adjacent tag: every body is refused (R84-P2-M1 (b)).
#[derive(Deserialize)]
#[serde(tag = "t", content = "c")]
#[allow(dead_code)]
enum Adj {
    A(u8),
    B(String),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OwnTag {
    t: String,
    #[serde(flatten)]
    adj: Adj,
}

#[test]
fn own_field_consuming_an_adjacent_tag_refuses_every_body() {
    assert!(serde_json::from_str::<OwnTag>(r#"{"t":"A","c":5}"#).is_err());
    assert!(serde_json::from_str::<OwnTag>(r#"{"t":"B","c":"x"}"#).is_err());
}

/// An internally tagged enum reads its tag from the buffer: an own `t` takes it.
#[derive(Deserialize)]
#[serde(tag = "t")]
#[allow(dead_code)]
enum Internal {
    A { x: u8 },
    B { y: String },
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OwnInternalTag {
    t: String,
    #[serde(flatten)]
    i: Internal,
}

#[test]
fn own_field_consuming_an_internal_tag_refuses_every_body() {
    assert!(serde_json::from_str::<OwnInternalTag>(r#"{"t":"A","x":1}"#).is_err());
    assert!(serde_json::from_str::<OwnInternalTag>(r#"{"t":"B","y":"x"}"#).is_err());
}

/// An optional enum is `None` when its variant fails, so an own field shadowing
/// one of its keys still lets the body through (the enum is `None`).
#[derive(Deserialize)]
#[allow(dead_code)]
struct ShadowOptional {
    #[serde(rename = "A")]
    a: u8,
    #[serde(flatten)]
    e: Option<Ext>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ShadowOptionalDeny {
    #[serde(rename = "A")]
    a: u8,
    #[serde(flatten)]
    e: Option<Ext>,
}

#[test]
fn optional_enum_with_a_shadowed_key_is_none() {
    assert!(serde_json::from_str::<ShadowOptional>(r#"{"A":5}"#).is_ok());
    assert!(serde_json::from_str::<ShadowOptional>(r#"{"A":5,"B":"x"}"#).is_ok());
    assert!(serde_json::from_str::<ShadowOptionalDeny>(r#"{"A":5}"#).is_ok());
    // Under the outer deny the enum takes `B` (its variant key), and `A` is the
    // own field: no key is left unconsumed.
    assert!(serde_json::from_str::<ShadowOptionalDeny>(r#"{"A":5,"B":"x"}"#).is_ok());
}

/// R84-P2-M1 (c)/(d): the own `Bytes` shadows one variant of the enum under the
/// outer deny; the enum takes `Text`.
#[derive(Deserialize)]
#[allow(dead_code)]
enum DataOnly {
    Text(String),
    Bytes(String),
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OwnBytesOptional {
    #[serde(rename = "Bytes")]
    bytes: String,
    #[serde(flatten)]
    data: Option<DataOnly>,
}

#[test]
fn shadowed_variant_under_deny_counts_only_the_taken_key() {
    assert!(serde_json::from_str::<OwnBytes>(r#"{"Text":"a","Bytes":"b"}"#).is_ok());
    assert!(serde_json::from_str::<OwnBytes>(r#"{"Bytes":"b"}"#).is_err());
    assert!(serde_json::from_str::<OwnBytesOptional>(r#"{"Text":"a","Bytes":"b"}"#).is_ok());
    assert!(serde_json::from_str::<OwnBytesOptional>(r#"{"Bytes":"b"}"#).is_ok());
}

/// Unit variant with a shadowed content key (`c` consumed by the own field):
/// serde's own `c` (`u8`) takes the key; the payload variant `B` needs the
/// content and is refused, the unit variant `U` never reads it.
#[derive(Deserialize)]
#[serde(tag = "t", content = "c")]
#[allow(dead_code)]
enum AdjUnit {
    U,
    B(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OwnContent {
    c: u8,
    #[serde(flatten)]
    adj: AdjUnit,
}

#[test]
fn shadowed_content_key_refuses_the_payload_variant() {
    // The own `c` is required: the payload variant then finds no content.
    assert!(serde_json::from_str::<OwnContent>(r#"{"t":"B","c":5}"#).is_err());
    // The unit variant reads no content, so the shadowed `c` is only the own one.
    assert!(serde_json::from_str::<OwnContent>(r#"{"t":"U","c":5}"#).is_ok());
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Page {
    page: u32,
    #[serde(default)]
    size: u32,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct TagPage {
    tag: String,
    page: u32,
}

/// R84-P3-M2: `TagPage` takes `page` before the optional `Page` reads it, so
/// `Page` is `None` and the body is accepted (open and denied).
#[derive(Deserialize)]
#[allow(dead_code)]
struct OptionalTaker {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    more: Option<Page>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OptionalTakerDeny {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    more: Option<Page>,
}

#[test]
fn optional_taker_accepts_a_key_an_earlier_taker_took() {
    assert!(serde_json::from_str::<OptionalTaker>(r#"{"tag":"x","page":1}"#).is_ok());
    assert!(serde_json::from_str::<OptionalTakerDeny>(r#"{"tag":"x","page":1}"#).is_ok());
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Other {
    #[serde(rename = "Bytes")]
    bytes: String,
}

/// R84-P3-M3: the enum takes the first variant key, so `Other` (which requires
/// `Bytes`) only gets it when the enum took another key first.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct EnumThenOtherDeny {
    #[serde(flatten)]
    data: DataOnly,
    #[serde(flatten)]
    other: Other,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct EnumThenOther {
    #[serde(flatten)]
    data: DataOnly,
    #[serde(flatten)]
    other: Other,
}

#[test]
fn a_required_key_of_a_later_taker_needs_another_variant_key() {
    assert!(serde_json::from_str::<EnumThenOther>(r#"{"Bytes":"b"}"#).is_err());
    assert!(serde_json::from_str::<EnumThenOther>(r#"{"Text":"a","Bytes":"b"}"#).is_ok());
    assert!(serde_json::from_str::<EnumThenOtherDeny>(r#"{"Bytes":"b"}"#).is_err());
    assert!(serde_json::from_str::<EnumThenOtherDeny>(r#"{"Text":"a","Bytes":"b"}"#).is_ok());
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum OnlyA {
    A(u8),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct ANum {
    #[serde(rename = "A")]
    a: u8,
}

/// R84-P3-M3: the enum's only key is the one a later taker requires; the enum
/// takes it first, so the taker never gets it and every body is refused.
#[derive(Deserialize)]
#[allow(dead_code)]
struct OnlyKey {
    #[serde(flatten)]
    only: OnlyA,
    #[serde(flatten)]
    a: ANum,
}

#[test]
fn the_only_key_of_an_earlier_enum_a_later_taker_requires_refuses_every_body() {
    assert!(serde_json::from_str::<OnlyKey>(r#"{"A":1}"#).is_err());
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct TagNum {
    tag: u8,
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum TagOrOther {
    #[serde(rename = "tag")]
    Tag(String),
    Other(u8),
}

/// R84-P3-M4 (deny): `TagNum` reads `tag` before the enum, so `{"tag": "x"}`
/// is refused (its `u8` fails), while `{"tag": 5, "Other": 1}` is accepted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct TagThenEnum {
    #[serde(flatten)]
    t: TagNum,
    #[serde(flatten)]
    e: TagOrOther,
}

#[test]
fn a_taker_before_a_later_enum_keeps_its_key_strict() {
    assert!(serde_json::from_str::<TagThenEnum>(r#"{"tag":"x"}"#).is_err());
    assert!(serde_json::from_str::<TagThenEnum>(r#"{"tag":5,"Other":1}"#).is_ok());
}
