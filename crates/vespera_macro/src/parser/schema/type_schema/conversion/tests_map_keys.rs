//! The `propertyNames` of a map, by the type of its keys.

use rstest::rstest;
use serde_json::{Value, json};

use super::*;
use crate::parser::schema::request_view::with_request_view;

const UNSIGNED: &str = "^(0|[1-9][0-9]*)$";
const SIGNED: &str = "^(0|-?[1-9][0-9]*)$";
const SIGNED_128: &str = "^-?(0|[1-9][0-9]*)$";
const POSITIVE: &str = "^[1-9][0-9]*$";
const NON_ZERO: &str = "^-?[1-9][0-9]*$";

fn schema_among(types: &[(&str, &str)], ty: &str) -> Value {
    let definitions: HashMap<&str, &str> = types.iter().copied().collect();
    let known: HashSet<&str> = definitions.keys().copied().collect();
    let ty: Type = syn::parse_str(ty).unwrap();
    serde_json::to_value(parse_type_to_schema_ref(&ty, &known, &definitions)).unwrap()
}

/// What a map of `key`s says about its names among the documented `types`, in
/// the response and in the request view; `null` for nothing.
fn names_among(types: &[(&str, &str)], key: &str) -> [Value; 2] {
    let read = || {
        let mut map = schema_among(types, &format!("BTreeMap<{key}, u8>"));
        assert_eq!(map["type"], "object", "{map}");
        assert_eq!(map["additionalProperties"]["format"], "uint8", "{map}");
        map["propertyNames"].take()
    };
    [read(), with_request_view(read)]
}

fn digits(pattern: &str) -> Value {
    json!({"type": "string", "pattern": pattern})
}

fn format(format: &str) -> Value {
    json!({"type": "string", "format": format})
}

fn listed(names: &[&str]) -> Value {
    json!({"type": "string", "enum": names})
}

#[rstest]
#[case::unsigned(&["u8", "u16", "u32", "u64", "u128", "usize"], digits(UNSIGNED))]
#[case::signed(&["i8", "i16", "i32", "i64", "isize", "std::primitive::i32"], digits(SIGNED))]
#[case::signed_128(&["i128"], digits(SIGNED_128))]
#[case::positive(
    &["NonZeroU8", "NonZeroU16", "NonZeroU32", "NonZeroU64", "NonZeroU128", "NonZeroUsize",
      "NonZero<u8>", "std::num::NonZero<(usize)>"],
    digits(POSITIVE)
)]
#[case::non_zero(
    &["NonZeroI8", "NonZeroI16", "NonZeroI32", "NonZeroI64", "NonZeroI128", "NonZeroIsize",
      "NonZero<i64>", "NonZero<i128>"],
    digits(NON_ZERO)
)]
#[case::boolean(&["bool"], listed(&["true", "false"]))]
#[case::character(&["char"], format("char"))]
#[case::uuid(&["Uuid", "uuid::Uuid"], format("uuid"))]
#[case::moment(&["DateTime<Utc>", "chrono::DateTime<chrono::FixedOffset>", "DateTimeUtc"], format("date-time"))]
#[case::day(&["NaiveDate", "Date"], format("date"))]
#[case::address(&["Ipv4Addr"], format("ipv4"))]
#[case::address_6(&["std::net::Ipv6Addr"], format("ipv6"))]
#[case::url(&["url::Url"], format("uri"))]
#[case::decimal(&["Decimal"], format("decimal"))]
// What serde looks through.
#[case::behind(
    &["&'a u8", "&u8", "(u8)", "Box<u8>", "Arc<Rc<u8>>", "Cow<'static, u8>", "Option<u8>"],
    digits(UNSIGNED)
)]
// Any string, or nothing is known.
#[case::any(
    &["String", "&str", "Box<str>", "Cow<'static, str>", "Option<String>", "PathBuf", "IpAddr",
      "SocketAddr", "DateTime", "NaiveDateTime", "time::OffsetDateTime", "time::Date", "StatusCode",
      "Vec<u8>", "(u8, u8)", "[u8; 2]", "()", "K", "other::Key<u8>", "<T as Tr>::Out", "Box",
      "NonZero", "NonZero<(u8, u8)>", "NonZero<T>", "f64"],
    Value::Null
)]
fn names_of_a_builtin_key(#[case] keys: &[&str], #[case] expected: Value) {
    for key in keys {
        let both = [expected.clone(), expected.clone()];
        assert_eq!(names_among(&[], key), both, "{key}");
    }
}

