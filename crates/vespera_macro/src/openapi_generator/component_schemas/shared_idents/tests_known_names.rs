//! Two renamed types of one name the parser reads by itself (`a::Date` and
//! `b::Date`, `Json`, `Duration`): every use is the declaration it names,
//! exactly as under a name of its own, never the builtin of that name.

use std::fs;

use serde_json::{Value, json};

use super::tests::{Crate, krate};
use super::tests_ambiguous::Route;
use crate::parser::is_known_type_name;

/// Names of schema builtins, response types and parts, extractors and headers.
/// (Not `String`, nor a prelude name a signature needs as it is.)
const NAMES: [&str; 62] = [
    "AppendHeaders",
    "Arc",
    "BTreeMap",
    "Body",
    "Bytes",
    "BytesMut",
    "Cached",
    "CookieJar",
    "Cow",
    "Date",
    "DateTime",
    "DateTimeUtc",
    "Decimal",
    "Duration",
    "ErrorResponse",
    "Extension",
    "Extensions",
    "FieldData",
    "Form",
    "HasMany",
    "HasOne",
    "HashMap",
    "HashSet",
    "Header",
    "HeaderMap",
    "Host",
    "Html",
    "Infallible",
    "IpAddr",
    "Json",
    "Map",
    "Multipart",
    "NaiveDate",
    "NaiveTime",
    "NamedTempFile",
    "NoContent",
    "NonZero",
    "NonZeroU8",
    "OffsetDateTime",
    "OptionalQuery",
    "Path",
    "PathBuf",
    "PrimitiveDateTime",
    "PrivateCookieJar",
    "Query",
    "Redirect",
    "Response",
    "Result",
    "SocketAddr",
    "Sse",
    "StatusCode",
    "Time",
    "TimeDelta",
    "TypedHeader",
    "TypedMultipart",
    "Url",
    "UserAgent",
    "Uuid",
    "Validated",
    "ValidatedWith",
    "Value",
    "WithRejection",
];

/// The operation of `signature` in a crate declaring the struct `a::{first}`
/// (component `First`) and the enum `b::{second}` (`Second`).
fn operation(krate: &Crate, [first, second]: [&str; 2], signature: &str) -> Value {
    let declare = |module: &str, name: &str, schema: &str, body: &str| {
        let file = format!("src/{module}.rs");
        fs::write(
            krate.temp.path().join(&file),
            format!("pub struct {name};\n"),
        )
        .unwrap();
        krate.schema(
            &file,
            name,
            schema,
            &format!("# [schema (name = \"{schema}\")] {body}"),
        )
    };
    let structs = vec![
        declare(
            "a",
            first,
            "First",
            &format!("pub struct {first} {{ pub one : u8 }}"),
        ),
        declare(
            "b",
            second,
            "Second",
            &format!("# [serde (tag = \"kind\")] pub enum {second} {{ Page {{ page : u32 }} }}"),
        ),
        krate.schema(
            "src/none.rs",
            "Holder",
            "Holder",
            &format!(
                "pub struct Holder {{ pub one : crate :: a :: {first} , \
                 pub many : Vec < crate :: b :: {second} > }}"
            ),
        ),
    ];
    let route = Route {
        path: "/four/{id}",
        ..Route::new("", signature)
    };
    match route.document(krate, structs) {
        Ok(mut document) => Value::Array(vec![
            document["paths"]["/four/{id}"]["post"].take(),
            document["components"]["schemas"]["Holder"].take(),
        ]),
        Err(refused) => refused.into(),
    }
}

#[test]
fn a_name_the_parser_knows_is_like_any_other() {
    let krate = krate();
    // `A` stands for `a`'s type, `B` for `b`'s.
    for signature in [
        "async fn four (axum :: extract :: Query (q) : axum :: extract :: Query < B > , \
         axum :: Json (body) : axum :: Json < A >) \
         -> std :: result :: Result < A , axum :: Json < Holder > >",
        "async fn four (axum :: extract :: Path (id) : axum :: extract :: Path < B > , \
         q : axum :: extract :: Query < A > , body : axum :: Form < Vec < B > >) \
         -> (axum :: http :: StatusCode , axum :: Json < Option < B > >)",
    ] {
        let of = |[first, second]: [&str; 2]| {
            let signature = signature
                .replace("< A", &format!("< crate :: a :: {first}"))
                .replace("< B", &format!("< crate :: b :: {second}"));
            operation(&krate, [first, second], &signature)
        };
        let expected = of(["Zed", "Zeta"]);
        assert!(expected.is_array(), "{expected}");
        let names = NAMES.into_iter().chain(["Item"]);
        let wrong: Vec<&str> = names.filter(|name| of([name, name]) != expected).collect();
        assert_eq!(wrong, Vec::<&str>::new(), "{signature}");
    }
    assert!(NAMES.into_iter().all(is_known_type_name));
}

/// A path is read into the fields of the crate's own generic type, also when it
/// is called like a collection, each of whose elements is a segment.
#[test]
fn a_path_into_a_type_called_like_a_collection() {
    let krate = krate();
    let parameters = |name: &str| {
        let item = format!("pub struct {name} < K , V >");
        fs::write(krate.temp.path().join("src/a.rs"), format!("{item};\n")).unwrap();
        let fields = "pub id : bool , pub key : Option < K > , pub value : Option < V >";
        let own = krate.schema("src/a.rs", name, name, &format!("{item} {{ {fields} }}"));
        let signature = format!(
            "async fn four (axum :: extract :: Path (id) : axum :: extract :: Path < \
             crate :: a :: {name} < u8 , u16 > >) -> axum :: Json < u8 >"
        );
        let route = Route {
            path: "/four/{id}",
            ..Route::new("", &signature)
        };
        let mut document = route.document(&krate, vec![own]).unwrap();
        document["paths"]["/four/{id}"]["post"]["parameters"].take()
    };
    let expected = parameters("Zed");
    assert_eq!(expected[0]["schema"], json!({ "type": "boolean" }));
    for name in ["BTreeMap", "BTreeSet", "HashMap", "HashSet", "VecDeque"] {
        assert_eq!(parameters(name), expected, "{name}");
    }
}
