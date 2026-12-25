//! The shared reader and writer, held against serde's derive on a twin.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;

use rstest::rstest;
use serde_json::{Value, json};

use super::{Field, Record, from_text};
use crate::openapi::{Contact, Info, OpenApiVersion, Server};
use crate::route::{MediaType, Parameter, PathItem};
use crate::schema::Schema;

/// One field of every kind, and what the derive makes of the same.
macro_rules! twins {
    ($($(#[$serde:meta])* $field:ident: $type:ty,)*) => {
        #[derive(Debug, PartialEq)]
        struct Kinds { $($field: $type,)* }

        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Derived { $($(#[$serde])* $field: $type,)* }

        impl From<Derived> for Kinds {
            fn from(twin: Derived) -> Self {
                Self { $($field: twin.$field,)* }
            }
        }
    };
}

type Stamp = (Option<(u64, u32, u64, u64, bool)>, Option<u64>);

twins! {
    name: String,
    path: PathBuf,
    #[serde(default)]
    flag: bool,
    #[serde(default)]
    status: u16,
    #[serde(default)]
    kept_none: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    some: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    list: Vec<(u16, String)>,
    #[serde(default)]
    stamps: HashMap<String, Stamp>,
    #[serde(default)]
    boxed: Option<Box<BTreeMap<String, Value>>>,
    #[serde(default)]
    triple: (bool, u64, Option<PathBuf>),
}

crate::record!(Kinds {
    name: "name" required,
    path: "path" required,
    flag: "flag" always,
    status: "status" always,
    kept_none: "kept_none" always,
    some: "some" some,
    list: "list" filled,
    stamps: "stamps" always,
    boxed: "boxed" always,
    triple: "triple" always,
});

const LEAST: &str = r#"{"name":"n","path":"a/b"}"#;
const FULL: &str = r#"{"name":"é\n","path":"a/b","flag":true,"status":404,"kept_none":7,"some":1,"list":[[200,"ok"],[404,"no"]],"stamps":{"f":[[1,2,3,4,true],5]},"boxed":{"a":[1,{"b":null}]},"triple":[true,9,"x"]}"#;

/// Both read the same and write the same text.
#[rstest]
#[case::least(LEAST)]
#[case::full(FULL)]
#[case::nulls(r#"{"name":"n","path":"p","some":null,"kept_none":null,"boxed":null,"stamps":{"f":[null,null]}}"#)]
#[case::unknown_key(r#"{"name":"n","unknown":{"a":[1]},"path":"p"}"#)]
#[case::repeated_map_key(r#"{"name":"n","path":"p","stamps":{"f":[null,1],"f":[null,2]}}"#)]
#[case::empty_containers(r#"{"name":"n","path":"p","list":[],"stamps":{},"boxed":{}}"#)]
fn a_record_is_what_the_derive_makes_of_it(#[case] text: &str) {
    let ours: Kinds = from_text(text).unwrap();
    let derived: Derived = serde_json::from_str(text).unwrap();
    assert_eq!(
        serde_json::to_string(&ours.view()).unwrap(),
        serde_json::to_string(&derived).unwrap()
    );
    assert_eq!(ours, derived.into());
}

/// (`Rc` is a field, though serde reads none without its feature `rc`.)
#[test]
fn a_shared_value_is_read_into_its_only_owner() {
    let flags: Rc<Vec<bool>> = from_text("[true,false]").unwrap();
    assert_eq!(*flags, [true, false]);
    assert_eq!(
        serde_json::to_string(&flags.view()).unwrap(),
        "[true,false]"
    );
}

/// Not every format has unsigned numbers only.
#[test]
fn a_signed_number_is_read_where_it_fits() {
    use serde_core::de::value::{Error, I64Deserializer};
    use serde_core::de::{DeserializeSeed as _, IntoDeserializer as _};

    let mut status = 0_u16;
    let mut read = |number: i64| {
        let number: I64Deserializer<Error> = number.into_deserializer();
        super::Fill::plain(status.slot()).deserialize(number)
    };
    assert!(read(-1).is_err());
    assert!(read(404).is_ok());
    assert_eq!(status, 404);
}

/// What the derive refuses is refused in the same words at the same place.
#[rstest]
#[case::missing(r#"{"name":"n"}"#)]
#[case::repeated(r#"{"name":"n","name":"m","path":"p"}"#)]
#[case::text(r#"{"name":1,"path":"p"}"#)]
#[case::null_text(r#"{"name":null,"path":"p"}"#)]
#[case::flag(r#"{"name":"n","path":"p","flag":"yes"}"#)]
#[case::too_large(r#"{"name":"n","path":"p","status":65536}"#)]
#[case::negative(r#"{"name":"n","path":"p","status":-1}"#)]
#[case::fraction(r#"{"name":"n","path":"p","some":1.5}"#)]
#[case::list(r#"{"name":"n","path":"p","list":{}}"#)]
#[case::item(r#"{"name":"n","path":"p","list":[[200,"ok"],[1,2]]}"#)]
#[case::map(r#"{"name":"n","path":"p","stamps":[]}"#)]
#[case::value_of_a_map(r#"{"name":"n","path":"p","stamps":{"f":[null,"x"]}}"#)]
#[case::unknown_malformed(r#"{"name":"n","path":"p","unknown":[1,}"#)]
#[case::trailing(r#"{"name":"n","path":"p"} x"#)]
#[case::not_an_object("true")]
fn a_refusal_is_worded_as_the_derive_words_it(#[case] text: &str) {
    let ours = from_text::<Kinds>(text).unwrap_err().to_string();
    let derived = serde_json::from_str::<Derived>(text)
        .unwrap_err()
        .to_string();
    assert_eq!(ours, derived.replace("struct Derived", "struct Kinds"));
}

/// Without keys the values are read in the order of the fields.
#[test]
fn an_array_is_read_by_position() {
    let server: Server = serde_json::from_str(r#"["/v1","d"]"#).unwrap();
    assert_eq!(
        (server.url, server.description),
        ("/v1".into(), Some("d".into()))
    );
    let error = serde_json::from_str::<Server>("[]").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid length 0, expected struct Server"),
        "{error}"
    );
}

/// A user's own struct can hold a record between its fields: serde hands it
/// over from a buffer, where an absent value is a unit.
#[test]
fn a_record_can_be_flattened_into_a_derived_struct() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Team {
        id: u8,
        #[serde(flatten)]
        contact: Contact,
    }
    let team: Team = serde_json::from_str(r#"{"id":1,"name":null,"email":"a@b"}"#).unwrap();
    assert_eq!(
        serde_json::to_value(&team).unwrap(),
        json!({ "id": 1, "email": "a@b" })
    );
}

#[rstest]
#[case::unknown_version(
    serde_json::from_str::<OpenApiVersion>("\"2.0\"").map(drop),
    "unknown variant `2.0`, expected one of `3.0.0`, `3.0.1`, `3.0.2`, `3.0.3`, `3.0.4`, `3.1.0`, `3.1.1`, `3.1.2`"
)]
#[case::an_open_object(
    serde_json::from_str::<Info>("[]").map(drop),
    "expected struct Info"
)]
#[case::unknown_key_of_an_open_object(
    serde_json::from_str::<PathItem>(r#"{"other":1e999}"#).map(drop),
    "number out of range"
)]
fn what_is_refused_is_named(#[case] read: serde_json::Result<()>, #[case] message: &str) {
    let error = read.unwrap_err().to_string();
    assert!(error.contains(message), "{error}");
}

