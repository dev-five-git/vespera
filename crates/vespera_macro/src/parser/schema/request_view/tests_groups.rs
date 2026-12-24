//! Round-43 regression tests: a `$t:ty` fragment (`Type::Group`) and a
//! parenthesised `(T)` read as the type they wrap, in the request view's
//! `Option` / relation detection. A sidecar of `request_view`.

use std::collections::{BTreeSet, HashMap, HashSet};

use rstest::rstest;
use serde_json::json;

use super::super::{enum_schema::parse_enum_to_schema, struct_schema::parse_struct_to_schema};
use super::test_support::{flat_kinds, item_differs, item_idents, kinds_by_ident, sources_of};
use super::*;

/// `ty` wrapped the way `macro_rules!` wraps a `$t:ty` fragment.
fn invisible(ty: &str) -> syn::Type {
    syn::Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(syn::parse_str(ty).unwrap()),
    })
}

/// An `Option` written through a `$t:ty` fragment or `(..)` is the same
/// `Option`: its field differs per direction (serde accepts it absent on
/// input, and writes `null` on output).
#[rstest]
#[case::invisible_group(invisible("Option<u8>"))]
#[case::paren(syn::parse_str("(Option<u8>)").unwrap())]
fn option_through_groups_differs_per_direction(#[case] ty: syn::Type) {
    let item: syn::Item = syn::parse_quote!(struct A { y: #ty });
    let flat = flat_kinds(&[]);
    assert!(item_differs(&item, &flat));
}

/// The request view of an `Option` through a `$t:ty` fragment accepts the key
/// absent, so it is not `required` (as for the bare `Option`).
#[rstest]
#[case::invisible_group(invisible("Option<u8>"))]
#[case::paren(syn::parse_str("(Option<u8>)").unwrap())]
fn option_through_groups_is_not_required_on_input(#[case] ty: syn::Type) {
    let item: syn::ItemStruct = syn::parse_quote!(struct S { y: #ty });
    let schema = with_request_view(|| {
        parse_struct_to_schema(
            &item,
            &HashSet::<String>::new(),
            &HashMap::<String, String>::new(),
        )
    });
    let value = serde_json::to_value(schema).unwrap();
    let required = value["required"].as_array().cloned().unwrap_or_default();
    assert!(!required.contains(&json!("y")), "{value}");
}

/// serde fills a missing `Box<Option<T>>` with `None`: a std wrapper hands its
/// deserializer on to the `Option`, at any depth. The request view does not
/// require such a field either, and the two views differ. A codec makes the key
/// mandatory again, a wrapper around anything else never was optional, and a
/// documented type named like a wrapper is the struct it is.
#[rstest]
#[case::boxed("Box<Option<u8>>", true)]
#[case::arc("std::sync::Arc<Option<u8>>", true)]
#[case::rc("std::rc::Rc<Option<u8>>", true)]
#[case::cow("std::borrow::Cow<'static, Option<u8>>", true)]
#[case::cell("std::cell::Cell<Option<u8>>", true)]
#[case::ref_cell("std::cell::RefCell<Option<u8>>", true)]
#[case::mutex("std::sync::Mutex<Option<u8>>", true)]
#[case::rw_lock("std::sync::RwLock<Option<u8>>", true)]
#[case::nested("Box<std::sync::Arc<Option<u8>>>", true)]
#[case::option_of_option("Box<Option<Option<u8>>>", true)]
#[case::parenthesized("(Box<(Option<u8>)>)", true)]
#[case::no_option("Box<Vec<Option<u8>>>", false)]
#[case::other_generic("Vec<Option<u8>>", false)]
#[case::documented_cell("Cell<Option<u8>>", false)]
fn option_behind_a_std_wrapper_is_not_required_on_input(#[case] ty: &str, #[case] absent: bool) {
    let own = ("Cell", "struct Cell<T> { t: T }");
    let known: HashSet<&str> = HashSet::from([own.0]);
    let definitions: HashMap<&str, &str> = HashMap::from([own]);
    let documented = [syn::parse_str(own.1).unwrap()];
    let flat = flat_kinds(&sources_of(&documented));
    let required = |src: &str| {
        let item: syn::ItemStruct = syn::parse_str(src).unwrap();
        let schema = parse_struct_to_schema(&item, &known, &definitions);
        serde_json::to_value(schema).unwrap()["required"].clone()
    };
    let differs = |src: &str| item_differs(&syn::parse_str(src).unwrap(), &flat);

    let plain = format!("struct S {{ y: {ty}, z: Box<u8> }}");
    assert_eq!(required(&plain), json!(["y", "z"]), "{ty}");
    let expected = if absent {
        json!(["z"])
    } else {
        json!(["y", "z"])
    };
    assert_eq!(with_request_view(|| required(&plain)), expected, "{ty}");
    assert_eq!(differs(&plain), absent, "{ty}");

    // serde asks for the key again when a codec reads the field.
    let codec = format!(
        r#"struct S {{ #[serde(with = "m")] #[schema(value_type = Option<u8>)] y: {ty}, z: u8 }}"#
    );
    assert_eq!(
        with_request_view(|| required(&codec)),
        json!(["y", "z"]),
        "{ty}"
    );
    assert!(!differs(&codec), "{ty}");

    // Left out by both sides: nothing differs (one of the two stays required).
    let omitted = format!(r#"struct S {{ #[serde(skip_serializing_if = "f")] y: {ty}, z: u8 }}"#);
    assert_eq!(required(&omitted), json!(["z"]), "{ty}");
    assert_eq!(differs(&omitted), !absent, "{ty}");
}

/// The premise of the test above, checked against serde itself.
#[test]
fn serde_fills_a_missing_wrapped_option() {
    use std::{borrow::Cow, cell, sync};
    #[derive(serde::Deserialize)]
    struct S {
        boxed: Box<Option<u8>>,
        cow: Cow<'static, Option<u8>>,
        cell: cell::Cell<Option<u8>>,
        ref_cell: cell::RefCell<Option<u8>>,
        mutex: sync::Mutex<Option<u8>>,
        rw_lock: sync::RwLock<Option<u8>>,
        nested: Box<cell::RefCell<Option<u8>>>,
    }
    let s: S = serde_json::from_str("{}").unwrap();
    assert_eq!((*s.boxed, *s.cow, s.cell.get()), (None, None, None));
    assert_eq!((*s.ref_cell.borrow(), *s.nested.borrow()), (None, None));
    assert_eq!(*s.mutex.lock().unwrap(), None);
    assert_eq!(*s.rw_lock.read().unwrap(), None);
}

/// A `#[serde(transparent)]` struct and a `from` / `try_from` conversion hand
/// the missing key on as well, so a field of such a type is not required on
/// input when serde ends at an `Option`. A plain newtype asks for the key, and
/// so does a field function.
#[rstest]
#[case::transparent("Nick", true)]
#[case::named_field("Named", true)]
#[case::generic("Patch<String>", true)]
#[case::boxed("Box<Nick>", true)]
#[case::nested("Outer", true)]
#[case::from("Loose", true)]
#[case::try_from("Choice", true)]
#[case::newtype("Plain", false)]
#[case::no_option("Word", false)]
#[case::codec("Coded", false)]
#[case::endless("Endless", false)]
// A documented limit: no definition says what an alias stands for.
#[case::alias("Short", false)]
#[case::array("[Option<u8>; 2]", false)]
fn a_type_read_as_an_option_is_not_required_on_input(#[case] ty: &str, #[case] absent: bool) {
    let sources = [
        ("Nick", "#[serde(transparent)] struct Nick(Option<String>);"),
        (
            "Named",
            "#[serde(transparent)] struct Named { value: Option<String>, #[serde(skip)] own: u8 }",
        ),
        ("Patch", "#[serde(transparent)] struct Patch<T>(Option<T>);"),
        ("Outer", "#[serde(transparent)] struct Outer(Box<Nick>);"),
        (
            "Loose",
            "#[serde(from = \"Option<String>\")] struct Loose(String);",
        ),
        (
            "Choice",
            "#[serde(try_from = \"Option<String>\")] enum Choice { A, B }",
        ),
        ("Plain", "struct Plain(Option<String>);"),
        ("Word", "#[serde(transparent)] struct Word(String);"),
        (
            "Coded",
            "#[serde(transparent)] struct Coded(#[serde(deserialize_with = \"m\")] Option<String>);",
        ),
        (
            "Endless",
            "#[serde(transparent)] struct Endless(Box<Endless>);",
        ),
        (
            "Short",
            "#[serde(transparent)] type Short = Option<String>;",
        ),
    ];
    let known: HashSet<&str> = sources.iter().map(|(name, _)| *name).collect();
    let definitions: HashMap<&str, &str> = HashMap::from(sources);
    let documented = sources.map(|(_, source)| syn::parse_str(source).unwrap());
    let flat = flat_kinds(&sources_of(&documented));

    let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ y: {ty}, z: u8 }}")).unwrap();
    let required = || {
        let schema = parse_struct_to_schema(&item, &known, &definitions);
        serde_json::to_value(schema).unwrap()["required"].clone()
    };
    assert_eq!(required(), json!(["y", "z"]));
    let expected = if absent {
        json!(["z"])
    } else {
        json!(["y", "z"])
    };
    assert_eq!(with_request_view(required), expected);
    assert_eq!(item_differs(&syn::Item::Struct(item), &flat), absent);

    let tagged = format!(r#"#[serde(tag = "t", content = "c")] enum E {{ A({ty}) }}"#);
    let item: syn::ItemEnum = syn::parse_str(&tagged).unwrap();
    let required = || {
        let schema = parse_enum_to_schema(&item, &known, &definitions);
        serde_json::to_value(schema).unwrap()["oneOf"][0]["required"].clone()
    };
    assert_eq!(required(), json!(["t", "c"]));
    let expected = if absent {
        json!(["t"])
    } else {
        json!(["t", "c"])
    };
    assert_eq!(with_request_view(required), expected);
    assert_eq!(item_differs(&syn::Item::Enum(item), &flat), absent);
}

/// The premise of the test above, checked against serde itself.
#[test]
fn serde_hands_a_missing_key_on_to_the_type_it_reads() {
    use serde::{Deserialize, Deserializer, de::DeserializeOwned};
    fn text<'de, D: Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
        String::deserialize(from).map(Some)
    }
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Nick(Option<String>);
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Patch<T>(Option<T>);
    #[derive(Deserialize)]
    #[serde(from = "Option<String>")]
    struct Loose(bool);
    impl From<Option<String>> for Loose {
        fn from(value: Option<String>) -> Self {
            Self(value.is_none())
        }
    }
    #[derive(Deserialize)]
    struct Plain(#[allow(dead_code)] Option<String>);
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Coded(
        #[serde(deserialize_with = "text")]
        #[allow(dead_code)]
        Option<String>,
    );
    #[derive(Deserialize)]
    struct S<T> {
        y: T,
    }
    fn missing<T: DeserializeOwned>() -> Option<T> {
        serde_json::from_str::<S<T>>("{}").ok().map(|s| s.y)
    }
    assert!(missing::<Nick>().is_some_and(|nick| nick.0.is_none()));
    assert!(missing::<Box<Patch<u8>>>().is_some_and(|patch| patch.0.is_none()));
    assert!(missing::<Loose>().is_some_and(|loose| loose.0));
    assert!(missing::<Plain>().is_none());
    assert!(missing::<Coded>().is_none());
}

/// The content key of an adjacently tagged newtype variant is read the same
/// way, and an internally tagged one never carries `None`.
#[test]
fn tagged_variants_look_through_a_std_wrapper_to_the_option() {
    let base = ("Base", "struct Base { a: u8 }");
    let known: HashSet<&str> = HashSet::from([base.0]);
    let definitions: HashMap<&str, &str> = HashMap::from([base]);
    let branch = |src: &str| {
        let item: syn::ItemEnum = syn::parse_str(src).unwrap();
        let schema = parse_enum_to_schema(&item, &known, &definitions);
        serde_json::to_value(schema).unwrap()["oneOf"][0].clone()
    };
    for (ty, absent) in [
        ("Option<u8>", true),
        ("Box<Option<u8>>", true),
        ("Box<u8>", false),
    ] {
        let src = format!(r#"#[serde(tag = "t", content = "c")] enum E {{ A({ty}) }}"#);
        assert_eq!(branch(&src)["required"], json!(["t", "c"]), "{ty}");
        let expected = if absent {
            json!(["t"])
        } else {
            json!(["t", "c"])
        };
        let request = with_request_view(|| branch(&src));
        assert_eq!(request["required"], expected, "{ty}");
        let item = syn::parse_str(&src).unwrap();
        assert_eq!(item_differs(&item, &flat_kinds(&[])), absent, "{ty}");
    }
    let internal = |ty: &str| branch(&format!(r#"#[serde(tag = "t")] enum E {{ A({ty}) }}"#));
    assert_eq!(internal("Box<Option<Base>>"), internal("Base"));
}

/// A `BelongsTo<user::Entity>` field through a `$t:ty` fragment references its
/// target component, as the bare relation does.
#[test]
fn relation_through_group_references_its_target() {
    let relation = invisible("BelongsTo<user::Entity>");
    let item: syn::Item = syn::parse_quote!(struct Post { author: #relation });
    let known = BTreeSet::from(["User".to_string()]);
    assert!(item_idents(&item, &known).contains("User"));
}

/// `struct W<T>(Option<T>)` reads like its argument, as a flattened `Option<T>`
/// does: `W<HashMap<..>>` is a map (every key), `W<Page>` leaves only its own.
#[test]
fn generic_option_newtype_reads_like_its_argument() {
    let items: Vec<syn::Item> = [
        "struct Wrap<T>(Option<T>);",
        "struct Holds { #[serde(flatten)] w: Wrap<HashMap<String, u8>> }",
        "struct Page { page: u32 }",
        "struct Keeps { #[serde(flatten)] w: Wrap<Page> }",
    ]
    .iter()
    .map(|src| syn::parse_str(src).unwrap())
    .collect();
    let kinds = kinds_by_ident(&items);
    assert_eq!(kinds.get("Holds"), Some(&FlatKind::Map));
    assert_eq!(
        kinds.get("Keeps"),
        Some(&FlatKind::Leaves { known_keys: true })
    );
}
