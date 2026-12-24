//! A tuple without positions: `struct S();`, or one whose every position is
//! skipped on the documented side. serde writes and reads it as `[]`, so it is
//! an array of at most 0 items, without `prefixItems`: JSON Schema 2020-12
//! refuses an empty one (its meta-schema gives every array of schemas
//! `minItems: 1`).

use rstest::rstest;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::*;
use crate::parser::schema::{parse_enum_to_schema, request_view::with_request_view};

/// Each item once for serde and once as the text the macro reads. (No derive
/// reads a skipped position.)
macro_rules! shapes {
    ($($text:ident = $item:item)*) => { $(
        #[allow(dead_code)]
        $item
        const $text: &str = stringify!($item);
    )* };
}

shapes! {
    EMPTY =
    #[derive(Serialize, Deserialize)]
    struct Empty();
    ALL_SKIPPED =
    #[derive(Serialize, Deserialize)]
    struct AllSkipped(#[serde(skip)] u8, #[serde(skip)] u8);
    NOT_WRITTEN =
    #[derive(Serialize, Deserialize)]
    struct NotWritten(#[serde(skip_serializing)] u8, #[serde(skip_serializing)] u8);
    NOT_READ =
    #[derive(Serialize, Deserialize)]
    struct NotRead(#[serde(skip_deserializing)] u8, #[serde(skip_deserializing)] u8);
    SKIPPED_NEWTYPE =
    #[derive(Serialize, Deserialize)]
    struct SkippedNewtype(#[serde(skip)] u8);
    // (serde refuses a tuple variant in an internally tagged enum.)
    EXTERNAL =
    #[derive(Serialize, Deserialize)]
    enum External { No(), Skipped(#[serde(skip)] u8, #[serde(skip)] u8) }
    ADJACENT =
    #[derive(Serialize, Deserialize)]
    #[serde(tag = "t", content = "c")]
    enum Adjacent { No(), Skipped(#[serde(skip)] u8, #[serde(skip)] u8) }
    UNTAGGED =
    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Untagged { No(), Skipped(#[serde(skip)] u8, #[serde(skip)] u8) }
}

/// The response and the request schema of `source`.
fn views(source: &str) -> [Value; 2] {
    let (known, definitions) = (HashSet::<String>::new(), HashMap::<String, String>::new());
    let build = || {
        let schema = match syn::parse_str(source).unwrap() {
            syn::Item::Struct(item) => parse_struct_to_schema(&item, &known, &definitions),
            syn::Item::Enum(item) => parse_enum_to_schema(&item, &known, &definitions),
            _ => unreachable!("{source}"),
        };
        serde_json::to_value(schema).unwrap()
    };
    [build(), with_request_view(build)]
}

fn empty() -> Value {
    json!({"type": "array", "minItems": 0, "maxItems": 0})
}

fn byte() -> Value {
    json!({"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255})
}

fn pair() -> Value {
    json!({"type": "array", "prefixItems": [byte(), byte()], "minItems": 2, "maxItems": 2})
}

#[rstest]
#[case::no_position(EMPTY, [empty(), empty()])]
#[case::every_position_skipped(ALL_SKIPPED, [empty(), empty()])]
#[case::no_position_written(NOT_WRITTEN, [empty(), pair()])]
#[case::no_position_read(NOT_READ, [pair(), empty()])]
// serde does not look at the `skip` of a newtype struct's field.
#[case::skipped_newtype(SKIPPED_NEWTYPE, [byte(), byte()])]
fn a_tuple_struct_without_positions(#[case] source: &str, #[case] expected: [Value; 2]) {
    assert_eq!(views(source), expected, "{source}");
}

#[rstest]
#[case::external(EXTERNAL, ["/oneOf/0/properties/No", "/oneOf/1/properties/Skipped"])]
#[case::adjacent(ADJACENT, ["/oneOf/0/properties/c", "/oneOf/1/properties/c"])]
#[case::untagged(UNTAGGED, ["/anyOf/0", "/anyOf/1"])]
fn a_tuple_variant_without_positions(#[case] source: &str, #[case] payloads: [&str; 2]) {
    for view in views(source) {
        for payload in payloads {
            assert_eq!(view.pointer(payload), Some(&empty()), "{payload} of {view}");
        }
    }
}

/// `json` read as a request body is: from its text. (Out of a `Value`,
/// serde_json hands the `[]` of a tuple variant on as a unit, which the
/// variant refuses.)
fn read<T: DeserializeOwned>(json: &Value) -> serde_json::Result<T> {
    serde_json::from_str(&json.to_string())
}

/// serde writes `value` as `wire` and reads that back, but not `longer`.
fn holds<T: Serialize + DeserializeOwned>(value: &T, wire: &Value, longer: &Value) {
    assert_eq!(&serde_json::to_value(value).unwrap(), wire);
    assert!(read::<T>(wire).is_ok(), "{wire}");
    assert!(read::<T>(longer).is_err(), "{longer}");
}

/// What the schemas above rest on.
#[test]
fn serde_writes_a_tuple_without_positions_as_an_empty_array() {
    let (none, one) = (json!([]), json!([1]));
    holds(&Empty(), &none, &one);
    holds(&AllSkipped(1, 2), &none, &one);
    assert_eq!(serde_json::to_value(NotWritten(1, 2)).unwrap(), none);
    assert!(read::<NotWritten>(&json!([1, 2])).is_ok());
    assert_eq!(serde_json::to_value(NotRead(1, 2)).unwrap(), json!([1, 2]));
    assert!(read::<NotRead>(&none).is_ok());
    holds(&SkippedNewtype(1), &json!(1), &one);
    for (external, name) in [(External::No(), "No"), (External::Skipped(1, 2), "Skipped")] {
        holds(&external, &json!({name: []}), &json!({name: [1]}));
    }
    for (adjacent, name) in [(Adjacent::No(), "No"), (Adjacent::Skipped(1, 2), "Skipped")] {
        let wire = |content: &Value| json!({"t": name, "c": content});
        holds(&adjacent, &wire(&none), &wire(&one));
    }
    for untagged in [Untagged::No(), Untagged::Skipped(1, 2)] {
        holds(&untagged, &none, &one);
    }
}
