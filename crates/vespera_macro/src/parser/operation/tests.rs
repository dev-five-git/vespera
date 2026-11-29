//! Unit tests for the function-to-`Operation` parser in `super`.
//!
//! Split out of `operation.rs` so that file stays within the repo's
//! 1000-line source cap. The module path `parser::operation::tests` is
//! unchanged, so insta snapshot names are unaffected.

use std::collections::HashMap;

use rstest::rstest;
use vespera_core::schema::{SchemaRef, SchemaType};

use super::*;

fn param_schema_type(param: &Parameter) -> Option<SchemaType> {
    match param.schema.as_ref()? {
        SchemaRef::Inline(schema) => schema.schema_type,
        SchemaRef::Ref(_) => None,
    }
}

fn build(sig_src: &str, path: &str, error_status: Option<&[u16]>) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        path,
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            error_status,
            ..OperationRouteConfig::default()
        },
    )
}

fn build_with_typed_responses(
    sig_src: &str,
    error_status: Option<&[u16]>,
    typed_responses: &[(u16, String)],
) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        "/items/{id}",
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            error_status,
            typed_responses: Some(typed_responses),
            ..OperationRouteConfig::default()
        },
    )
}

#[derive(Clone, Debug)]
struct ExpectedParam {
    name: &'static str,
    schema: Option<SchemaType>,
}

#[derive(Clone, Debug)]
struct ExpectedBody {
    content_type: &'static str,
    schema: Option<SchemaType>,
}

#[derive(Clone, Debug)]
struct ExpectedResp {
    status: &'static str,
    schema: Option<SchemaType>,
}

fn assert_body(op: &Operation, expected: Option<&ExpectedBody>) {
    match expected {
        None => assert!(op.request_body.is_none()),
        Some(exp) => {
            let body = op.request_body.as_ref().expect("request body expected");
            let media = body.content.get(exp.content_type).unwrap_or_else(|| {
                panic!(
                    "expected {}, got {:?}",
                    exp.content_type,
                    body.content.keys()
                )
            });
            if let Some(schema_ty) = &exp.schema {
                match media.schema.as_ref().expect("schema expected") {
                    SchemaRef::Inline(schema) => {
                        assert_eq!(schema.schema_type, Some(*schema_ty));
                    }
                    SchemaRef::Ref(_) => panic!("expected inline schema"),
                }
            }
        }
    }
}

fn assert_params(op: &Operation, expected: &[ExpectedParam]) {
    match op.parameters.as_ref() {
        None => assert!(expected.is_empty()),
        Some(params) => {
            assert_eq!(params.len(), expected.len());
            for (param, exp) in params.iter().zip(expected) {
                assert_eq!(param.name, exp.name);
                assert_eq!(param_schema_type(param), exp.schema);
            }
        }
    }
}

/// Exactly the `expected` statuses are documented (no stray inferred one).
fn assert_responses(op: &Operation, expected: &[ExpectedResp]) {
    assert_eq!(
        op.responses.keys().collect::<Vec<_>>(),
        expected.iter().map(|exp| exp.status).collect::<Vec<_>>()
    );
    for exp in expected {
        let resp = &op.responses[exp.status];
        // `schema: None` = a description-only response (no body).
        let Some(schema_ty) = &exp.schema else {
            assert!(resp.content.is_none(), "{}: {:?}", exp.status, resp.content);
            continue;
        };
        let media = resp
            .content
            .as_ref()
            .and_then(|c| c.get("application/json"))
            .or_else(|| resp.content.as_ref().and_then(|c| c.get("text/plain")))
            .expect("media type missing");
        match media.schema.as_ref().expect("schema expected") {
            SchemaRef::Inline(schema) => {
                assert_eq!(schema.schema_type, Some(*schema_ty));
            }
            SchemaRef::Ref(_) => panic!("expected inline schema"),
        }
    }
}

fn build_with_tags(sig_src: &str, path: &str, tags: Option<&[String]>) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        path,
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            tags,
            ..OperationRouteConfig::default()
        },
    )
}

fn build_with_security(
    sig_src: &str,
    path: &str,
    security: Option<&[vespera_core::schema::SecurityRequirement]>,
) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        path,
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            security,
            ..OperationRouteConfig::default()
        },
    )
}

