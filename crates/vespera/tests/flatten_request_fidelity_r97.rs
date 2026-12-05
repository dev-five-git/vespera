//! The real serde behaviour of the request view for an optional flattened enum
//! that shares keys with later members (R97-P3-L1, R97-3B-L1, R97-3B-L2). Each
//! case runs serde_json on a body and asserts the outcome the request schema
//! documents (the schema side is pinned by the unit tests in `vespera_macro`'s
//! `struct_schema/flatten/tests_leaving.rs`): a body the schema accepts is one
//! serde accepts, and the other way round for the refused ones.

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "type", content = "data")]
#[allow(dead_code)]
enum AdjOpt {
    A(u8),
    B(String),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct TypeReq {
    #[serde(rename = "type")]
    kind: String,
}

/// An optional ADJACENTLY tagged enum flattened before a required `type`: serde's
/// enum takes `type` whole, so `TypeReq` never sees it and no body is accepted.
#[derive(Deserialize)]
#[allow(dead_code)]
struct AdjacentThenTaker {
    #[serde(flatten)]
    e: Option<AdjOpt>,
    #[serde(flatten)]
    m: TypeReq,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct AdjacentThenTakerDenied {
    #[serde(flatten)]
    e: Option<AdjOpt>,
    #[serde(flatten)]
    m: TypeReq,
}

#[test]
fn optional_adjacent_enum_takes_the_tag_a_later_taker_requires() {
    for body in [
        r#"{"type":"A","data":1}"#,
        r#"{"type":"B","data":"x"}"#,
        r#"{"type":"x"}"#,
        r#"{"data":1}"#,
        r#"{}"#,
    ] {
        assert!(
            serde_json::from_str::<AdjacentThenTaker>(body).is_err(),
            "{body}"
        );
        assert!(
            serde_json::from_str::<AdjacentThenTakerDenied>(body).is_err(),
            "{body}"
        );
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
enum ExtAKC {
    A(u8),
    K(u8),
    C(u8),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct MK {
    #[serde(rename = "K")]
    k: u8,
}

/// The denied optional enum with a third listed key `C` beside the required `K`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ThreeKeysDenied {
    #[serde(flatten)]
    e: Option<ExtAKC>,
    #[serde(flatten)]
    m: MK,
}

#[test]
fn optional_enum_denied_takes_one_listed_key_besides_the_required_one() {
    // The enum takes `A` (the first listed key) and `C` is left for the outer deny.
    assert!(serde_json::from_str::<ThreeKeysDenied>(r#"{"A":1,"C":2,"K":3}"#).is_err());
    assert!(serde_json::from_str::<ThreeKeysDenied>(r#"{"A":1,"K":2}"#).is_ok());
    // The enum takes `C`, the taker takes `K`.
    assert!(serde_json::from_str::<ThreeKeysDenied>(r#"{"C":2,"K":3}"#).is_ok());
    assert!(serde_json::from_str::<ThreeKeysDenied>(r#"{"A":1}"#).is_err());
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Page {
    tag: String,
    page: u32,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Audit {
    by: String,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LeanU8 {
    tag: Option<u8>,
    #[serde(flatten)]
    audit: Audit,
}

/// `Page` takes `tag` before `LeanU8` reads the buffer, so `LeanU8`'s `u8` `tag`
/// is never seen and `{"tag": "x", "page": 1, "by": "me"}` is valid.
#[derive(Deserialize)]
#[allow(dead_code)]
struct PageThenLean {
    #[serde(flatten)]
    page: Page,
    #[serde(flatten)]
    lean: LeanU8,
}

#[test]
fn a_leaver_after_a_taker_does_not_see_the_taken_key() {
    assert!(serde_json::from_str::<PageThenLean>(r#"{"tag":"x","page":1,"by":"me"}"#).is_ok());
}
