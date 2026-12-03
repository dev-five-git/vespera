//! Round-40 P1-L1: a crate type reached through a module that only re-exports
//! it is this crate's type (sidecar of `response`; the wrapper name is the
//! external one's).

use std::collections::{HashMap, HashSet};

use rstest::rstest;

use super::*;

fn return_type(text: &str) -> syn::ReturnType {
    syn::parse_str::<syn::Signature>(&format!("fn test() {text}"))
        .expect("signature")
        .output
}

/// `mod api { pub use crate::dto::Response; }`: `api::Response` names the crate's
/// `Response` struct (documented as JSON), while the axum wrapper of the same
/// name, named through its external root, stays opaque.
#[rstest]
#[case::re_exported_crate_type("-> api::Response", Some(vec!["application/json"]))]
#[case::axum_response_stays_opaque("-> axum::response::Response", None)]
fn re_exported_crate_type_documents_its_body(
    #[case] ret: &str,
    #[case] content_types: Option<Vec<&str>>,
) {
    let known_schemas: HashSet<&str> = HashSet::from(["Response"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("Response", "pub struct Response { pub id: u32 }")]);
    let responses = parse_return_type(&return_type(ret), &known_schemas, &struct_definitions);
    let content = responses["200"]
        .content
        .as_ref()
        .map(|content| content.keys().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(content, content_types);
}

/// Round-63 P1-L1: a one-parameter `pub struct Result<T>` of this crate does
/// not shadow the prelude's two-argument `Result<Json<User>, AppError>` in
/// another file: it documents exactly what it documents with no such struct
/// (the `AppError` error side is kept, the 200 body is `User`).
#[test]
fn one_parameter_user_result_does_not_shadow_a_two_argument_result() {
    let ret = return_type("-> Result<Json<User>, AppError>");
    let user = "pub struct User { pub id: u32 }";
    let with_struct = parse_return_type(
        &ret,
        &HashSet::from(["User", "Result"]),
        &HashMap::from([
            ("User", user),
            (
                "Result",
                "pub struct Result<T> { pub ok: bool, pub data: T }",
            ),
        ]),
    );
    let without_struct = parse_return_type(
        &ret,
        &HashSet::from(["User"]),
        &HashMap::from([("User", user)]),
    );
    assert_eq!(
        serde_json::to_value(&with_struct).unwrap(),
        serde_json::to_value(&without_struct).unwrap(),
    );
    let body = &with_struct["200"].content.as_ref().expect("200 body")["application/json"];
    let schema = serde_json::to_value(&body.schema).unwrap();
    assert_eq!(
        schema,
        serde_json::json!({"$ref": "#/components/schemas/User"}),
        "{schema}"
    );
}

/// The shadow still holds for a struct that takes the parameters the path
/// gives: `pub struct Result<T, E>` is the path's own type.
#[test]
fn two_parameter_user_result_still_shadows_the_path() {
    let responses = parse_return_type(
        &return_type("-> Result<User, AppError>"),
        &HashSet::from(["User", "AppError", "Result"]),
        &HashMap::from([
            ("User", "pub struct User { pub id: u32 }"),
            ("AppError", "pub struct AppError { pub msg: String }"),
            (
                "Result",
                "pub struct Result<T, E> { pub ok: T, pub err: E }",
            ),
        ]),
    );
    // Only the path's own struct: no 400 (the std split would add one), and
    // the 200 body is that struct's own object: `ok` takes the `User`
    // argument and `err` takes the path's second argument `AppError`.
    assert_eq!(responses.len(), 1, "{responses:?}");
    let body = &responses["200"].content.as_ref().expect("200 body")["application/json"];
    let schema = serde_json::to_value(&body.schema).unwrap();
    assert_eq!(
        schema,
        serde_json::json!({
            "type": "object",
            "properties": {
                "ok": {"$ref": "#/components/schemas/User"},
                "err": {"$ref": "#/components/schemas/AppError"}
            },
            "required": ["ok", "err"]
        }),
        "{schema}"
    );
}

/// A non-path type (a tuple) names no user type, whatever its arity.
#[test]
fn a_non_path_type_names_no_user_type() {
    let shadows = Shadows {
        known_schemas: &HashSet::new(),
        struct_definitions: &HashMap::new(),
    };
    let ty: Type = syn::parse_quote!((u8, u8));
    assert!(!shadows.names_user_type_taking(&ty, 2));
}
