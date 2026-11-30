use std::collections::HashMap;

use rstest::rstest;
use vespera_core::schema::{SchemaRef, SchemaType};

use super::*;

/// The (`Json`-unwrapped) body payload of a response type and whether it
/// sets headers.
fn extract_ok_payload_and_headers(
    ok_ty: &Type,
) -> (
    Option<Type>,
    Option<BTreeMap<String, vespera_core::route::Header>>,
) {
    let known_schemas: HashSet<&str> = HashSet::new();
    let struct_definitions: HashMap<&str, &str> = HashMap::new();
    let shadows = Shadows {
        known_schemas: &known_schemas,
        struct_definitions: &struct_definitions,
    };
    let payload = body_element(ok_ty, shadows).map(|body| unwrap_json(body, shadows).clone());
    (payload, has_header_map(ok_ty, shadows).then(BTreeMap::new))
}

#[derive(Debug)]
struct ExpectedSchema {
    schema_type: SchemaType,
    nullable: bool,
    items_schema_type: Option<SchemaType>,
}

#[derive(Debug)]
struct ExpectedResponse {
    status: &'static str,
    schema: ExpectedSchema,
}

fn parse_return_type_str(return_type_str: &str) -> syn::ReturnType {
    if return_type_str.is_empty() {
        syn::ReturnType::Default
    } else {
        let full_signature = format!("fn test() {return_type_str}");
        syn::parse_str::<syn::Signature>(&full_signature)
            .expect("Failed to parse return type")
            .output
    }
}

fn assert_schema_matches(schema_ref: &SchemaRef, expected: &ExpectedSchema) {
    match schema_ref {
        SchemaRef::Inline(schema) => {
            assert_eq!(schema.schema_type, Some(expected.schema_type));
            assert_eq!(schema.nullable.unwrap_or(false), expected.nullable);
            if let Some(item_ty) = &expected.items_schema_type {
                let items = schema
                    .items
                    .as_ref()
                    .expect("items should be present for array");
                match items {
                    SchemaRef::Inline(item_schema) => {
                        assert_eq!(item_schema.schema_type, Some(*item_ty));
                    }
                    SchemaRef::Ref(_) => panic!("expected inline schema for array items"),
                }
            }
        }
        SchemaRef::Ref(_) => panic!("expected inline schema"),
    }
}

#[rstest]
#[case("", None, None, None)]
#[case(
        "-> String",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        None,
        None
    )]
#[case(
        "-> &str",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        None,
        None
    )]
#[case(
        "-> i32",
        Some(ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None }),
        None,
        None
    )]
#[case(
        "-> bool",
        Some(ExpectedSchema { schema_type: SchemaType::Boolean, nullable: false, items_schema_type: None }),
        None,
        None
    )]
#[case(
        "-> Vec<String>",
        Some(ExpectedSchema { schema_type: SchemaType::Array, nullable: false, items_schema_type: Some(SchemaType::String) }),
        None,
        None
    )]
#[case(
        "-> Option<String>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: true, items_schema_type: None }),
        None,
        None
    )]
#[case(
        "-> Result<String, String>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<i32, String>",
        Some(ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<Json<Vec<String>>, String>",
        Some(ExpectedSchema { schema_type: SchemaType::Array, nullable: false, items_schema_type: Some(SchemaType::String) }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<&str, String>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<String, (StatusCode, String)>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<String, (StatusCode, Json<String>)>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
#[case(
        "-> Result<(HeaderMap<String, String>, Json<i32>), String>",
        Some(ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        Some(true)
    )]
#[case(
        "-> Result<String, (axum::http::StatusCode, Json<i32>)>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None } }),
        None
    )]
// StatusCode as the sole Ok response type → no content (empty body)
#[case(
        "-> Result<StatusCode, (StatusCode, String)>",
        None,
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
// CookieJar in Ok tuple → body is Json<String>, CookieJar filtered out
#[case(
        "-> Result<(CookieJar, Json<String>), (StatusCode, String)>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
// CookieJar + StatusCode in Ok tuple → body is last non-metadata element
#[case(
        "-> Result<(StatusCode, CookieJar, Json<i32>), String>",
        Some(ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None }),
        Some(ExpectedResponse { status: "400", schema: ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None } }),
        None
    )]
// Non-Result: StatusCode alone → no content (covers line 155)
#[case("-> StatusCode", None, None, None)]
// Non-Result: Json<T> wrapper → unwraps to T
#[case(
        "-> Json<String>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        None,
        None
    )]
