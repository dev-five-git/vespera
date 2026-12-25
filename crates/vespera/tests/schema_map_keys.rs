//! The names a document gives the entries of a map (`propertyNames`), against
//! what serde_json reads and writes: a name that matches is read as the key, one
//! that does not is refused, and what the key is written as matches. Before, a
//! `HashMap<i32, T>` was an object with any names.
#![cfg(feature = "validation")]

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Debug;
use std::marker::PhantomData;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::{NonZero, NonZeroI8, NonZeroU16};
use std::path::PathBuf;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use vespera::{Schema, schema};

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
#[serde(rename_all = "kebab-case")]
pub enum Color {
    DarkRed,
    #[serde(rename = "g")]
    Green,
    #[serde(skip)]
    #[allow(dead_code)]
    Custom(String),
}

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub struct UserId(pub i64);

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub struct Shade(pub Box<Color>);

/// Validated as a value; garde has no rule for the keys of a map.
#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub struct Slug(#[schema(min_length = 3)] pub String);

#[derive(Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
#[serde(transparent)]
pub struct Id<T> {
    raw: Uuid,
    #[serde(skip)]
    of: PhantomData<T>,
}

/// `7-3` in JSON: a string, whatever its fields are.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
#[serde(into = "String", try_from = "String")]
pub struct Cell {
    row: u8,
    column: u8,
}

impl From<Cell> for String {
    fn from(cell: Cell) -> Self {
        format!("{}-{}", cell.row, cell.column)
    }
}

impl TryFrom<String> for Cell {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let (row, column) = text.split_once('-').ok_or("no dash")?;
        let number = |text: &str| text.parse().map_err(|error| format!("{error}"));
        Ok(Self {
            row: number(row)?,
            column: number(column)?,
        })
    }
}

/// One type with a map of `$key`s for each, and what it documents and does.
macro_rules! maps {
    ($($map:ident: $key:ty),* $(,)?) => {
        $(
            #[derive(Debug, PartialEq, Serialize, Deserialize, Schema)]
            pub struct $map {
                entries: HashMap<$key, u8>,
            }
        )*

        fn maps() -> Vec<Map> {
            vec![$(Map {
                key: stringify!($key),
                names: serde_json::to_value(schema!($map)).unwrap()["properties"]["entries"]
                    .get("propertyNames")
                    .cloned(),
                written_back: written_back::<$map>,
            }),*]
        }
    };
}

struct Map {
    key: &'static str,
    /// The `propertyNames` of the document.
    names: Option<Value>,
    /// The name a key is written as once it is read from this one.
    written_back: fn(&str) -> Option<String>,
}

/// The two readers of serde_json, of a text and of a `Value`, read alike.
fn written_back<T>(name: &str) -> Option<String>
where
    T: for<'de> Deserialize<'de> + Serialize + Debug + PartialEq,
{
    let body = json!({ "entries": { name: 1 } });
    let read = serde_json::from_str::<T>(&body.to_string()).ok();
    assert_eq!(read, serde_json::from_value::<T>(body).ok(), "{name:?}");
    // As axum's `Json` writes it: `to_value` has no `Some(key)`.
    let written = serde_json::to_string(&read?).unwrap();
    let written: Value = serde_json::from_str(&written).unwrap();
    let entries = written["entries"].as_object().unwrap();
    Some(entries.keys().next().unwrap().clone())
}

maps! {
    ByU8: u8, ByU16: u16, ByU32: u32, ByU64: u64, ByU128: u128, ByUsize: usize,
    ByI8: i8, ByI16: i16, ByI32: i32, ByI64: i64, ByI128: i128, ByIsize: isize,
    ByNonZeroU16: NonZeroU16, ByNonZeroI8: NonZeroI8,
    ByNonZeroU64: NonZero<u64>, ByNonZeroI128: NonZero<i128>,
    ByBool: bool, ByOptionalBool: Option<bool>, ByBoxedInteger: Box<u32>,
    ByChar: char, ByUuid: Uuid, ByMoment: DateTime<Utc>, ByOffset: DateTime<FixedOffset>,
    ByDay: NaiveDate, ByAddress: Ipv4Addr, ByAddress6: Ipv6Addr,
    ByColor: Color, ByShade: Shade, ByUserId: UserId, ById: Id<Color>,
    ByString: String, ByCow: Cow<'static, str>, BySlug: Slug, ByCell: Cell,
    ByNaive: NaiveDateTime, ByIp: IpAddr, ByPath: PathBuf,
}

/// Whether a name matches `names`, as a validator reads it.
fn matcher(names: &Value) -> impl Fn(&str) -> bool {
    let reference = names.get("$ref").map(|reference| {
        assert_eq!(reference, "#/components/schemas/Color");
        json!(["dark-red", "g"])
    });
    let listed = reference.or_else(|| {
        assert_eq!(names["type"], "string", "{names}");
        names.get("enum").cloned()
    });
    let pattern = regex::Regex::new(&pattern_of(names)).unwrap();
    move |name| {
        let is_listed = |listed: &Value| listed.as_array().unwrap().contains(&json!(name));
        listed
            .as_ref()
            .map_or_else(|| pattern.is_match(name), is_listed)
    }
}