/// Each part of the reader says what it expects when it is handed another type.
#[test]
fn every_visitor_says_what_it_expects() {
    use serde_core::de::value::{Error, MapDeserializer, U32Deserializer, UnitDeserializer};
    use serde_core::de::{DeserializeSeed as _, Deserializer, IntoDeserializer};

    fn refused<'de>(
        value: &mut impl Field,
        input: impl Deserializer<'de, Error = Error>,
    ) -> String {
        super::Fill::plain(value.slot())
            .deserialize(input)
            .unwrap_err()
            .to_string()
    }
    let unit = || -> UnitDeserializer<Error> { ().into_deserializer() };
    let number = || -> U32Deserializer<Error> { 1_u32.into_deserializer() };
    let mut version = OpenApiVersion::V3_1_0;
    let mut contact = Contact::blank();
    let messages = [
        refused(&mut 0_u16, unit()),
        refused(&mut version, unit()),
        refused(&mut version, number()),
        refused(&mut Some(String::new()), number()),
        refused(&mut Vec::<String>::new(), unit()),
        refused(&mut BTreeMap::<String, String>::new(), unit()),
        refused(&mut contact, unit()),
        refused(
            &mut contact,
            MapDeserializer::new([(1_u32, 1_u32)].into_iter()),
        ),
    ];
    insta::assert_snapshot!(messages.join("\n"), @r"
    invalid type: unit value, expected u16
    invalid type: unit value, expected enum OpenApiVersion
    invalid type: integer `1`, expected variant identifier
    invalid type: integer `1`, expected option
    invalid type: unit value, expected a sequence
    invalid type: unit value, expected a map
    invalid type: unit value, expected struct Contact
    invalid type: integer `1`, expected field identifier
    ");
}