// Non-Result: Json<i32> wrapper → unwraps to integer
#[case(
        "-> Json<i32>",
        Some(ExpectedSchema { schema_type: SchemaType::Integer, nullable: false, items_schema_type: None }),
        None,
        None
    )]
// Non-Result: f64 → number type
#[case(
        "-> f64",
        Some(ExpectedSchema { schema_type: SchemaType::Number, nullable: false, items_schema_type: None }),
        None,
        None
    )]
// Non-Result: qualified axum::Json<String> → unwraps to String
#[case(
        "-> axum::Json<String>",
        Some(ExpectedSchema { schema_type: SchemaType::String, nullable: false, items_schema_type: None }),
        None,
        None
    )]
fn test_parse_return_type(
    #[case] return_type_str: &str,
    #[case] ok_expectation: Option<ExpectedSchema>,
    #[case] err_expectation: Option<ExpectedResponse>,
    #[case] ok_headers_expected: Option<bool>,
) {
    let known_schemas = HashSet::new();
    let struct_definitions = HashMap::new();
    let return_type = parse_return_type_str(return_type_str);

    let responses = parse_return_type(&return_type, &known_schemas, &struct_definitions);

    // Validate success response
    let ok_response = responses.get("200").expect("200 response should exist");
    assert_eq!(ok_response.description, "Successful response");
    match &ok_expectation {
        None => {
            assert!(ok_response.content.is_none());
        }
        Some(expected_schema) => {
            let content = ok_response
                .content
                .as_ref()
                .expect("ok content should exist");
            let media_type = content.values().next().expect("ok media type should exist");
            let schema_ref = media_type.schema.as_ref().expect("ok schema should exist");
            assert_schema_matches(schema_ref, expected_schema);
        }
    }
    if let Some(expect_headers) = ok_headers_expected {
        assert_eq!(ok_response.headers.is_some(), expect_headers);
    }

    // Validate error response (if any)
    match &err_expectation {
        None => assert_eq!(responses.len(), 1),
        Some(err) => {
            assert_eq!(responses.len(), 2);
            let err_response = responses
                .get(err.status)
                .expect("error response should exist");
            assert_eq!(err_response.description, "Error response");
            let content = err_response
                .content
                .as_ref()
                .expect("error content should exist");
            let media_type = content
                .values()
                .next()
                .expect("error media type should exist");
            let schema_ref = media_type
                .schema
                .as_ref()
                .expect("error schema should exist");
            assert_schema_matches(schema_ref, &err.schema);
        }
    }
}

#[rstest]
#[case("-> String", "200", "text/plain")]
#[case("-> &str", "200", "text/plain")]
#[case("-> Json<String>", "200", "application/json")]
#[case("-> i32", "200", "application/json")]
#[case("-> Result<String, String>", "200", "text/plain")]
#[case("-> Result<String, String>", "400", "text/plain")]
#[case(
    "-> Result<Json<User>, (StatusCode, String)>",
    "200",
    "application/json"
)]
#[case("-> Result<Json<User>, (StatusCode, String)>", "400", "text/plain")]
#[case(
    "-> Result<String, (StatusCode, Json<String>)>",
    "400",
    "application/json"
)]
fn response_content_type_matches_body_kind(
    #[case] return_type_str: &str,
    #[case] status: &str,
    #[case] expected_content_type: &str,
) {
    let return_type = parse_return_type_str(return_type_str);
    let responses = parse_return_type(&return_type, &HashSet::new(), &HashMap::new());
    let content = responses
        .get(status)
        .and_then(|response| response.content.as_ref())
        .unwrap_or_else(|| panic!("{status} content missing for `{return_type_str}`"));
    assert!(
        content.contains_key(expected_content_type),
        "`{return_type_str}` {status}: expected {expected_content_type}, got {:?}",
        content.keys().collect::<Vec<_>>()
    );
}

// ======== Tests for uncovered lines ========

#[test]
fn test_extract_result_types_non_path_non_ref() {
    // Test line 43: type that's neither Path nor Reference returns None
    // Tuple type is neither Path nor Reference
    let ty: syn::Type = syn::parse_str("(i32, String)").unwrap();
    let result = extract_result_types(&ty);
    assert!(result.is_none());

    // Array type
    let ty: syn::Type = syn::parse_str("[i32; 3]").unwrap();
    let result = extract_result_types(&ty);
    assert!(result.is_none());

    // Slice type
    let ty: syn::Type = syn::parse_str("[i32]").unwrap();
    let result = extract_result_types(&ty);
    assert!(result.is_none());
}