fn build_with_operation_metadata(
    sig_src: &str,
    path: &str,
    operation_id: Option<&str>,
    summary: Option<&str>,
    deprecated: bool,
) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        path,
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            operation_id,
            summary,
            deprecated,
            ..OperationRouteConfig::default()
        },
    )
}

#[test]
fn test_build_operation_with_tags() {
    let tags = vec!["users".to_string(), "admin".to_string()];
    let op = build_with_tags("fn test() -> String", "/test", Some(&tags));
    assert_eq!(op.tags, Some(tags));
}

#[test]
fn test_build_operation_without_tags() {
    let op = build_with_tags("fn test() -> String", "/test", None);
    assert_eq!(op.tags, None);
}

#[rstest]
#[case::plain("fn my_handler() -> String", "my_handler")]
#[case::raw_keyword("fn r#match() -> String", "match")]
fn test_build_operation_operation_id(#[case] sig: &str, #[case] expected: &str) {
    let op = build(sig, "/test", None);
    assert_eq!(op.operation_id.as_deref(), Some(expected));
}

#[test]
fn test_build_operation_operation_id_override() {
    let op = build_with_operation_metadata(
        "fn my_handler() -> String",
        "/test",
        Some("getUser"),
        None,
        false,
    );
    assert_eq!(op.operation_id, Some("getUser".to_string()));
}

#[test]
fn test_build_operation_summary_and_deprecated() {
    let op = build_with_operation_metadata(
        "fn my_handler() -> String",
        "/test",
        None,
        Some("Get a user"),
        true,
    );
    assert_eq!(op.summary, Some("Get a user".to_string()));
    assert_eq!(op.deprecated, Some(true));
}

#[rstest]
#[case(
        "fn upload(data: String) -> String",
        "/upload",
        None::<&[u16]>,
        vec![],
        Some(ExpectedBody { content_type: "text/plain", schema: Some(SchemaType::String) }),
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn upload_ref(data: &str) -> String",
        "/upload",
        None::<&[u16]>,
        vec![],
        Some(ExpectedBody { content_type: "text/plain", schema: Some(SchemaType::String) }),
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn get(Path(params): Path<(i32,)>) -> String",
        "/users/{id}/{name}",
        None::<&[u16]>,
        vec![
            ExpectedParam { name: "id", schema: Some(SchemaType::Integer) },
            ExpectedParam { name: "name", schema: Some(SchemaType::String) },
        ],
        None,
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn get() -> String",
        "/items/{item_id}",
        None::<&[u16]>,
        vec![ExpectedParam { name: "item_id", schema: Some(SchemaType::String) }],
        None,
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn get(Path(id): Path<String>) -> String",
        "/shops/{shop_id}/items/{item_id}",
        None::<&[u16]>,
        vec![
            ExpectedParam { name: "shop_id", schema: Some(SchemaType::String) },
            ExpectedParam { name: "item_id", schema: Some(SchemaType::String) },
        ],
        None,
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn create(Json(body): Json<User>) -> Result<String, String>",
        "/create",
        None::<&[u16]>,
        vec![],
        Some(ExpectedBody { content_type: "application/json", schema: None }),
        vec![
            ExpectedResp { status: "200", schema: Some(SchemaType::String) },
            ExpectedResp { status: "400", schema: Some(SchemaType::String) },
        ]
    )]
#[case(
        "fn get(Path(params): Path<(i32,)>) -> String",
        "/users/{id}/{name}/{extra}",
        None::<&[u16]>,
        vec![
            ExpectedParam { name: "id", schema: Some(SchemaType::Integer) },
            ExpectedParam { name: "name", schema: Some(SchemaType::String) },
            ExpectedParam { name: "extra", schema: Some(SchemaType::String) },
        ],
        None,
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn get() -> String",
        "/items/{item_id}/extra/{more}",
        None::<&[u16]>,
        vec![
            ExpectedParam { name: "item_id", schema: Some(SchemaType::String) },
            ExpectedParam { name: "more", schema: Some(SchemaType::String) },
        ],
        None,
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
#[case(
        "fn post(data: String) -> String",
        "/post",
        None::<&[u16]>,
        vec![],
        Some(ExpectedBody { content_type: "text/plain", schema: Some(SchemaType::String) }),
        vec![ExpectedResp { status: "200", schema: Some(SchemaType::String) }]
    )]