/// A `macro_rules!` fragment is a group around the type.
#[test]
fn a_grouped_key_is_the_type_in_it() {
    let elem = Box::new(syn::parse_quote!(u8));
    let group = Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem,
    });
    let none = HashSet::<String>::new();
    let names = map_keys::property_names(&group, &none, &HashMap::<String, String>::new());
    assert_eq!(serde_json::to_value(names).unwrap(), digits(UNSIGNED));
}

fn kind() -> Value {
    json!({"$ref": "#/components/schemas/Kind"})
}

/// A documented key type is what it is on the wire: `definition` declares
/// `Kind` among a few others. `(response, request)`.
#[rstest]
#[case::enumeration("enum Kind { A, B }", kind(), kind())]
#[case::other("enum Kind { A, #[serde(other)] B }", kind(), kind())]
#[case::skipped_data("enum Kind { A, #[serde(skip)] B(String) }", kind(), kind())]
#[case::no_payload("enum Kind { A, B(#[serde(skip)] String) }", kind(), kind())]
#[case::written_only(
    "enum Kind { A, #[serde(skip_deserializing)] B(u8) }",
    Value::Null,
    kind()
)]
#[case::data("enum Kind { A, B(u8) }", Value::Null, Value::Null)]
#[case::codec("enum Kind { A, #[serde(with = \"c\")] B }", Value::Null, Value::Null)]
#[case::untagged_variant("enum Kind { A, #[serde(untagged)] B }", Value::Null, Value::Null)]
#[case::tagged("#[serde(tag = \"t\")] enum Kind { A, B }", Value::Null, Value::Null)]
#[case::untagged("#[serde(untagged)] enum Kind { A }", Value::Null, Value::Null)]
#[case::converted(
    "#[serde(into = \"u8\", try_from = \"String\")] enum Kind { A, B(u8) }",
    digits(UNSIGNED),
    Value::Null
)]
#[case::repr(
    "#[derive(Serialize_repr, Deserialize_repr)] #[repr(i8)] enum Kind { A = -1, B, C = 5 }",
    listed(&["-1", "0", "5"]),
    listed(&["-1", "0", "5"])
)]
#[case::repr_other(
    "#[derive(Serialize_repr, Deserialize_repr)] #[repr(u8)] enum Kind { A = 1, #[serde(other)] B = 2 }",
    listed(&["1", "2"]),
    Value::Null
)]
#[case::repr_unknown(
    "#[derive(Serialize_repr)] #[repr(u8)] enum Kind { A = BASE }",
    Value::Null,
    kind()
)]
#[case::newtype("struct Kind(i64);", digits(SIGNED), digits(SIGNED))]
#[case::newtype_string("struct Kind(String);", Value::Null, Value::Null)]
// garde validates no key.
#[case::newtype_rules(
    "struct Kind(#[garde(length(min = 3))] String);",
    Value::Null,
    Value::Null
)]
#[case::newtype_schema(
    "struct Kind(#[schema(minimum = 3)] u8);",
    digits(UNSIGNED),
    digits(UNSIGNED)
)]
#[case::newtype_of_newtype("struct Kind(Box<Outer>);", format("uuid"), format("uuid"))]
#[case::newtype_of_enum(
    "struct Kind(Color);",
    json!({"$ref": "#/components/schemas/Color"}),
    json!({"$ref": "#/components/schemas/Color"})
)]
#[case::newtype_of_itself("struct Kind(Box<Kind>);", Value::Null, Value::Null)]
#[case::newtype_documented(
    "struct Kind(#[schema(value_type = Uuid)] Opaque);",
    format("uuid"),
    format("uuid")
)]
#[case::newtype_any("struct Kind(#[schema(any)] u8);", Value::Null, Value::Null)]
#[case::newtype_codec(
    "struct Kind(#[serde(serialize_with = \"my::write\")] u8);",
    Value::Null,
    digits(UNSIGNED)
)]
#[case::transparent(
    "#[serde(transparent)] struct Kind { #[serde(skip)] cached: u8, id: Uuid }",
    format("uuid"),
    format("uuid")
)]
#[case::transparent_two(
    "#[serde(transparent)] struct Kind { a: u8, b: u8 }",
    Value::Null,
    Value::Null
)]
#[case::value_type(
    "#[schema(value_type = NaiveDate)] struct Kind { days: i32 }",
    format("date"),
    format("date")
)]
#[case::refers(
    "#[schema(ref = \"Color\")] struct Kind(u8);",
    Value::Null,
    Value::Null
)]
#[case::object("struct Kind { a: u8 }", Value::Null, Value::Null)]
#[case::tuple("struct Kind(u8, u8);", Value::Null, Value::Null)]
#[case::unit("struct Kind;", Value::Null, Value::Null)]
#[case::no_type("fn Kind() {}", Value::Null, Value::Null)]
#[case::no_rust("Kind!", Value::Null, Value::Null)]
fn names_of_a_documented_key(
    #[case] definition: &str,
    #[case] response: Value,
    #[case] request: Value,
) {
    let types = [
        ("Kind", definition),
        ("Outer", "struct Outer(Uuid);"),
        ("Color", "enum Color { Red }"),
    ];
    assert_eq!(names_among(&types, "Kind"), [response, request]);
}