#[test]
fn test_extract_result_types_ref_to_non_path() {
    // Test line 43: &(Tuple) - Reference to non-Path type
    // Tests: else branch
    let ty: syn::Type = syn::parse_str("&(i32, String)").unwrap();
    let result = extract_result_types(&ty);
    // The Reference's elem is a Tuple, not a Path, so line 39 condition fails
    // Falls through to line 43
    assert!(result.is_none());
}

#[test]
fn test_extract_result_types_empty_path_segments() {
    // Test line 48: path.segments.is_empty() returns None
    // Create a Type::Path programmatically with empty segments
    use syn::punctuated::Punctuated;

    let type_path = syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: Punctuated::new(), // Empty segments!
        },
    };
    let ty = syn::Type::Path(type_path);

    // Tests: path.segments.is_empty() is true
    let result = extract_result_types(&ty);
    assert!(
        result.is_none(),
        "Empty path segments should return None (line 48)"
    );
}

#[test]
fn test_extract_result_types_empty_path_via_reference() {
    // Test line 48 via reference path: &Type::Path with empty segments
    use syn::punctuated::Punctuated;

    // Create inner Type::Path with empty segments
    let inner_type_path = syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: Punctuated::new(),
        },
    };
    let inner_ty = syn::Type::Path(inner_type_path);

    // Wrap in a reference
    let ty = syn::Type::Reference(syn::TypeReference {
        attrs: Vec::new(),
        and_token: syn::token::And::default(),
        lifetime: None,
        mutability: None,
        elem: Box::new(inner_ty),
    });

    // Tests: reference to path then empty segments
    let result = extract_result_types(&ty);
    assert!(
        result.is_none(),
        "Empty path segments via reference should return None (line 48)"
    );
}