// A declared status on a handler without an error body is still documented,
// description only.
#[case(
        "fn no_error_extra() -> String",
        "/plain",
        Some(&[500u16][..]),
        vec![],
        None,
        vec![
            ExpectedResp { status: "200", schema: Some(SchemaType::String) },
            ExpectedResp { status: "500", schema: None },
        ]
    )]
#[case(
        "fn create() -> Result<String, String>",
        "/create",
        Some(&[400u16, 500u16][..]),
        vec![],
        None,
        vec![
            ExpectedResp { status: "200", schema: Some(SchemaType::String) },
            ExpectedResp { status: "400", schema: Some(SchemaType::String) },
            ExpectedResp { status: "500", schema: Some(SchemaType::String) },
        ]
    )]
// Feature 1: declaring `error_status = [401, 402]` makes the explicit error
// set authoritative, so the auto-inferred 400 for `Result<_, E>` is dropped
// (400 is not among the declared codes). The 200 success response is intact.
#[case(
        "fn create() -> Result<String, String>",
        "/create",
        Some(&[401u16, 402u16][..]),
        vec![],
        None,
        vec![
            ExpectedResp { status: "200", schema: Some(SchemaType::String) },
            ExpectedResp { status: "401", schema: Some(SchemaType::String) },
            ExpectedResp { status: "402", schema: Some(SchemaType::String) },
        ]
    )]
fn test_build_operation_cases(
    #[case] sig_src: &str,
    #[case] path: &str,
    #[case] extra_status: Option<&[u16]>,
    #[case] expected_params: Vec<ExpectedParam>,
    #[case] expected_body: Option<ExpectedBody>,
    #[case] expected_resps: Vec<ExpectedResp>,
) {
    let op = build(sig_src, path, extra_status);
    assert_params(&op, &expected_params);
    assert_body(&op, expected_body.as_ref());
    assert_responses(&op, &expected_resps);
}

#[test]
fn typed_responses_use_schema_refs_and_override_error_status() {
    let typed = vec![(404, "NotFoundError".to_string())];
    let op = build_with_typed_responses(
        "fn get() -> Result<String, String>",
        Some(&[404u16, 500u16]),
        &typed,
    );

    let response = op.responses.get("404").expect("404 response");
    let schema = response
        .content
        .as_ref()
        .and_then(|content| content.get("application/json"))
        .and_then(|media| media.schema.as_ref())
        .expect("typed schema");
    match schema {
        SchemaRef::Ref(reference) => {
            assert_eq!(reference.ref_path, "#/components/schemas/NotFoundError");
        }
        SchemaRef::Inline(_) => panic!("typed response must use schema ref"),
    }
    // Replaced, not merged with the inferred `text/plain` error body.
    assert_eq!(
        response
            .content
            .as_ref()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["application/json"]
    );
    assert!(op.responses.contains_key("500"));
}

fn build_with_success_status(
    sig_src: &str,
    success_status: Option<u16>,
    error_status: Option<&[u16]>,
    typed_responses: Option<&[(u16, String)]>,
) -> Operation {
    let sig: syn::Signature = syn::parse_str(sig_src).expect("signature parse failed");
    build_operation_from_function(
        &sig,
        "/items/{id}",
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            error_status,
            typed_responses,
            success_status,
            ..OperationRouteConfig::default()
        },
    )
}

// ======== Feature 1: explicit error declarations suppress the auto-400 ========

#[test]
fn error_status_declaration_suppresses_auto_400() {
    // `Result<_, E>` infers a default 400; declaring `error_status = [500]`
    // makes the explicit error set authoritative, dropping the auto-400.
    let op = build(
        "fn create() -> Result<String, String>",
        "/create",
        Some(&[500u16]),
    );
    assert!(op.responses.contains_key("200"), "200 success is preserved");
    assert!(op.responses.contains_key("500"));
    assert!(
        !op.responses.contains_key("400"),
        "auto-400 must be suppressed when an explicit error set is declared"
    );
}

#[test]
fn typed_responses_declaration_suppresses_auto_400() {
    let typed = vec![(500u16, "ServerError".to_string())];
    let op = build_with_success_status(
        "fn create() -> Result<String, (StatusCode, String)>",
        None,
        None,
        Some(&typed),
    );
    assert!(op.responses.contains_key("200"));
    assert!(op.responses.contains_key("500"));
    assert!(
        !op.responses.contains_key("400"),
        "auto-400 must be suppressed when `responses` is declared"
    );
}

