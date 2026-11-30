//! Raw-identifier spellings of the body extractors (`r#Json<T>`, `r#Form<T>`,
//! `r#Multipart`, `r#Bytes`, `r#String`) document the same request body as
//! their plain spellings (sidecar of `request_body`; `use super::*` semantics
//! preserved).

use std::collections::{HashMap, HashSet};

use rstest::rstest;

use super::*;

/// The documented request body of a handler taking `arg` (`name: Type`),
/// with `User` a crate schema.
fn body_of(arg: &str) -> serde_json::Value {
    let signature: syn::Signature = syn::parse_str(&format!("fn h({arg})")).unwrap();
    let known_schemas: HashSet<&str> = HashSet::from(["User"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("User", "pub struct User { pub id: u32 }")]);
    let body = parse_request_body(
        signature.inputs.first().unwrap(),
        &known_schemas,
        &struct_definitions,
    );
    serde_json::to_value(body).unwrap()
}

/// A raw extractor name documents the body its plain spelling does.
#[rstest]
#[case::json("x: Json<User>", "application/json")]
#[case::form("x: Form<User>", "application/x-www-form-urlencoded")]
#[case::multipart("x: Multipart", "multipart/form-data")]
#[case::bytes("x: Bytes", "application/octet-stream")]
#[case::string("x: String", "text/plain")]
fn raw_extractor_documents_the_plain_request_body(#[case] plain: &str, #[case] media: &str) {
    let raw = plain.replacen(": ", ": r#", 1);
    let expected = body_of(plain);
    assert!(expected["content"][media].is_object(), "{expected}");
    assert_eq!(body_of(&raw), expected, "{raw}");
}