#[test]
fn test_extract_result_types_with_reference() {
    // `&Result<T, E>` is seen through: both halves are extracted.
    let ty: syn::Type = syn::parse_str("&Result<String, i32>").unwrap();
    let (ok_ty, err_ty) = extract_result_types(&ty).expect("a referenced Result is a Result");
    assert_eq!(quote::quote!(#ok_ty).to_string(), "String");
    assert_eq!(quote::quote!(#err_ty).to_string(), "i32");
}

/// `unwrap_json` with no user types in scope.
fn unwrap_plain(ty: &Type) -> &Type {
    let known_schemas: HashSet<&str> = HashSet::new();
    let struct_definitions: HashMap<&str, &str> = HashMap::new();
    unwrap_json(
        ty,
        Shadows {
            known_schemas: &known_schemas,
            struct_definitions: &struct_definitions,
        },
    )
}

#[test]
fn test_unwrap_json_non_json() {
    // Test unwrap_json with non-Json type returns original
    let ty: syn::Type = syn::parse_str("String").unwrap();
    // The very same type, not a rebuilt one.
    assert!(std::ptr::eq(unwrap_plain(&ty), &raw const ty));
}

/// Round 37: a user type named `Json` is the body as written, not its payload;
/// the axum wrapper (also through `vespera::`) still unwraps.
#[test]
fn user_type_named_json_is_not_unwrapped() {
    let known_schemas: HashSet<&str> = HashSet::from(["Json"]);
    let struct_definitions: HashMap<&str, &str> = HashMap::new();
    let shadows = Shadows {
        known_schemas: &known_schemas,
        struct_definitions: &struct_definitions,
    };
    let user: Type = syn::parse_str("Json<Input>").unwrap();
    assert!(std::ptr::eq(unwrap_json(&user, shadows), &raw const user));
    let axum: Type = syn::parse_str("vespera::axum::Json<Input>").unwrap();
    let Type::Path(payload) = unwrap_json(&axum, shadows) else {
        panic!("the payload is a path")
    };
    assert_eq!(payload.path.segments.last().unwrap().ident, "Input");
}

#[test]
fn test_unwrap_json_with_json() {
    // Test unwrap_json with Json<T>
    let ty: syn::Type = syn::parse_str("Json<String>").unwrap();
    let unwrapped = unwrap_plain(&ty);
    // Should unwrap to String
    if let syn::Type::Path(type_path) = unwrapped {
        assert_eq!(
            type_path.path.segments.last().unwrap().ident.to_string(),
            "String"
        );
    } else {
        panic!("Expected Path type");
    }
}

#[test]
fn test_parse_return_type_tuple() {
    // Test parse_return_type with tuple type (exercises line 43 via extract_result_types)
    let known_schemas = HashSet::new();
    let struct_definitions = HashMap::new();
    let return_type = parse_return_type_str("-> (i32, String)");

    let responses = parse_return_type(&return_type, &known_schemas, &struct_definitions);

    // Tuple is not a Result, so it should be treated as regular response
    assert!(responses.contains_key("200"));
    assert_eq!(responses.len(), 1);
}

#[test]
fn test_extract_ok_payload_and_headers_tuple_without_headermap() {
    // Test line 95: tuple without HeaderMap returns None for headers
    let ty: syn::Type = syn::parse_str("(StatusCode, String)").unwrap();
    let (payload, headers) = extract_ok_payload_and_headers(&ty);
    let payload = payload.expect("body payload");

    // Payload should be String (last element unwrapped)
    let syn::Type::Path(type_path) = &payload else {
        panic!("expected path payload")
    };
    assert_eq!(
        type_path.path.segments.last().unwrap().ident.to_string(),
        "String"
    );
    // Headers should be None (no HeaderMap in tuple) - this is line 95
    assert!(headers.is_none());
}

#[test]
fn test_parse_return_type_result_with_ok_tuple_no_headermap() {
    // Test line 95 via full parse_return_type: Result<(StatusCode, Json<T>), E>
    let known_schemas = HashSet::new();
    let struct_definitions = HashMap::new();
    let return_type = parse_return_type_str("-> Result<(StatusCode, Json<String>), String>");

    let responses = parse_return_type(&return_type, &known_schemas, &struct_definitions);

    // Should have 200 and 400 responses
    assert_eq!(responses.keys().collect::<Vec<_>>(), ["200", "400"]);
    let ok_response = responses.get("200").unwrap();
    // Headers should be None
    assert!(ok_response.headers.is_none());
    // The body is the tuple's `Json<String>` element.
    let media = &ok_response.content.as_ref().unwrap()["application/json"];
    let Some(SchemaRef::Inline(schema)) = &media.schema else {
        panic!("expected inline schema")
    };
    assert_eq!(schema.schema_type, Some(SchemaType::String));
}

// ======== CookieJar tuple extraction tests ========

#[test]
fn test_extract_ok_payload_and_headers_cookie_jar_tuple() {
    // (CookieJar, Json<String>) → payload should be String, CookieJar filtered
    let ty: syn::Type = syn::parse_str("(CookieJar, Json<String>)").unwrap();
    let (payload, headers) = extract_ok_payload_and_headers(&ty);
    let payload = payload.expect("body payload");

    if let syn::Type::Path(type_path) = &payload {
        assert_eq!(
            type_path.path.segments.last().unwrap().ident.to_string(),
            "String"
        );
    } else {
        panic!("Expected Path type for payload");
    }
    assert!(headers.is_none());
}

#[test]
fn test_extract_ok_payload_and_headers_cookie_jar_with_status_code() {
    // (StatusCode, CookieJar, Json<i32>) → payload should be i32
    let ty: syn::Type = syn::parse_str("(StatusCode, CookieJar, Json<i32>)").unwrap();
    let (payload, headers) = extract_ok_payload_and_headers(&ty);
    let payload = payload.expect("body payload");

    if let syn::Type::Path(type_path) = &payload {
        assert_eq!(
            type_path.path.segments.last().unwrap().ident.to_string(),
            "i32"
        );
    } else {
        panic!("Expected Path type for payload");
    }
    assert!(headers.is_none());
}

#[test]
fn test_extract_ok_payload_and_headers_all_non_body_types() {
    // (StatusCode, CookieJar) → no body element found → no payload at all
    let ty: syn::Type = syn::parse_str("(StatusCode, CookieJar)").unwrap();
    let (payload, headers) = extract_ok_payload_and_headers(&ty);
    assert!(payload.is_none());
    assert!(headers.is_none());
}

/// Non-`Result` tuple returns document the body element (not the tuple),
/// exactly like the `Result` Ok side does.
#[rstest]
#[case::status_json("-> (StatusCode, Json<String>)", Some(SchemaType::String), false)]
#[case::status_headers_json(
    "-> (StatusCode, HeaderMap, Json<i32>)",
    Some(SchemaType::Integer),
    true
)]
#[case::status_only_tuple("-> (StatusCode, HeaderMap)", None, true)]
#[case::cookie_jar_only("-> (StatusCode, CookieJar)", None, false)]
fn plain_tuple_return_documents_body_element(
    #[case] return_type: &str,
    #[case] expected_type: Option<SchemaType>,
    #[case] has_headers: bool,
) {
    let responses = parse_return_type(
        &parse_return_type_str(return_type),
        &HashSet::new(),
        &HashMap::new(),
    );
    assert_eq!(responses.len(), 1);
    let ok = responses.get("200").expect("200 response");
    assert_eq!(ok.headers.is_some(), has_headers);
    match expected_type {
        None => assert!(ok.content.is_none()),
        Some(expected) => {
            let media = ok
                .content
                .as_ref()
                .and_then(|c| c.get("application/json"))
                .expect("json body");
            match media.schema.as_ref().expect("schema") {
                SchemaRef::Inline(schema) => assert_eq!(schema.schema_type, Some(expected)),
                SchemaRef::Ref(_) => panic!("expected inline schema"),
            }
        }
    }
}

#[test]
fn plain_tuple_return_with_struct_body_references_schema() {
    let known: HashSet<&str> = HashSet::from(["User"]);
    let defs: HashMap<&str, &str> = HashMap::from([("User", "struct User { id: i32 }")]);
    let responses = parse_return_type(
        &parse_return_type_str("-> (StatusCode, Json<User>)"),
        &known,
        &defs,
    );
    let media = responses["200"]
        .content
        .as_ref()
        .and_then(|c| c.get("application/json"))
        .expect("json body");
    match media.schema.as_ref().expect("schema") {
        SchemaRef::Ref(reference) => assert_eq!(reference.ref_path, "#/components/schemas/User"),
        SchemaRef::Inline(schema) => panic!("expected $ref, got {schema:?}"),
    }
}

#[test]
fn test_unwrap_json_qualified_path() {
    // vespera::axum::Json<String> → should unwrap to String via last-segment matching
    let ty: syn::Type = syn::parse_str("vespera::axum::Json<String>").unwrap();
    let unwrapped = unwrap_plain(&ty);
    if let syn::Type::Path(type_path) = unwrapped {
        assert_eq!(
            type_path.path.segments.last().unwrap().ident.to_string(),
            "String"
        );
    } else {
        panic!("Expected Path type");
    }
}

#[test]
fn test_unwrap_json_non_generic_path() {
    // Type with segments but no angle brackets → returns original
    let ty: syn::Type = syn::parse_str("std::string::String").unwrap();
    assert!(std::ptr::eq(unwrap_plain(&ty), &raw const ty));
}

#[test]
fn test_parse_return_type_non_result_status_code() {
    // Direct StatusCode return (not in Result) → 200 with no content
    let known_schemas = HashSet::new();
    let struct_definitions = HashMap::new();
    let return_type = parse_return_type_str("-> StatusCode");

    let responses = parse_return_type(&return_type, &known_schemas, &struct_definitions);

    assert_eq!(responses.len(), 1);
    let ok_response = responses.get("200").unwrap();
    assert!(
        ok_response.content.is_none(),
        "StatusCode return should have no content"
    );
    assert!(ok_response.headers.is_none());
}

#[test]
fn test_is_non_body_type() {
    let known_schemas: HashSet<&str> = HashSet::new();
    let struct_definitions: HashMap<&str, &str> = HashMap::new();
    let shadows = Shadows {
        known_schemas: &known_schemas,
        struct_definitions: &struct_definitions,
    };
    let status: syn::Type = syn::parse_str("StatusCode").unwrap();
    assert!(is_non_body_type(&status, shadows));

    let header_map: syn::Type = syn::parse_str("HeaderMap").unwrap();
    assert!(is_non_body_type(&header_map, shadows));

    let cookie_jar: syn::Type = syn::parse_str("CookieJar").unwrap();
    assert!(is_non_body_type(&cookie_jar, shadows));

    let string: syn::Type = syn::parse_str("String").unwrap();
    assert!(!is_non_body_type(&string, shadows));

    let json: syn::Type = syn::parse_str("Json<String>").unwrap();
    assert!(!is_non_body_type(&json, shadows));
}

#[test]
fn response_helpers_cover_non_string_tuple_and_reference_fallbacks() {
    let tuple: Type = syn::parse_quote!((String,));
    assert!(!is_string_like(&tuple));

    let metadata_only: Type = syn::parse_quote!((StatusCode, HeaderMap));
    let known_schemas: HashSet<&str> = HashSet::new();
    let struct_definitions: HashMap<&str, &str> = HashMap::new();
    let shadows = Shadows {
        known_schemas: &known_schemas,
        struct_definitions: &struct_definitions,
    };
    assert!(body_element(&metadata_only, shadows).is_none());

    let reference_to_tuple: Type = syn::parse_quote!(&(String, i32));
    assert!(result_args(&reference_to_tuple, shadows).is_none());

    let content = content_for_type(
        &syn::parse_quote!(String),
        Some("text/plain"),
        &HashSet::new(),
        &HashMap::new(),
    )
    .expect("string content");
    assert!(content.contains_key("text/plain"));
}

/// `(content-type, schema type, schema format)` of a response's single media
/// entry, or `None` when the response documents no content.
fn media_shape(
    responses: &BTreeMap<String, Response>,
    status: &str,
) -> Option<(String, Option<SchemaType>, Option<String>)> {
    let content = responses
        .get(status)
        .expect("status present")
        .content
        .as_ref()?;
    let (content_type, media) = content.iter().next().expect("one media entry");
    let Some(SchemaRef::Inline(schema)) = &media.schema else {
        panic!("expected inline schema for {content_type}");
    };
    Some((
        content_type.clone(),
        schema.schema_type,
        schema.format.clone(),
    ))
}

#[rstest]
#[case::impl_into_response("-> impl IntoResponse", "200", None)]
#[case::type_erased_response("-> axum::response::Response", "200", None)]
#[case::generic_response("-> Response<Body>", "200", None)]
#[case::redirect("-> Redirect", "3XX", None)]
// A bare `Body` carries no `Content-Type`: description only.
#[case::bare_body("-> Body", "200", None)]
#[case::axum_body("-> axum::body::Body", "200", None)]
#[case::html("-> Html<String>", "200", Some(("text/html", SchemaType::String, None)))]
#[case::html_static("-> Html<&'static str>", "200", Some(("text/html", SchemaType::String, None)))]
#[case::sse("-> Sse<Stream>", "200", Some(("text/event-stream", SchemaType::String, None)))]
#[case::bytes("-> Bytes", "200", Some(("application/octet-stream", SchemaType::String, Some("binary"))))]
#[case::vec_u8("-> Vec<u8>", "200", Some(("application/octet-stream", SchemaType::String, Some("binary"))))]
#[case::slice_u8("-> &'static [u8]", "200", Some(("application/octet-stream", SchemaType::String, Some("binary"))))]
#[case::boxed_u8("-> Box<[u8]>", "200", Some(("application/octet-stream", SchemaType::String, Some("binary"))))]
#[case::json_vec_u8("-> Json<Vec<u8>>", "200", Some(("application/json", SchemaType::Array, None)))]
#[case::vec_i32("-> Vec<i32>", "200", Some(("application/json", SchemaType::Array, None)))]
#[case::box_string("-> Box<String>", "200", Some(("application/json", SchemaType::String, None)))]
#[case::slice_i32("-> &'static [i32]", "200", Some(("application/json", SchemaType::Array, None)))]
#[case::header_array_bytes(
    "-> ([(HeaderName, &'static str); 1], Bytes)",
    "200",
    Some(("application/octet-stream", SchemaType::String, Some("binary")))
)]
#[case::result_impl_ok("-> Result<impl IntoResponse, String>", "200", None)]
#[case::result_impl_err_text("-> Result<impl IntoResponse, String>", "400", Some(("text/plain", SchemaType::String, None)))]
#[case::result_html_err("-> Result<Redirect, Html<String>>", "400", Some(("text/html", SchemaType::String, None)))]
// `()` is an empty body (no content); `Json<()>` still serializes `null`.
#[case::unit_ok("-> Result<(), String>", "200", None)]
#[case::unit_plain("-> ()", "200", None)]
#[case::status_unit("-> (StatusCode, ())", "200", None)]
#[case::json_unit("-> Json<()>", "200", Some(("application/json", SchemaType::Null, None)))]
// axum's one-argument `Result<T>`: opaque `ErrorResponse` error.
#[case::axum_result_ok(
    "-> axum::response::Result<Json<i32>>",
    "200",
    Some(("application/json", SchemaType::Integer, Some("int32")))
)]
#[case::axum_result_err("-> axum::response::Result<Json<i32>>", "400", None)]
#[case::explicit_error_response("-> Result<Json<i32>, ErrorResponse>", "400", None)]
// An unexpanded alias / non-Schema type is description-only, not `{type: object}`.
#[case::unresolved_alias("-> ApiResult<User>", "200", None)]
#[case::unknown_named_type("-> CustomResponse", "200", None)]
#[case::result_lifetime_arg("-> Result<'static, Json<i32>>", "200", Some(("application/json", SchemaType::Integer, Some("int32"))))]
#[case::header_array_in_tuple("-> (StatusCode, [(HeaderName, &'static str); 1])", "200", None)]
#[case::reference_to_non_path("-> &'static (i32, i32)", "200", Some(("application/json", SchemaType::Array, None)))]
// axum's `Form<T>` answers `application/x-www-form-urlencoded` with its payload.
#[case::form_body("-> Form<i32>", "200", Some(("application/x-www-form-urlencoded", SchemaType::Integer, Some("int32"))))]
// A bare `Form` is some other type (a user struct with its own `IntoResponse`),
// not axum's wrapper: description only.
#[case::bare_form_is_unresolved("-> Form", "200", None)]
fn opaque_and_raw_bodies(
    #[case] return_type: &str,
    #[case] status: &str,
    #[case] expected: Option<(&str, SchemaType, Option<&str>)>,
) {
    let responses = parse_return_type(
        &parse_return_type_str(return_type),
        &HashSet::new(),
        &HashMap::new(),
    );
    let expected = expected.map(|(content_type, schema_type, format)| {
        (
            content_type.to_string(),
            Some(schema_type),
            format.map(str::to_string),
        )
    });
    assert_eq!(media_shape(&responses, status), expected);
}