#[test]
fn declared_400_is_kept_via_error_status() {
    // When 400 is itself among the declared codes, it survives.
    let op = build(
        "fn create() -> Result<String, String>",
        "/create",
        Some(&[400u16, 404u16]),
    );
    assert!(
        op.responses.contains_key("400"),
        "declared 400 must be kept"
    );
    assert!(op.responses.contains_key("404"));
}

#[test]
fn declared_400_is_kept_via_typed_responses() {
    let typed = vec![(400u16, "BadRequest".to_string())];
    let op = build_with_success_status(
        "fn create() -> Result<String, String>",
        None,
        None,
        Some(&typed),
    );
    assert!(
        op.responses.contains_key("400"),
        "declared 400 must be kept"
    );
}

#[test]
fn no_declaration_keeps_inferred_400_backward_compatible() {
    // A plain `Result<_, E>` with no annotations keeps the inferred 400.
    let op = build("fn create() -> Result<String, String>", "/create", None);
    assert!(op.responses.contains_key("200"));
    assert!(
        op.responses.contains_key("400"),
        "without explicit declarations the inferred 400 stays (backward compatible)"
    );
}

/// `error_status` codes are documented even when the error type has no body
/// (`StatusCode`) or the handler does not return a `Result` at all — as
/// description-only responses instead of being silently dropped.
#[rstest]
#[case::bodyless_status_code_error("fn get() -> Result<String, StatusCode>")]
#[case::non_result_return("fn get() -> String")]
#[case::unit_return("fn get()")]
fn error_status_without_error_body_is_description_only(#[case] sig: &str) {
    let op = build(sig, "/items", Some(&[404u16, 409u16]));
    for code in ["404", "409"] {
        let resp = op
            .responses
            .get(code)
            .unwrap_or_else(|| panic!("{code} must be documented"));
        assert_eq!(resp.description, "Error response");
        assert!(resp.content.is_none(), "{code} has no body schema");
    }
    assert!(!op.responses.contains_key("400"), "auto-400 suppressed");
    assert!(op.responses.contains_key("200"));
}

// ======== Feature 2: `status = <u16>` re-keys the success response ========

#[test]
fn success_status_rekeys_200_and_preserves_body() {
    let op = build_with_success_status("fn create() -> String", Some(201), None, None);
    assert!(op.responses.contains_key("201"));
    assert!(!op.responses.contains_key("200"), "200 is re-keyed to 201");
    assert!(
        op.responses.get("201").unwrap().content.is_some(),
        "201 keeps the inferred body"
    );
}

#[test]
fn success_status_204_drops_body() {
    let op = build_with_success_status("fn create() -> String", Some(204), None, None);
    let resp = op.responses.get("204").expect("204 response");
    assert!(
        resp.content.is_none(),
        "204 No Content must not carry a response body"
    );
    assert!(!op.responses.contains_key("200"));
}

#[test]
fn success_status_204_with_error_status_yields_only_204_and_404() {
    // Mirrors the example `/error/status-code/{id}`:
    // `status = 204, error_status = [404]` on `Result<StatusCode, (StatusCode, String)>`.
    let op = build_with_success_status(
        "fn del() -> Result<StatusCode, (StatusCode, String)>",
        Some(204),
        Some(&[404u16]),
        None,
    );
    assert!(op.responses.contains_key("204"));
    assert!(op.responses.contains_key("404"));
    assert!(!op.responses.contains_key("200"), "no spurious 200");
    assert!(!op.responses.contains_key("400"), "no spurious 400");
    assert!(op.responses.get("204").unwrap().content.is_none());
}

#[test]
fn success_status_200_is_noop() {
    let op = build_with_success_status("fn create() -> String", Some(200), None, None);
    assert!(op.responses.contains_key("200"));
}

#[test]
fn validated_json_builds_request_body_and_422_response() {
    let op = build(
        "fn create(Validated(Json(req)): Validated<Json<CreateUser>>) -> String",
        "/users",
        None,
    );

    assert_body(
        &op,
        Some(&ExpectedBody {
            content_type: "application/json",
            schema: None,
        }),
    );
    let response = op.responses.get("422").expect("422 response present");
    assert_eq!(response.description, "Validation failed");
    let schema = response
        .content
        .as_ref()
        .and_then(|content| content.get("application/json"))
        .and_then(|media| media.schema.as_ref())
        .expect("422 json schema");
    let SchemaRef::Inline(schema) = schema else {
        panic!("validation response should be inline schema")
    };
    assert_eq!(schema.required, Some(vec!["errors".to_string()]));
    assert!(schema.properties.as_ref().unwrap().contains_key("errors"));
}

