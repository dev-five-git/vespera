//! Raw-identifier spellings of the axum wrappers (`r#Json<T>`, `r#Form<T>`,
//! `r#String`, `r#Bytes`, `r#Multipart`) document the same response and
//! request body as their plain spellings (sidecar of `response`; the request
//! side lives in `request_body`; `use super::*` semantics preserved).

use std::collections::{HashMap, HashSet};

use rstest::rstest;

use super::*;

fn raw_return_type(text: &str) -> syn::ReturnType {
    syn::parse_str::<syn::Signature>(&format!("fn test() {text}"))
        .expect("signature")
        .output
}

/// The documented responses of `-> {ret}`, with `User` a crate schema.
fn responses_of(ret: &str) -> serde_json::Value {
    let known_schemas: HashSet<&str> = HashSet::from(["User"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("User", "pub struct User { pub id: u32 }")]);
    let responses = parse_return_type(&raw_return_type(ret), &known_schemas, &struct_definitions);
    serde_json::to_value(responses).unwrap()
}

/// A raw wrapper name documents the body its plain spelling does, and that
/// body is a documented one (not the empty response of an unknown type).
#[rstest]
#[case::json("Json<User>", "application/json")]
#[case::form("Form<User>", "application/x-www-form-urlencoded")]
#[case::string("String", "text/plain")]
#[case::bytes("Bytes", "application/octet-stream")]
fn raw_wrapper_return_documents_the_plain_body(#[case] plain: &str, #[case] media: &str) {
    let expected = responses_of(&format!("-> {plain}"));
    let raw = responses_of(&format!("-> r#{plain}"));
    assert!(expected["200"]["content"][media].is_object(), "{expected}");
    assert_eq!(raw, expected, "r#{plain}");
}

/// `fn h() -> r#Json<User>` documents the JSON `User` body, not a bodiless
/// `200` (the shape a `Json` it cannot see would get).
#[test]
fn raw_json_return_is_not_a_bodiless_response() {
    let raw = responses_of("-> r#Json<User>");
    assert!(
        raw["200"]["content"]["application/json"].is_object(),
        "{raw}"
    );
    assert!(raw["200"].get("content").is_some(), "{raw}");
}