/// A user struct named like an axum wrapper (`Body`, `Redirect`, `NoContent`,
/// and the byte / text / event-stream wrappers `Bytes`, `BytesMut`, `Html`,
/// `Sse`) is that struct: its JSON body is documented under `200`, and it is
/// not taken for the wrapper of the same name (opaque, binary, HTML, SSE).
#[rstest]
#[case::body("-> Body")]
#[case::redirect("-> Redirect")]
#[case::no_content("-> NoContent")]
#[case::bytes("-> Bytes")]
#[case::bytes_mut("-> BytesMut")]
#[case::html("-> Html")]
#[case::sse("-> Sse")]
#[case::result("-> Result<User>")]
fn user_types_named_like_axum_wrappers_are_documented(#[case] return_type: &str) {
    let known_schemas: HashSet<&str> = HashSet::from([
        "Body",
        "Redirect",
        "NoContent",
        "Bytes",
        "BytesMut",
        "Html",
        "Sse",
        "Result",
    ]);
    let struct_definitions: HashMap<&str, &str> = HashMap::from([
        ("Body", "pub struct Body { pub id: u32 }"),
        ("Redirect", "pub struct Redirect { pub to: String }"),
        ("NoContent", "pub struct NoContent { pub n: u8 }"),
        ("Bytes", "pub struct Bytes { pub len: u32 }"),
        ("BytesMut", "pub struct BytesMut { pub len: u32 }"),
        ("Html", "pub struct Html { pub title: String }"),
        ("Sse", "pub struct Sse { pub seq: u64 }"),
        (
            "Result",
            "pub struct Result<T> { pub ok: bool, pub data: T }",
        ),
    ]);
    let responses = parse_return_type(
        &parse_return_type_str(return_type),
        &known_schemas,
        &struct_definitions,
    );
    assert_eq!(responses.keys().collect::<Vec<_>>(), vec!["200"]);
    let content = responses["200"]
        .content
        .as_ref()
        .expect("the struct body is documented");
    assert!(content.contains_key("application/json"));
}