#[test]
fn validated_path_uses_inner_path_type() {
    let op = build(
        "fn get(Validated(Path(id)): Validated<Path<i32>>) -> String",
        "/users/{id}",
        None,
    );

    assert_params(
        &op,
        &[ExpectedParam {
            name: "id",
            schema: Some(SchemaType::Integer),
        }],
    );
    assert!(op.responses.contains_key("422"));
}

#[test]
fn duplicate_header_parameters_are_deduplicated_case_insensitively() {
    let sig: syn::Signature =
        syn::parse_str("fn traced(TypedHeader(x_trace_id): TypedHeader<XTraceId>) -> String")
            .expect("signature parse failed");
    let route_headers = vec![HeaderParam {
        name: "x-trace-id".to_string(),
        required: true,
        description: Some("Route-site duplicate".to_string()),
    }];

    let op = build_operation_from_function(
        &sig,
        "/traced",
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            headers: Some(&route_headers),
            ..OperationRouteConfig::default()
        },
    );

    let headers: Vec<_> = op
        .parameters
        .as_ref()
        .expect("parameters present")
        .iter()
        .filter(|parameter| parameter.r#in == ParameterLocation::Header)
        .collect();
    assert_eq!(headers.len(), 1);
    // Custom header type → named after its kebab-cased type (`XTraceId`), not
    // the binding (first occurrence wins over the route-site dup, compared
    // case-insensitively).
    assert_eq!(headers[0].name, "x-trace-id");
    assert_eq!(headers[0].description, None);
}

#[test]
fn typed_response_descriptions_match_status_class() {
    let typed = vec![(200, "OkBody".to_string()), (404, "NotFound".to_string())];
    let op = build_with_typed_responses("fn get() -> String", None, &typed);

    assert_eq!(
        op.responses.get("200").expect("200 response").description,
        "Successful response"
    );
    assert_eq!(
        op.responses.get("404").expect("404 response").description,
        "Error response"
    );
}

/// A module-qualified `responses` type resolves like any type reference: of
/// two same-named renamed types, `b::Foo` is `B`; an unknown qualified type
/// still references its bare name.
#[test]
fn typed_response_resolves_module_qualified_paths() {
    let known: HashSet<&str> = ["Foo", "a::Foo", "b::Foo"].into_iter().collect();
    let definitions: HashMap<&str, &str> = [
        ("Foo", r#"#[schema(name = "A")] struct Foo { a: i32 }"#),
        ("a::Foo", r#"#[schema(name = "A")] struct Foo { a: i32 }"#),
        ("b::Foo", r#"#[schema(name = "B")] struct Foo { b: i32 }"#),
    ]
    .into_iter()
    .collect();
    let typed = vec![
        (404, "b::Foo".to_string()),
        (409, "errors::Gone".to_string()),
        // Not a path: a reference names its referent, so `Gone` (the last
        // segment) is the component it refers to.
        (410, "&errors::Gone".to_string()),
    ];
    let sig: syn::Signature = syn::parse_str("fn get() -> String").unwrap();
    let op = build_operation_from_function(
        &sig,
        "/items",
        &known,
        &definitions,
        OperationRouteConfig {
            typed_responses: Some(&typed),
            ..OperationRouteConfig::default()
        },
    );
    let schema_ref = |status: &str| {
        let content = op.responses[status].content.as_ref().unwrap();
        match content["application/json"].schema.as_ref().unwrap() {
            SchemaRef::Ref(reference) => reference.ref_path.clone(),
            SchemaRef::Inline(schema) => panic!("{status}: inline {schema:?}"),
        }
    };
    assert_eq!(schema_ref("404"), "#/components/schemas/B");
    assert_eq!(schema_ref("409"), "#/components/schemas/Gone");
    assert_eq!(schema_ref("410"), "#/components/schemas/Gone");
}

// ======== Tests for uncovered lines ========

#[test]
fn test_single_path_param_with_single_type() {
    // Test: Path<T> with single type
    // This exercises the branch: path_params.len() == 1 with non-tuple type
    let op = build("fn get(Path(id): Path<i32>) -> String", "/users/{id}", None);

    // Should have exactly 1 path parameter with Integer type
    let params = op.parameters.as_ref().expect("parameters expected");
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].name, "id");
    assert_eq!(param_schema_type(&params[0]), Some(SchemaType::Integer));
}

#[test]
fn test_single_path_param_with_string_type() {
    // Another test for line 55: Path<String> with single path param
    let op = build(
        "fn get(Path(id): Path<String>) -> String",
        "/users/{user_id}",
        None,
    );

    let params = op.parameters.as_ref().expect("parameters expected");
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].name, "user_id");
    assert_eq!(param_schema_type(&params[0]), Some(SchemaType::String));
}