/// The `pattern` of `names`, or one for its `format`; any text without both.
fn pattern_of(names: &Value) -> String {
    let pattern = match names["format"].as_str() {
        None => names["pattern"].as_str().unwrap_or_default(),
        Some("char") => "^(?s:.)$",
        Some("uuid") => "^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$",
        Some("date") => r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$",
        Some("date-time") => r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)$",
        Some("ipv4") => r"^(25[0-5]|(2[0-4]|1\d|[1-9]|)\d)(\.(25[0-5]|(2[0-4]|1\d|[1-9]|)\d)){3}$",
        Some("ipv6") => r"^[0-9a-f:]*:[0-9a-f:]*(\d+(\.\d+){3})?$",
        Some(other) => panic!("an unexpected format: {other}"),
    };
    pattern.to_string()
}

/// Names of every kind, and forms of a number, a `bool` and a date near the one
/// serde reads.
const NAMES: &[&str] = &[
    "",
    " ",
    "a",
    "é",
    "ab",
    "abc",
    "Abc",
    "0",
    "1",
    "7",
    "42",
    "127",
    "-1",
    "-7",
    "-128",
    "-0",
    "+1",
    "+0",
    "01",
    "00",
    "-01",
    "007",
    " 1",
    "1 ",
    "\t1",
    "1\n",
    "1.0",
    "1.5",
    "-1.0",
    "1e2",
    "1E2",
    "0x1",
    "1_000",
    "--1",
    "- 1",
    "-",
    "+",
    "NaN",
    "null",
    "٣",
    "true",
    "false",
    "True",
    "TRUE",
    " true",
    "true ",
    "t",
    "dark-red",
    "DarkRed",
    "g",
    "Green",
    "custom",
    "Custom",
    "67e55044-10b1-426f-9247-bb680e5fe0c8",
    "67e55044-10b1-426f-9247-bb680e5fe0c",
    "2024-02-29",
    "2024-2-9",
    "2023-02-31",
    "2024-02-29T10:00:00Z",
    "2024-02-29T10:00:00.5+09:00",
    "2024-02-29T10:00:00",
    "2024-02-29 10:00:00",
    "127.0.0.1",
    "127.0.0.01",
    "256.0.0.1",
    "::1",
    "fe80::1%eth0",
    "1.2.3",
    "/tmp/x",
    "7-3",
    "7-",
    "7-300",
];

#[test]
fn a_name_is_documented_as_serde_reads_and_writes_it() {
    let mut limited = 0;
    for Map {
        key,
        names,
        written_back,
    } in maps()
    {
        let Some(names) = names else { continue };
        limited += 1;
        let matches = matcher(&names);
        let mut read = 0;
        for name in NAMES {
            let documented = matches(name);
            let written = written_back(name);
            // A month has no 31 days of its own in a `format`.
            if documented && *name != "2023-02-31" {
                assert!(
                    written.is_some(),
                    "{key} refuses {name:?}, {names} does not"
                );
            }
            // serde reads other spellings of what has a format: `2024-2-9`.
            if !documented && names.get("format").is_none() {
                assert_eq!(written, None, "{key} reads {name:?}, {names} refuses it");
            }
            if let Some(written) = written {
                assert!(matches(&written), "{key} writes {written:?}: {names}");
                read += 1;
            }
        }
        assert!(read > 0, "{key} reads none of the names");
    }
    assert_eq!(limited, 30);
}

/// The key types of any string, or of one with no known form, have no names.
#[test]
fn a_key_of_any_string_has_no_names() {
    let any: Vec<_> = maps()
        .into_iter()
        .filter(|map| map.names.is_none())
        .collect();
    let keys: Vec<_> = any.iter().map(|map| map.key).collect();
    assert_eq!(
        keys,
        [
            "String",
            "Cow<'static, str>",
            "Slug",
            "Cell",
            "NaiveDateTime",
            "IpAddr",
            "PathBuf"
        ]
    );
    // `Slug` has a rule no key is asked for.
    let slug = keys.iter().position(|key| *key == "Slug").unwrap();
    assert_eq!((any[slug].written_back)("a").as_deref(), Some("a"));
}

/// The tag of an internally tagged map is a name of the object as well.
#[derive(Debug, PartialEq, Serialize, Deserialize, Schema)]
#[serde(tag = "kind")]
pub enum Tagged {
    Colors(HashMap<Color, u8>),
}

#[test]
fn a_tagged_map_allows_its_tag() {
    let value = Tagged::Colors(HashMap::from([(Color::Green, 1)]));
    let written = serde_json::to_value(&value).unwrap();
    assert_eq!(written, json!({ "kind": "Colors", "g": 1 }));
    assert_eq!(serde_json::from_value::<Tagged>(written).unwrap(), value);
}