/// A path rooted at an external crate names axum's wrapper even when this crate
/// defines a type of the same name; the bare name stays the user's (above).
#[rstest]
#[case::qualified_redirect("-> axum::response::Redirect", "3XX")]
#[case::vespera_redirect("-> vespera::axum::response::Redirect", "3XX")]
#[case::qualified_no_content("-> axum::response::NoContent", "204")]
#[case::qualified_body("-> axum::body::Body", "200")]
fn qualified_axum_wrappers_are_not_shadowed(#[case] return_type: &str, #[case] status: &str) {
    let known_schemas: HashSet<&str> = HashSet::from(["Body", "Redirect", "NoContent"]);
    let struct_definitions: HashMap<&str, &str> = HashMap::from([
        ("Body", "pub struct Body { pub id: u32 }"),
        ("Redirect", "pub struct Redirect { pub to: String }"),
        ("NoContent", "pub struct NoContent { pub n: u8 }"),
    ]);
    let responses = parse_return_type(
        &parse_return_type_str(return_type),
        &known_schemas,
        &struct_definitions,
    );
    assert_eq!(responses.keys().collect::<Vec<_>>(), vec![status]);
    assert!(
        responses[status].content.is_none(),
        "an axum wrapper is documented by description only"
    );
}

/// A user struct named like an axum response part (`Extension`, which sets
/// headers, cookies or extensions) and implementing `IntoResponse` keeps its
/// body: it is not the metadata-only part of the same name.
#[test]
fn user_type_named_like_a_response_part_keeps_its_body() {
    let known_schemas: HashSet<&str> = HashSet::from(["Extension"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("Extension", "pub struct Extension { pub n: u8 }")]);
    let responses = parse_return_type(
        &parse_return_type_str("-> Extension"),
        &known_schemas,
        &struct_definitions,
    );
    assert_eq!(responses.keys().collect::<Vec<_>>(), vec!["200"]);
    let content = responses["200"]
        .content
        .as_ref()
        .expect("the user struct is the body");
    assert!(content.contains_key("application/json"));
}