#[test]
fn test_non_path_extractor_with_query() {
    // Test: non-Path extractor handling
    // When input is Query<T>, it should NOT be treated as Path
    let op = build(
        "fn search(Query(params): Query<QueryParams>) -> String",
        "/search",
        None,
    );

    // QueryParams is not in known_schemas/struct_definitions, so it documents
    // no parameter (and `/search` has no segment to type); Query is no body.
    assert!(op.parameters.is_none(), "{:?}", op.parameters);
    assert!(op.request_body.is_none());
}

#[test]
fn test_non_path_extractor_with_state() {
    // Test: State<T> should be ignored
    let op = build(
        "fn handler(State(state): State<AppState>) -> String",
        "/handler",
        None,
    );

    // State is not a path extractor, and State params are typically ignored:
    // `parse_function_parameter` returns `None` for a `State` binding (no path
    // name, not a query, header or path extractor), so nothing is documented.
    assert!(op.parameters.is_none(), "{:?}", op.parameters);
}

#[test]
fn test_string_body() {
    // String arg is handled by parse_request_body via is_string_like()
    let op = build("fn upload(content: String) -> String", "/upload", None);

    let body = op.request_body.as_ref().expect("request body expected");
    assert!(body.content.contains_key("text/plain"));
    let media = body.content.get("text/plain").unwrap();
    match media.schema.as_ref().unwrap() {
        SchemaRef::Inline(schema) => {
            assert_eq!(schema.schema_type, Some(SchemaType::String));
        }
        SchemaRef::Ref(_) => panic!("expected inline schema"),
    }
}

#[test]
fn test_str_ref_body() {
    // &str arg is handled by parse_request_body via is_string_like()
    let op = build("fn upload(content: &str) -> String", "/upload", None);

    let body = op.request_body.as_ref().expect("request body expected");
    assert!(body.content.contains_key("text/plain"));
}

#[test]
fn test_string_ref_body() {
    // &String arg is handled by parse_request_body via is_string_like()
    let op = build("fn upload(content: &String) -> String", "/upload", None);

    let body = op.request_body.as_ref().expect("request body expected");
    assert!(body.content.contains_key("text/plain"));
}

#[test]
fn test_non_string_arg_not_body() {
    // Non-string args don't become request body
    let op = build("fn process(count: i32) -> String", "/process", None);
    assert!(op.request_body.is_none());
}

#[test]
fn test_multiple_path_params_with_single_type() {
    // Test: multiple path params but single type
    let op = build(
        "fn get(Path(id): Path<String>) -> String",
        "/shops/{shop_id}/items/{item_id}",
        None,
    );

    // Both params should use String type
    let params = op.parameters.as_ref().expect("parameters expected");
    assert_eq!(params.len(), 2);
    assert_eq!(param_schema_type(&params[0]), Some(SchemaType::String));
    assert_eq!(param_schema_type(&params[1]), Some(SchemaType::String));
}

#[test]
fn test_reference_to_non_path_type_not_body() {
    // &(tuple) is not string-like, no body created
    let op = build("fn process(data: &(i32, i32)) -> String", "/process", None);
    assert!(op.request_body.is_none());
}

#[test]
fn test_reference_to_slice_not_body() {
    // &[T] is not string-like, no body created
    let op = build("fn process(data: &[u8]) -> String", "/process", None);
    assert!(op.request_body.is_none());
}

#[test]
fn test_tuple_type_not_body() {
    // Tuple type is not string-like, no body created
    let op = build(
        "fn process(data: (i32, String)) -> String",
        "/process",
        None,
    );
    assert!(op.request_body.is_none());
}

#[test]
fn test_array_type_not_body() {
    // Array type is not string-like, no body created
    let op = build("fn process(data: [u8; 4]) -> String", "/process", None);
    assert!(op.request_body.is_none());
}

