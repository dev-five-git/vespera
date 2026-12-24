//! [`to_string`] against `serde_json::to_string`.

use std::collections::BTreeMap;

use serde::ser::SerializeStruct as _;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};

use super::*;

/// The text both write for `value`, or `None` when both refuse it.
fn same<T: Serialize + ?Sized>(value: &T) -> Option<String> {
    let ours = to_string(value).ok();
    assert_eq!(ours, serde_json::to_string(value).ok());
    ours
}

#[derive(Serialize)]
struct Unit;

#[derive(Serialize)]
struct Newtype<T>(T);

#[derive(Serialize)]
struct Tuple(u8, &'static str);

#[derive(Serialize)]
struct Named {
    #[serde(rename = "a \"quoted\" name")]
    first: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    second: Option<u8>,
    third: (),
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
enum Variant {
    #[serde(rename = "a\\b")]
    Unit,
    Newtype(Vec<u8>),
    Tuple(u8, char),
    EmptyTuple(),
    Named {
        a: Option<char>,
        b: u8,
    },
    EmptyNamed {},
}

const NAMED: Named = Named {
    first: Some(true),
    second: None,
    third: (),
};

/// Every kind of value serde has.
#[test]
fn every_shape() {
    same(&(Unit, Newtype(1), Tuple(2, "b"), NAMED));
    same(&[
        Some(Named {
            second: Some(1),
            ..NAMED
        }),
        None,
    ]);
    same(&[
        Variant::Unit,
        Variant::Newtype(vec![1, 2]),
        Variant::Tuple(3, 'c'),
        Variant::EmptyTuple(),
        Variant::Named { a: None, b: 4 },
        Variant::EmptyNamed {},
    ]);
    same(&((), [0_u8; 0], BTreeMap::<String, u8>::new()));

    struct Bytes;
    impl Serialize for Bytes {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            serializer.serialize_bytes(b"\0a")
        }
    }
    assert_eq!(same(&Bytes).unwrap(), "[0,97]");

    struct Displayed;
    impl Serialize for Displayed {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            serializer.collect_str(&format_args!("{}\n", 1))
        }
    }
    assert_eq!(same(&Displayed).unwrap(), "\"1\\n\"");
}

#[test]
fn every_number() {
    same(&(i8::MIN, i16::MIN, i32::MIN, i64::MIN, i128::MIN));
    same(&(u8::MAX, u16::MAX, u32::MAX, u64::MAX, u128::MAX));
    for float in [
        0.0,
        -0.0,
        1.0,
        0.1,
        -2.5e30,
        1e-7,
        1e16,
        f64::MAX,
        f64::MIN_POSITIVE,
    ] {
        #[allow(clippy::cast_possible_truncation)]
        same(&(float, float as f32));
    }
    assert_eq!(same(&(f64::NAN, f32::INFINITY)).unwrap(), "[null,null]");
}

/// A key that is a number or a bool is written as a string; what has no text
/// is refused, by both.
#[test]
fn every_key() {
    struct Keyed<K>(K);
    impl<K: Serialize> Serialize for Keyed<K> {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            serializer.collect_map([(&self.0, 1), (&self.0, 2)])
        }
    }
    assert_eq!(same(&Keyed("a\"")).unwrap(), r#"{"a\"":1,"a\"":2}"#);
    assert_eq!(same(&Keyed(-7)).unwrap(), r#"{"-7":1,"-7":2}"#);
    for written in [
        same(&Keyed(true)),
        same(&Keyed(false)),
        same(&Keyed(1.5_f64)),
        same(&Keyed('c')),
        same(&Keyed(Some(u128::MAX))),
        same(&Keyed(Newtype("inner"))),
        same(&Keyed(Variant::Unit)),
        same(&BTreeMap::from([(Variant::Unit, 1)])),
    ] {
        assert!(written.is_some());
    }
    for refused in [
        same(&Keyed(())),
        same(&Keyed(None::<u8>)),
        same(&Keyed(f64::NAN)),
        same(&Keyed([1])),
        same(&Keyed(NAMED)),
        same(&Keyed(Variant::EmptyNamed {})),
        same(&Keyed(Variant::Newtype(Vec::new()))),
    ] {
        assert_eq!(refused, None);
    }
}

/// What serde_json hands over as finished text is copied, and only that.
#[test]
fn finished_text_is_copied() {
    struct Private(&'static str, &'static str);
    impl Serialize for Private {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            let mut fields = serializer.serialize_struct(self.0, 1)?;
            fields.serialize_field(self.0, self.1)?;
            fields.end()
        }
    }
    for name in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        let list = (
            Private(name, "1.50"),
            "1.50",
            Private(name, "{\"a\": 1}"),
            NAMED,
        );
        assert_eq!(
            to_string(&list).unwrap(),
            r#"[1.50,"1.50",{"a": 1},{"a \"quoted\" name":true,"third":null}]"#
        );
    }
    let other = Private("$serde_json::private", "1.50");
    assert_eq!(same(&other).unwrap(), r#"{"$serde_json::private":"1.50"}"#);
}

/// Every character JSON escapes, and its neighbours, in every place of a text.
#[test]
fn every_escape() {
    let characters = (0..0x100_u32).chain([0x2028, 0xd7ff, 0x1_f600]);
    for character in characters.filter_map(char::from_u32) {
        for text in [
            format!("{character}"),
            format!("{character}b"),
            format!("a{character}"),
            format!("é{character}{character}é"),
        ] {
            assert!(same(&text).is_some());
        }
    }
}

/// Values generated from a fixed sequence, their strings made of what JSON has
/// a meaning for.
#[test]
fn generated_values() {
    struct Sequence(u64);
    impl Sequence {
        fn below(&mut self, limit: u64) -> u64 {
            self.0 = crate::trust::hash_word(self.0, 1);
            self.0 % limit
        }
        fn text(&mut self) -> String {
            const PARTS: [&str; 8] = ["\"", "\\", "{", ",", "\n", "\u{1}", "é", "plain"];
            (0..self.below(6))
                .map(|_| PARTS[usize::try_from(self.below(8)).unwrap()])
                .collect()
        }
        fn value(&mut self, depth: u32) -> Value {
            match self.below(if depth == 0 { 5 } else { 8 }) {
                0 => Value::Null,
                1 => json!(self.below(1000)),
                2 => json!(self.below(2) == 0),
                3 | 4 => Value::String(self.text()),
                5 => (0..self.below(4)).map(|_| self.value(depth - 1)).collect(),
                _ => (0..self.below(4))
                    .map(|_| (self.text(), self.value(depth - 1)))
                    .collect::<serde_json::Map<_, _>>()
                    .into(),
            }
        }
    }
    let mut sequence = Sequence(11);
    for _ in 0..3000 {
        assert!(same(&sequence.value(5)).is_some());
    }
}

/// A whole document, the largest thing written with this.
#[test]
fn a_document() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/axum-example/openapi.json");
    let text = std::fs::read_to_string(path).unwrap();
    let document: vespera_core::openapi::OpenApi = serde_json::from_str(&text).unwrap();
    assert!(same(&document).is_some());
}