/// The parameters of a generic key are not resolved; a key that is written
/// without them has its names.
#[test]
fn names_of_a_generic_key() {
    let id = "#[serde(transparent)] struct Id<T> { raw: u32, #[serde(skip)] of: PhantomData<T> }";
    let types = [("Id", id), ("Key", "struct Key<r#K>(Vec<K>);")];
    let both = [digits(UNSIGNED), digits(UNSIGNED)];
    assert_eq!(names_among(&types, "Id<User>"), both);
    assert_eq!(names_among(&types, "Key<u8>"), [Value::Null, Value::Null]);
}

/// The type a name means is the one the conversion refers to: a documented type
/// called like a builtin, the type of a module, another crate's type.
#[test]
fn names_of_a_key_called_like_another() {
    let types = [
        ("Uuid", "struct Uuid(u8);"),
        ("Foo", "struct Foo(String);"),
        ("b::Foo", "struct Foo(bool);"),
    ];
    let both = |names: Value| [names.clone(), names];
    assert_eq!(names_among(&types, "Uuid"), both(digits(UNSIGNED)));
    assert_eq!(names_among(&types, "uuid::Uuid"), both(format("uuid")));
    assert_eq!(names_among(&types, "Foo"), both(Value::Null));
    assert_eq!(
        names_among(&types, "b::Foo"),
        both(listed(&["true", "false"]))
    );
    // Documented, with a definition nobody has.
    let known = HashSet::from(["Kind"]);
    let ty: Type = syn::parse_str("HashMap<Kind, u8>").unwrap();
    let map = parse_type_to_schema_ref(&ty, &known, &HashMap::<&str, &str>::new());
    let map = serde_json::to_value(map).unwrap();
    assert!(map.get("propertyNames").is_none(), "{map}");
}

/// Around and inside the map: a nullable one, a pointer, a map of maps.
#[test]
fn names_of_a_map_in_another_type() {
    let types = [("Kind", "enum Kind { A }")];
    let map = schema_among(
        &types,
        "Option<Arc<HashMap<u8, Vec<BTreeMap<Kind, bool>>>>>",
    );
    let expected = json!({
        "type": ["object", "null"],
        "additionalProperties": {
            "type": "array",
            "items": {
                "type": "object",
                "additionalProperties": {"type": "boolean"},
                "propertyNames": {"$ref": "#/components/schemas/Kind"},
            },
        },
        "propertyNames": {"type": "string", "pattern": UNSIGNED},
    });
    assert_eq!(map, expected);
    // Its keys are strings.
    let map = schema_among(&types, "serde_json::Map<String, Value>");
    assert_eq!(map, json!({"type": "object", "additionalProperties": true}));
}
