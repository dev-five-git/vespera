//! [`to_string`] against `serde_json::to_string`.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use vespera_core::record::Field;
use vespera_core::schema::Schema;

use super::{same as same_text, to_string, to_value};

/// The text both write for `value`, or `None` when both refuse it, for the
/// same reason.
fn same(value: &dyn Field) -> Option<String> {
    let ours = to_string(value);
    let theirs = serde_json::to_string(&value.view()).map_err(|error| error.to_string());
    assert_eq!(ours, theirs);
    ours.ok()
}

struct Every {
    text: String,
    flags: Vec<bool>,
    count: (u16, u64),
    nothing: Option<String>,
    path: std::path::PathBuf,
    entries: BTreeMap<String, Value>,
}

vespera_core::record!(Every {
    text: "a \"quoted\" name" required,
    flags: "flags" required,
    count: "count" required,
    nothing: "nothing" always,
    path: "path" required,
    entries: "entries" required,
});

/// Every kind of value there is.
#[test]
fn every_shape() {
    let mut every = Every::blank();
    assert_eq!(
        same(&every).unwrap(),
        r#"{"a \"quoted\" name":"","flags":[],"count":[0,0],"nothing":null,"path":"","entries":{}}"#
    );
    every.flags = vec![true, false];
    every.count = (u16::MAX, u64::MAX);
    every.path = "a/b".into();
    every.entries = BTreeMap::from([
        ("é\n".to_owned(), json!([null, { "a": -1 }, 1.5])),
        ("b".to_owned(), json!({ "c": [], "d": {} })),
    ]);
    assert!(same(&every).is_some());
}

#[test]
fn every_number() {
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
        assert!(same(&float).is_some());
        assert!(same(&json!([float, i64::MIN, u64::MAX])).is_some());
    }
}

/// What has no text is refused for serde_json's reason.
#[test]
fn what_cannot_be_written() {
    for number in [f64::NAN, f64::INFINITY] {
        assert_eq!(same(&number), None);
        assert_eq!(same(&vec![1.0, number, 2.0]), None);
    }
    let mixed = Schema {
        any_of: Some(Vec::new()),
        ..Schema::nullable_reference("#/components/schemas/A".to_owned())
    };
    assert_eq!(same(&mixed), None);
    assert!(same_text(&mixed, &f64::NAN), "neither has a text");
    assert!(!same_text(&mixed, &true));
    assert!(same_text(&1_u16, &1_u64));
    assert_eq!(to_value(&mixed), None);
    assert_eq!(to_value(&vec![1_u16, 2]), Some(json!([1, 2])));
}

#[cfg(unix)]
#[test]
fn a_path_that_is_no_text() {
    use std::os::unix::ffi::OsStringExt as _;
    let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(vec![0xff]));
    assert_eq!(same(&path), None);
}

#[cfg(windows)]
#[test]
fn a_path_that_is_no_text() {
    use std::os::windows::ffi::OsStringExt as _;
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&[0xd800]));
    assert_eq!(same(&path), None);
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