#[rstest]
#[case::reference_to_slice("&'static [i32]")]
#[case::tuple("(i32, i32)")]
#[case::plain_path("i32")]
fn result_args_ignores_non_result_types(#[case] ty: &str) {
    let ty: Type = syn::parse_str(ty).unwrap();
    let shadows = Shadows {
        known_schemas: &HashSet::new(),
        struct_definitions: &HashMap::new(),
    };
    assert!(result_args(&ty, shadows).is_none());
}

/// `bytes::Bytes` is raw bytes even when this crate defines a `Bytes` struct;
/// the crate's own `models::Bytes` (a module-scoped key) is the struct.
#[test]
fn module_qualified_bytes_follow_the_module_not_the_ident() {
    let known_schemas: HashSet<&str> = HashSet::from(["Bytes"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("Bytes", "pub struct Bytes { pub len: u32 }")]);
    let external = parse_return_type(
        &parse_return_type_str("-> bytes::Bytes"),
        &known_schemas,
        &struct_definitions,
    );
    assert_eq!(external.keys().collect::<Vec<_>>(), vec!["200"]);
    let content = external["200"].content.as_ref().expect("raw bytes body");
    assert_eq!(
        content.keys().map(String::as_str).collect::<Vec<_>>(),
        ["application/octet-stream"]
    );

    let known_schemas: HashSet<&str> = HashSet::from(["models::Bytes"]);
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("models::Bytes", "pub struct Bytes { pub len: u32 }")]);
    let own = parse_return_type(
        &parse_return_type_str("-> models::Bytes"),
        &known_schemas,
        &struct_definitions,
    );
    let content = own["200"].content.as_ref().expect("the struct body");
    assert!(content.contains_key("application/json"), "{content:?}");
}

/// A body type with no known JSON shape (a bare `Result`, a fn pointer) is
/// documented as any value (`{}`), not `{type: object}`.
#[rstest]
#[case::bare_result("-> Result")]
#[case::json_result_one_argument("-> Json<Result<i32>>")]
#[case::bare_fn("-> fn()")]
fn shapeless_bodies_are_any_value(#[case] return_type: &str) {
    let responses = parse_return_type(
        &parse_return_type_str(return_type),
        &HashSet::new(),
        &HashMap::new(),
    );
    assert_eq!(
        media_shape(&responses, "200"),
        Some(("application/json".to_string(), None, None))
    );
}

/// `Json<Result<A, B>>` is ONE `200` body — serde's externally tagged
/// `{"Ok": A}` / `{"Err": B}` — never a `200` / `400` split.
#[test]
fn json_result_is_one_externally_tagged_body() {
    let responses = parse_return_type(
        &parse_return_type_str("-> Json<Result<i32, String>>"),
        &HashSet::new(),
        &HashMap::new(),
    );
    insta::assert_snapshot!(
        "json_result_one_body",
        serde_json::to_string_pretty(&responses).unwrap()
    );
}