#[test]
fn test_non_path_extractor_generates_params_and_extends() {
    // Test: non-Path extractor that generates params
    // Query<T> where T is a known struct generates query parameters
    let sig: syn::Signature = syn::parse_str("fn search(Query(params): Query<SearchParams>, TypedHeader(auth): TypedHeader<Authorization>) -> String").unwrap();

    let mut struct_definitions = HashMap::new();
    struct_definitions.insert("SearchParams", "pub struct SearchParams { pub q: String }");

    let op = build_operation_from_function(
        &sig,
        "/search",
        &HashSet::new(),
        &struct_definitions,
        OperationRouteConfig::default(),
    );

    // `Query<SearchParams>` documents its field `q`. `TypedHeader<Authorization>`
    // documents nothing: OpenAPI forbids an `Authorization` header parameter
    // (it belongs to a security scheme).
    let params = op.parameters.expect("query parameters");
    let params: Vec<_> = params.iter().map(|p| (p.name.as_str(), p.r#in)).collect();
    assert_eq!(params, [("q", ParameterLocation::Query)]);
}

#[test]
fn route_security_generates_requirement_objects_and_preserves_empty() {
    let bearer = vec![
        BTreeMap::from([("bearerAuth".to_string(), Vec::new())]),
        BTreeMap::from([("oauth2".to_string(), vec!["read:users".to_string()])]),
    ];
    let op = build_with_security("fn secure() -> String", "/secure", Some(&bearer));
    let requirements = op.security.expect("security present");
    assert_eq!(requirements.len(), 2);
    assert!(requirements[0].contains_key("bearerAuth"));
    assert_eq!(requirements[1]["oauth2"], ["read:users"]);

    let empty = Vec::new();
    let op = build_with_security("fn public() -> String", "/public", Some(&empty));
    assert_eq!(op.security, Some(Vec::new()));
}

#[test]
fn request_example_is_attached_to_request_body_media() {
    let sig: syn::Signature =
        syn::parse_str("fn create(Json(body): Json<CreateUser>) -> String").unwrap();
    let request_example = serde_json::json!({ "name": "Alice" });
    let op = build_operation_from_function(
        &sig,
        "/users",
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            request_example: Some(&request_example),
            ..OperationRouteConfig::default()
        },
    );

    let media = &op.request_body.unwrap().content["application/json"];
    assert_eq!(media.example, Some(request_example));
}

#[test]
fn response_example_is_attached_to_200_media() {
    let sig: syn::Signature = syn::parse_str("fn get() -> Json<User>").unwrap();
    let response_example = serde_json::json!({ "id": 1, "name": "Alice" });
    let op = build_operation_from_function(
        &sig,
        "/users/1",
        &HashSet::new(),
        &HashMap::new(),
        OperationRouteConfig {
            response_example: Some(&response_example),
            ..OperationRouteConfig::default()
        },
    );

    let media = &op.responses["200"].content.as_ref().unwrap()["application/json"];
    assert_eq!(media.example, Some(response_example));
}

/// A path segment is documented once per `(name, in)`: a bare argument named
/// like the segment types the `{type: string}` placeholder instead of adding
/// a second `in: path` entry; a `Path<T>` extractor's entry is authoritative.
#[rstest]
#[case::bare_typed_argument("dedup_bare_typed", "fn get(org: i64) -> String", "/orgs/{org}")]
#[case::bare_custom_extractor(
    "dedup_bare_custom_extractor",
    "fn get(org: OrgCtx) -> String",
    "/orgs/{org}/repos/{repo}"
)]
#[case::path_extractor_wins(
    "dedup_path_extractor_wins",
    "fn get(Path(org): Path<String>, org: i64) -> String",
    "/orgs/{org}"
)]
fn path_parameters_are_deduplicated(#[case] snapshot: &str, #[case] sig: &str, #[case] path: &str) {
    let op = build(sig, path, None);
    let params = op.parameters.unwrap_or_default();
    for (index, param) in params.iter().enumerate() {
        assert!(
            !params[..index]
                .iter()
                .any(|seen| seen.name == param.name && seen.r#in == param.r#in),
            "duplicate parameter `{}`: {params:?}",
            param.name
        );
    }
    insta::assert_debug_snapshot!(
        snapshot,
        params
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.r#in,
                    serde_json::to_string(&p.schema).unwrap(),
                )
            })
            .collect::<Vec<_>>()
    );
}