/// A value that cannot be written ends the writing, however deep it is.
#[rstest]
#[case::in_a_list(json!([1]))]
#[case::in_a_map(json!({ "a": 1 }))]
fn a_value_that_cannot_be_written_is_an_error(#[case] shape: Value) {
    let broken = || Schema {
        minimum: Some(f64::NAN),
        ..Schema::number()
    };
    let inline = || crate::SchemaRef::Inline(Box::new(broken()));
    let schema = if shape.is_array() {
        Schema {
            all_of: Some(vec![inline(), inline()]),
            ..Schema::default()
        }
    } else {
        Schema {
            properties: Some(BTreeMap::from([("a".to_owned(), inline())])),
            ..Schema::default()
        }
    };
    let error = serde_json::to_string(&schema).unwrap_err().to_string();
    assert!(
        error.contains("numeric constraint must be finite"),
        "{error}"
    );
    let media = MediaType {
        schema: Some(crate::SchemaRef::Inline(Box::new(schema))),
        example: None,
        examples: None,
        encoding: None,
    };
    assert!(serde_json::to_value(&media).is_err());
    let by_status = HashMap::from([("200".to_owned(), media)]);
    assert!(serde_json::to_value(by_status.view()).is_err());
}

/// So does an output that is full, wherever that is.
#[test]
fn a_full_output_ends_the_writing() {
    let schema = Schema {
        example: Some(json!("a")),
        examples: Some(vec![json!("b"), json!(2)]),
        r#enum: Some(vec![json!("a"), json!(1)]),
        nullable: Some(true),
        ..Schema::string()
    };
    let text = serde_json::to_string(&schema).unwrap();
    let written = |room: usize| {
        let mut output = vec![0; room];
        let end = serde_json::to_writer(output.as_mut_slice(), &schema);
        end.map(|()| String::from_utf8(output).unwrap())
    };
    assert!((0..text.len()).all(|room| written(room).is_err()), "{text}");
    assert_eq!(written(text.len()).unwrap(), text);
}

/// Only an open record keeps the `x-*` keys.
#[test]
fn a_closed_record_has_no_place_for_an_extension() {
    let mut closed: Kinds = from_text(LEAST).unwrap();
    assert!(closed.extensions().is_none());
}

/// The buffer of an inline object is read once: a nested one is not buffered
/// again, and still refuses a reference by name.
#[rstest]
#[case::top(r##"{"$ref":"#/x"}"##, "supported as a Parameter Object")]
#[case::nested(
    r##"{"name":"p","in":"query","examples":{"a":{"$ref":"#/x"}}}"##,
    "supported as a Example Object"
)]
#[case::repeated_below(
    r#"{"name":"p","in":"query","examples":{"a":{"value":{"b":1,"b":2}}}}"#,
    "duplicate field `b`"
)]
fn an_inline_object_refuses_a_reference(#[case] text: &str, #[case] message: &str) {
    let error = serde_json::from_str::<Parameter>(text)
        .unwrap_err()
        .to_string();
    assert!(error.contains(message), "{error}");
}
