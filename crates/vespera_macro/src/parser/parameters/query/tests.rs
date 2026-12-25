//! Unit tests of the `Query<Struct>` parameter collection (sidecar of `query`;
//! `use super::*` semantics).

use std::collections::{HashMap, HashSet};

use syn::Type;
use vespera_core::{
    route::ParameterLocation,
    schema::{SchemaRef, SchemaType},
};

use super::*;
use crate::parser::{
    parameters::parse_function_parameter, schema::request_view::with_request_view,
};

/// `(name, required, style, explode)` of every query parameter.
type ParamShape = (String, Option<bool>, Option<ParameterStyle>, Option<bool>);

fn query_shapes(ty: &str, defs: &[(&'static str, &'static str)]) -> Vec<ParamShape> {
    let struct_definitions: HashMap<&str, &str> = defs.iter().copied().collect();
    let known_schemas: HashSet<&str> = struct_definitions.keys().copied().collect();
    let ty: Type = syn::parse_str(ty).unwrap();
    parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.name, p.required, p.style, p.explode))
        .collect()
}

fn shape(name: &str, required: bool) -> ParamShape {
    (name.to_string(), Some(required), None, None)
}

fn array_shape(name: &str, required: bool) -> ParamShape {
    (
        name.to_string(),
        Some(required),
        Some(ParameterStyle::Form),
        Some(true),
    )
}

#[rstest::rstest]
#[case::skips_non_deserialized_fields(
    "Q",
    vec![(
        "Q",
        r"pub struct Q {
            #[serde(skip)] pub internal: String,
            #[serde(skip_deserializing)] pub computed: i32,
            #[serde(skip_serializing)] pub input_only: i32,
            pub q: String,
        }",
    )],
    vec![shape("input_only", true), shape("q", true)]
)]
#[case::flatten_expands_known_struct(
    "Q",
    vec![
        ("Q", r"pub struct Q { pub q: String, #[serde(flatten)] pub page: Page }"),
        ("Page", r#"#[serde(rename_all = "camelCase")] pub struct Page { pub page_size: u32, pub cursor: Option<String> }"#),
    ],
    vec![shape("q", true), shape("pageSize", true), shape("cursor", false)]
)]
// serde matches an own named field (or its alias) before the flattened
// struct sees the key: the own field's requiredness wins, declared after
// the flatten or not. A skipped own field shadows nothing.
#[case::own_field_shadows_flattened_one(
    "Q",
    vec![
        ("Q", r#"pub struct Q { #[serde(flatten)] pub inner: Page, #[serde(rename = "page")] pub own: Option<u32> }"#),
        ("Page", r"pub struct Page { pub page: u32 }"),
    ],
    vec![shape("page", false)]
)]
#[case::own_alias_shadows_flattened_one(
    "Q",
    vec![
        ("Q", r#"pub struct Q { #[serde(flatten)] pub inner: Page, #[serde(alias = "size")] pub limit: Option<u32> }"#),
        ("Page", r"pub struct Page { pub size: u32 }"),
    ],
    vec![shape("limit", false)]
)]
#[case::skipped_own_field_shadows_nothing(
    "Q",
    vec![
        ("Q", r#"pub struct Q { #[serde(flatten)] pub inner: Page, #[serde(rename = "page", skip_deserializing)] pub own: Option<u32> }"#),
        ("Page", r"pub struct Page { pub page: u32 }"),
    ],
    vec![shape("page", true)]
)]
#[case::flatten_option_makes_fields_optional(
    "Q",
    vec![
        ("Q", r"pub struct Q { #[serde(flatten)] pub page: Option<Page> }"),
        ("Page", r"pub struct Page { pub page: u32 }"),
    ],
    vec![shape("page", false)]
)]
// serde reads through the pointers, to the members of a flattened one too.
#[case::flatten_reads_through_pointers(
    "Box<Q>",
    vec![
        ("Q", r"pub struct Q { #[serde(flatten)] pub page: Box<Page>, #[serde(flatten)] pub sort: Box<Option<Sort>> }"),
        ("Page", r"pub struct Page { pub page: u32 }"),
        ("Sort", r"pub struct Sort { pub by: String }"),
    ],
    vec![shape("page", true), shape("by", false)]
)]
#[case::flatten_reads_as_its_value_type(
    "Q",
    vec![
        ("Q", r"pub struct Q { #[serde(flatten)] #[schema(value_type = Option<Page>)] pub page: Any }"),
        ("Page", r"pub struct Page { pub page: u32 }"),
    ],
    vec![shape("page", false)]
)]
// An absent key is `None` for whatever serde reads as an `Option`: behind a
// pointer, as the field of a transparent struct, as the type another is read
// from. A plain newtype asks for its value first, a custom function for the key.
#[case::absent_is_none_for_what_reads_as_an_option(
    "Q",
    vec![
        ("Q", r#"pub struct Q {
            pub boxed: Box<Option<u32>>, pub shown: Shown, pub read: Read, pub plain: Plain,
            #[serde(deserialize_with = "f")] pub custom: Box<Option<u32>>,
        }"#),
        ("Shown", r"#[serde(transparent)] pub struct Shown { pub text: Option<String> }"),
        ("Read", r#"#[serde(from = "Option<u8>")] pub struct Read { pub value: u8 }"#),
        ("Plain", r"pub struct Plain(Option<String>);"),
    ],
    vec![
        shape("boxed", false), shape("shown", false), shape("read", false),
        shape("plain", true), shape("custom", true),
    ]
)]
#[case::transparent_reads_its_value_type(
    "Q",
    vec![
        ("Q", r"#[serde(transparent)] pub struct Q { #[schema(value_type = Page)] pub page: Any }"),
        ("Page", r"pub struct Page { pub page: u32 }"),
    ],
    vec![shape("page", true)]
)]
#[case::flatten_unknown_type_is_left_out(
    "Q",
    vec![(
        "Q",
        r"pub struct Q { pub q: String, #[serde(flatten)] pub rest: HashMap<String, String> }",
    )],
    vec![shape("q", true)]
)]
#[case::self_flatten_terminates(
    "Q",
    vec![("Q", r"pub struct Q { pub q: String, #[serde(flatten)] pub again: Q }")],
    vec![shape("q", true)]
)]
// serde_urlencoded forwards `deserialize_newtype_struct` to the field.
#[case::newtype_struct_reads_its_field(
    "Q",
    vec![
        ("Q", r"pub struct Q(pub Filter);"),
        ("Filter", r"pub struct Filter { pub q: String, pub page: Option<u32> }"),
    ],
    vec![shape("q", true), shape("page", false)]
)]
// `Wrap<Wrap<Filter>>` flattens another instance of `Wrap`: not a cycle.
// The outer own `tag` shadows the inner instance's `tag` (serde reads the
// key into the outer field), so one `tag` entry remains.
#[case::generic_wrapper_of_its_own_instance(
    "Wrap<Wrap<Filter>>",
    vec![
        ("Wrap", r"pub struct Wrap<T> { #[serde(flatten)] pub inner: T, pub tag: String }"),
        ("Filter", r"pub struct Filter { pub q: String }"),
    ],
    vec![shape("q", true), shape("tag", true)]
)]
#[case::array_fields_use_form_explode(
    "Q",
    vec![(
        "Q",
        r"pub struct Q { pub tags: Vec<String>, pub ids: Option<HashSet<u32>>, pub one: u32 }",
    )],
    vec![array_shape("tags", true), array_shape("ids", false), shape("one", true)]
)]
#[case::container_default_makes_fields_optional(
    "Q",
    vec![("Q", r"#[serde(default)] pub struct Q { pub page: u32, pub q: String }")],
    vec![shape("page", false), shape("q", false)]
)]
#[case::deserialize_side_names(
    "Q",
    vec![(
        "Q",
        r#"#[serde(rename_all(serialize = "camelCase", deserialize = "kebab-case"))]
        pub struct Q {
            pub page_size: u32,
            #[serde(rename(serialize = "out", deserialize = "in"))] pub x: u8,
        }"#,
    )],
    vec![shape("page-size", true), shape("in", true)]
)]
fn query_struct_shapes(
    #[case] ty: &str,
    #[case] defs: Vec<(&'static str, &'static str)>,
    #[case] expected: Vec<ParamShape>,
) {
    assert_eq!(query_shapes(ty, &defs), expected);
}

/// Two same-named structs in one flatten chain are different structs: the
/// recursion guard keys them by their resolved definition, so the inner
/// `crate::a::Foo` is read too (not skipped as a recursion of `b::Foo`).
#[test]
fn same_ident_structs_in_one_flatten_chain_are_both_read() {
    let defs = [
        ("a::Foo", "pub struct Foo { pub a_field: i32 }"),
        ("crate::a::Foo", "pub struct Foo { pub a_field: i32 }"),
        (
            "b::Foo",
            "pub struct Foo { #[serde(flatten)] pub inner: crate::a::Foo, pub b_field: i32 }",
        ),
        ("Q", "pub struct Q { #[serde(flatten)] pub page: b::Foo }"),
    ];
    assert_eq!(
        query_shapes("Q", &defs),
        vec![shape("a_field", true), shape("b_field", true)]
    );
}

/// `G<T>` flattening `G<Vec<T>>` is a new instance every level, never a
/// repeat: it stops at the depth bound instead of expanding forever.
#[test]
fn growing_generic_flatten_stops_at_depth_bound() {
    let defs = [(
        "G",
        "pub struct G<T> { pub own: T, #[serde(flatten)] pub next: G<Vec<T>> }",
    )];
    let params = query_shapes("G<u8>", &defs);
    assert_ne!(params.len(), 0);
    assert!(params.len() <= MAX_FLATTEN_DEPTH);
    assert!(params.iter().all(|param| param.0 == "own"));
}

/// Two growing flatten fields branch at every level: without the node
/// budget the walk visits 2^depth instances. It must stop and return.
#[test]
fn two_growing_flatten_fields_stay_within_the_node_budget() {
    let defs = [(
        "G",
        "pub struct G<T> { pub own: T, #[serde(flatten)] pub a: G<Vec<T>>, #[serde(flatten)] pub b: G<Vec<T>> }",
    )];
    let params = query_shapes("G<u8>", &defs);
    assert_ne!(params.len(), 0);
    assert!(params.len() <= MAX_FLATTEN_NODES);
    assert!(params.iter().all(|param| param.0 == "own"));
}

/// A plain newtype over an enum documents nothing at the top level
/// (its field is not a struct), while the bare enum is documented.
#[test]
fn newtype_over_a_non_struct_documents_nothing() {
    let struct_definitions: HashMap<&str, &str> =
        HashMap::from([("Id", "pub struct Id(pub Status);")]);
    let known_schemas: HashSet<&str> = HashSet::from(["Status"]);
    let newtype: Type = syn::parse_str("Query<Id>").unwrap();
    assert!(parse_query_extractor("id", &newtype, &known_schemas, &struct_definitions).is_none());
    let bare: Type = syn::parse_str("Query<Status>").unwrap();
    let params = parse_query_extractor("status", &bare, &known_schemas, &struct_definitions)
        .expect("the enum is documented");
    assert_eq!(params[0].name, "status");
}

#[test]
fn parse_query_struct_to_parameters_cases() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();

    struct_definitions.insert(
        "QueryParams",
        r#"#[serde(rename_all = "camelCase")]
        pub struct QueryParams {
            pub page: i32,
            #[serde(rename = "per_page")]
            pub limit: Option<i32>,
            pub search: String,
        }"#,
    );

    let ty: Type = syn::parse_str("QueryParams").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query params should parse");
    assert_eq!(params.len(), 3);
    assert_eq!(params[0].name, "page");
    assert_eq!(params[0].r#in, ParameterLocation::Query);
    assert_eq!(params[1].name, "per_page");
    assert_eq!(params[1].r#in, ParameterLocation::Query);
    assert_eq!(params[2].name, "search");
    assert_eq!(params[2].r#in, ParameterLocation::Query);

    struct_definitions.insert("NestedQuery", r"pub struct NestedQuery { pub user: User }");
    struct_definitions.insert("User", r"pub struct User { pub id: i32 }");
    known_schemas.insert("User");

    let ty: Type = syn::parse_str("NestedQuery").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_some());
    let ty: Type = syn::parse_str("i32").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none());
    let ty: Type = syn::parse_str("UnknownStruct").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none());

    struct_definitions.insert("TupleQuery", r"pub struct TupleQuery(i32);");
    let ty: Type = syn::parse_str("TupleQuery").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none());

    struct_definitions.insert("EmptyQuery", r"pub struct EmptyQuery {}");
    let ty: Type = syn::parse_str("EmptyQuery").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none());

    struct_definitions.insert("BrokenQuery", "pub struct BrokenQuery {");
    let ty: Type = syn::parse_str("BrokenQuery").unwrap();
    assert!(parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none());

    struct_definitions.insert(
        "OptionalQuery",
        r"pub struct OptionalQuery { pub required: i32, pub optional: Option<String> }",
    );
    let ty: Type = syn::parse_str("OptionalQuery").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("optional query should parse");
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].required, Some(true));
    assert_eq!(params[1].required, Some(false));
}

#[test]
fn query_single_non_struct_known_type() {
    let mut known_schemas = HashSet::new();
    known_schemas.insert("CustomId");
    let func: syn::ItemFn = syn::parse_str("fn test(id: Query<CustomId>) {}").unwrap();
    let path_params: Vec<String> = vec![];
    let path_param_set: HashSet<&str> = HashSet::new();

    for arg in &func.sig.inputs {
        let result = parse_function_parameter(
            arg,
            &path_params,
            &path_param_set,
            &known_schemas,
            &HashMap::<&str, &str>::new(),
        );
        assert!(result.is_some(), "Expected single Query parameter");
        let params = result.unwrap();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].r#in, ParameterLocation::Query);
    }
}

#[test]
fn parse_query_struct_empty_path_segments() {
    use syn::punctuated::Punctuated;

    let ty = Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: Punctuated::new(),
        },
    });
    assert!(
        parse_query_struct_to_parameters(
            &ty,
            &HashSet::<&str>::new(),
            &HashMap::<&str, &str>::new()
        )
        .is_none()
    );
}

#[test]
fn schema_ref_to_inline_conversion_optional() {
    let mut struct_definitions = HashMap::new();
    struct_definitions.insert(
        "QueryWithOptional",
        r"pub struct QueryWithOptional { pub count: Option<i32> }",
    );

    let ty: Type = syn::parse_str("QueryWithOptional").unwrap();
    let params =
        parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
            .expect("query should parse");
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].required, Some(false));
    match &params[0].schema {
        Some(SchemaRef::Inline(schema)) => assert_eq!(schema.nullable, Some(true)),
        _ => panic!("Expected inline schema with nullable"),
    }
}

#[test]
fn schema_ref_preserved_for_required_field() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();
    struct_definitions.insert(
        "QueryWithRef",
        r"pub struct QueryWithRef { pub item: RefType }",
    );
    known_schemas.insert("RefType");

    let ty: Type = syn::parse_str("QueryWithRef").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query should parse");
    match &params[0].schema {
        Some(SchemaRef::Ref(r)) => assert_eq!(r.ref_path, "#/components/schemas/RefType"),
        _ => panic!("Expected $ref schema for required known type"),
    }
}

#[test]
fn schema_ref_converted_to_inline_with_struct_def() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();
    struct_definitions.insert(
        "QueryWithNested",
        r"pub struct QueryWithNested { pub nested: NestedType }",
    );
    known_schemas.insert("NestedType");
    struct_definitions.insert("NestedType", r"pub struct NestedType { pub value: i32 }");

    let ty: Type = syn::parse_str("QueryWithNested").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query should parse");
    assert!(matches!(params[0].schema, Some(SchemaRef::Inline(_))));
}

#[test]
fn schema_ref_is_preserved_when_nested_definition_is_invalid() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();
    struct_definitions.insert(
        "QueryWithBrokenNested",
        r"pub struct QueryWithBrokenNested { pub nested: BrokenNested }",
    );
    known_schemas.insert("BrokenNested");
    struct_definitions.insert("BrokenNested", "pub struct BrokenNested {");

    let ty: Type = syn::parse_str("QueryWithBrokenNested").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query should parse");
    assert!(matches!(params[0].schema, Some(SchemaRef::Ref(_))));
}

#[test]
fn query_struct_with_enum_field_produces_ref() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();
    struct_definitions.insert(
        "FilterParams",
        r"pub struct FilterParams { pub status: Status, pub page: i32 }",
    );
    known_schemas.insert("Status");
    struct_definitions.insert("Status", r"pub enum Status { Active, Inactive, Pending }");

    let ty: Type = syn::parse_str("FilterParams").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query should parse");
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].name, "status");
    assert_eq!(params[0].r#in, ParameterLocation::Query);
    assert_eq!(params[0].required, Some(true));
    match &params[0].schema {
        Some(SchemaRef::Ref(r)) => assert_eq!(r.ref_path, "#/components/schemas/Status"),
        _ => panic!(
            "Expected $ref for enum query parameter, got: {:?}",
            params[0].schema
        ),
    }
    assert_eq!(params[1].name, "page");
    match &params[1].schema {
        Some(SchemaRef::Inline(s)) => assert_eq!(s.schema_type, Some(SchemaType::Integer)),
        _ => panic!("Expected inline integer schema"),
    }
}

#[test]
fn query_struct_serde_default_field_is_optional() {
    // B4: #[serde(default)] makes a non-Option query field optional in
    // request inputs (it can be omitted; the server fills the default).
    let mut struct_definitions = HashMap::new();
    struct_definitions.insert(
        "Paged",
        r"pub struct Paged {
            #[serde(default)]
            pub page: i32,
            pub q: String,
        }",
    );
    let ty: Type = syn::parse_str("Paged").unwrap();
    let params =
        parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
            .expect("query should parse");
    assert_eq!(params.len(), 2);
    assert_eq!(params[0].name, "page");
    assert_eq!(params[0].required, Some(false)); // default → optional
    assert_eq!(params[1].name, "q");
    assert_eq!(params[1].required, Some(true));
}

#[test]
fn query_struct_with_optional_enum_field() {
    let mut struct_definitions = HashMap::new();
    let mut known_schemas = HashSet::new();
    struct_definitions.insert(
        "FilterParams",
        r"pub struct FilterParams { pub status: Option<Status> }",
    );
    known_schemas.insert("Status");
    struct_definitions.insert("Status", r"pub enum Status { Active, Inactive }");

    let ty: Type = syn::parse_str("FilterParams").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
        .expect("query should parse");
    assert_eq!(params[0].required, Some(false));
    match &params[0].schema {
        Some(SchemaRef::Inline(s)) => {
            assert_eq!(s.ref_path, Some("#/components/schemas/Status".to_string()));
            assert_eq!(s.nullable, Some(true));
        }
        _ => panic!("Expected inline schema with ref_path and nullable for Option<Enum>"),
    }
}

#[test]
fn query_extractor_rejects_missing_or_non_type_generic_and_non_path_struct() {
    let bare: Type = syn::parse_quote!(Query);
    assert!(parse_query_extractor("q", &bare, &HashSet::new(), &HashMap::new()).is_none());
    let lifetime: Type = syn::parse_quote!(Query<'static>);
    assert!(parse_query_extractor("q", &lifetime, &HashSet::new(), &HashMap::new()).is_none());
    let tuple: Type = syn::parse_quote!((String,));
    assert!(parse_query_struct_to_parameters(&tuple, &HashSet::new(), &HashMap::new()).is_none());
}

/// `Query<Struct>` needs no binding name: destructured and `_` patterns
/// document the fields too. `Option<Query<T>>` (not an axum 0.8 extractor:
/// `Query` has no `OptionalFromRequestParts` impl, but it is still read as
/// optional) makes every parameter optional. Field doc comments become
/// parameter descriptions.
#[rstest::rstest]
#[case::destructured(
    "fn h(Query(Pagination { page, per_page }): Query<Pagination>) {}",
    true
)]
#[case::wildcard("fn h(_: Query<Pagination>) {}", true)]
#[case::inner_wildcard("fn h(Query(_): Query<Pagination>) {}", true)]
#[case::optional("fn h(q: Option<Query<Pagination>>) {}", false)]
fn query_struct_patterns(#[case] src: &str, #[case] required: bool) {
    let struct_definitions: HashMap<&str, &str> = HashMap::from([(
        "Pagination",
        "pub struct Pagination {
 /// Page number
 pub page: u32, pub per_page: u32 }",
    )]);
    let func: syn::ItemFn = syn::parse_str(src).unwrap();
    let arg = func.sig.inputs.first().unwrap();
    let params = parse_function_parameter(
        arg,
        &[],
        &HashSet::new(),
        &HashSet::new(),
        &struct_definitions,
    )
    .expect("query parameters");
    let shapes: Vec<(&str, Option<bool>, Option<&str>)> = params
        .iter()
        .map(|p| (p.name.as_str(), p.required, p.description.as_deref()))
        .collect();
    assert_eq!(
        shapes,
        vec![
            ("page", Some(required), Some("Page number")),
            ("per_page", Some(required), None),
        ]
    );
}

#[rstest::rstest]
#[case::optional_map("fn h(q: Option<Query<HashMap<String, String>>>) {}")]
#[case::wildcard_scalar("fn h(_: Query<String>) {}")]
fn query_without_struct_fields_yields_nothing(#[case] src: &str) {
    let func: syn::ItemFn = syn::parse_str(src).unwrap();
    let arg = func.sig.inputs.first().unwrap();
    assert!(
        parse_function_parameter(arg, &[], &HashSet::new(), &HashSet::new(), &HashMap::new())
            .is_none()
    );
}

/// `#[schema(..)]` and `#[garde(..)]` rules a `Validated<Query<T>>`
/// enforces are documented on each query parameter's schema.
#[test]
fn query_struct_parameters_document_validation_rules() {
    let struct_definitions: HashMap<&str, &str> = std::iter::once((
        "Search",
        r"pub struct Search {
            #[schema(min_length = 2)] pub q: String,
            #[garde(range(min = 1, max = 100))] pub limit: Option<u32>,
        }",
    ))
    .collect();
    let ty: Type = syn::parse_str("Search").unwrap();
    let params = parse_query_struct_to_parameters(&ty, &HashSet::new(), &struct_definitions)
        .expect("query parameters");
    insta::assert_snapshot!(
        "query_struct_parameters_validation_rules",
        serde_json::to_string_pretty(&params).unwrap()
    );
}

/// `#[garde(required)]` refuses a query without the key, unless serde may fill
/// it in with a value.
#[test]
fn a_query_parameter_garde_asks_for_is_required() {
    let known = HashSet::from(["Search", "Filter", "Order"]);
    let definitions = HashMap::from([
        (
            "Search",
            r#"struct Search {
                #[garde(required, range(min = 1))] page: Option<u32>,
                #[garde(required)] #[serde(default)] order: Option<Order>,
                #[garde(required)] #[serde(default = "limit")] limit: Option<bool>,
                #[garde(skip)] plain: Option<bool>,
                #[garde(required)] #[serde(flatten)] filter: Option<Filter>,
            }"#,
        ),
        ("Filter", "struct Filter { tag: String }"),
        ("Order", "enum Order { Up, Down }"),
    ]);
    let ty: Type = syn::parse_str("Search").unwrap();
    let parameters = parse_query_struct_to_parameters(&ty, &known, &definitions).unwrap();
    let parameters: Vec<_> = parameters
        .iter()
        .map(|parameter| {
            let schema = serde_json::to_value(&parameter.schema).unwrap();
            (&*parameter.name, parameter.required.unwrap(), schema)
        })
        .collect();
    let page = serde_json::json!({
        "type": "integer", "format": "uint32", "minimum": 1, "maximum": u32::MAX
    });
    let order = serde_json::json!({ "$ref": "#/components/schemas/Order" });
    assert_eq!(
        parameters,
        [
            ("page", true, page),
            ("order", true, order),
            ("limit", false, serde_json::json!({ "type": "boolean" })),
            (
                "plain",
                false,
                serde_json::json!({ "type": ["boolean", "null"] })
            ),
            ("tag", true, serde_json::json!({ "type": "string" })),
        ]
    );
}

#[test]
fn query_struct_fields_honour_value_type_and_custom_deserializers() {
    let struct_definitions = HashMap::from([(
        "Window",
        r#"pub struct Window {
            #[serde(deserialize_with = "parse_unix")]
            #[schema(value_type = i64)]
            pub since: DateTime<Utc>,
            #[serde(deserialize_with = "parse_csv")]
            pub tags: Vec<String>,
        }"#,
    )]);
    let ty: Type = syn::parse_str("Window").unwrap();
    let params =
        parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
            .expect("query should parse");
    let schemas: Vec<String> = params
        .iter()
        .map(|p| serde_json::to_string(&p.schema).unwrap())
        .collect();
    insta::assert_snapshot!("query_wire_override_fields", schemas.join("\n"));
}

/// A flattened `u32` / `Vec<u32>` cannot be read back from a query string
/// (serde's flatten buffers `"10"` as a string), so it is documented as a
/// string, with no array style; a flattened `String` keeps its own schema.
#[test]
fn flattened_non_string_fields_are_documented_as_strings() {
    let ty: Type = syn::parse_str("Q").unwrap();
    let struct_definitions: HashMap<&str, &str> = HashMap::from([
        ("Q", "pub struct Q { #[serde(flatten)] pub page: Page }"),
        (
            "Page",
            "pub struct Page { pub page_size: u32, pub tags: Vec<u32>, pub name: String }",
        ),
    ]);
    let parameters =
        parse_query_struct_to_parameters(&ty, &HashSet::new(), &struct_definitions).unwrap();
    let parameter = |name: &str| {
        parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .unwrap_or_else(|| panic!("no `{name}` parameter"))
    };
    let string = serde_json::json!({ "type": "string" });
    assert_eq!(
        serde_json::to_value(&parameter("page_size").schema).unwrap(),
        string
    );
    assert_eq!(
        serde_json::to_value(&parameter("tags").schema).unwrap(),
        string
    );
    assert_eq!(parameter("tags").style, None);
    assert_eq!(parameter("tags").explode, None);
    assert_eq!(
        serde_json::to_value(&parameter("name").schema).unwrap(),
        string
    );
}

/// A nested field documents its own struct even when another struct carries
/// the component name its `$ref` names (`#[schema(name = "Page")]` on
/// `Pagination`, beside an unrelated `Page`).
#[rstest::rstest]
#[case::plain("pub struct Listing { pub pagination: Pagination }")]
#[case::boxed("pub struct Listing { pub pagination: Box<Pagination> }")]
fn nested_field_inlines_its_own_struct_beside_a_colliding_component_name(#[case] listing: &str) {
    let struct_definitions: HashMap<&str, &str> = HashMap::from([
        ("Listing", listing),
        (
            "Pagination",
            r#"#[schema(name = "Page")] pub struct Pagination { pub page: u32 }"#,
        ),
        ("Page", "pub struct Page { pub title: String }"),
    ]);
    let known_schemas: HashSet<&str> = HashSet::from(["Pagination", "Page"]);
    let ty: Type = syn::parse_str("Listing").unwrap();
    let parameters =
        parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).unwrap();
    let schema = serde_json::to_value(&parameters[0].schema).unwrap();
    assert!(schema.pointer("/properties/page").is_some(), "{schema}");
    assert!(schema.pointer("/properties/title").is_none(), "{schema}");
}

/// Which keys a flattened enum reads depends on its variant: one parameter named
/// after the field holds them, as for a `Query<Enum>` (the properties of an
/// exploded object are keys of the query string). Without it a request made of
/// the documented parameters was always refused. A map has no key to name, and
/// a struct whose keys the own fields shadow adds none.
#[rstest::rstest]
#[case::tagged("sel: Sel", &[("sel", true)])]
#[case::may_be_absent("sel: Box<Option<Sel>>", &[("sel", false)])]
#[case::read_from_another("sel: Read", &[("sel", true)])]
#[case::inside_a_struct("by: By", &[("by", true), ("limit", false)])]
#[case::inside_an_absent_struct("by: Option<By>", &[("by", false), ("limit", false)])]
#[case::a_map("rest: HashMap<String, String>", &[])]
#[case::a_shadowed_struct("own: Shadowed", &[])]
fn a_flattened_enum_is_one_parameter(#[case] member: &str, #[case] expected: &[(&str, bool)]) {
    let query = format!("struct Q {{ q: Option<String>, #[serde(flatten)] {member} }}");
    let definitions = HashMap::from([
        ("Q", query.as_str()),
        (
            "Sel",
            r#"#[serde(tag = "kind")] enum Sel { Id { id: String }, All }"#,
        ),
        ("Read", r#"#[serde(from = "Sel")] struct Read(String);"#),
        (
            "By",
            "struct By { #[serde(flatten)] by: Sel, limit: Option<String> }",
        ),
        ("Shadowed", "struct Shadowed { q: String }"),
    ]);
    let known_schemas: HashSet<&str> = definitions.keys().copied().collect();
    let ty: Type = syn::parse_str("Q").unwrap();
    let parameters =
        parse_query_struct_to_parameters(&ty, &known_schemas, &definitions).unwrap_or_default();
    let found: Vec<(&str, bool)> = parameters
        .iter()
        .skip(1)
        .map(|parameter| (parameter.name.as_str(), parameter.required.unwrap()))
        .collect();
    assert_eq!((parameters[0].name.as_str(), &*found), ("q", expected));
    for parameter in &parameters {
        let of_the_enum = ["sel", "by"].contains(&parameter.name.as_str());
        let schema = serde_json::to_value(&parameter.schema).unwrap();
        assert_eq!(schema["$ref"] == "#/components/schemas/Sel", of_the_enum);
    }
}

/// serde hands the values of a flattened struct over as strings, so a field it
/// reads from one keeps its own schema: an enum of the crate whose values are
/// strings too, whose values the document lost. Any other field is a string.
#[rstest::rstest]
#[case::string("Option<String>", true)]
#[case::string_enum("Sort", true)]
#[case::optional_enum("Option<Sort>", true)]
#[case::boxed_enum("Box<Sort>", true)]
#[case::many("Vec<Sort>", false)]
#[case::number_enum("Level", false)]
#[case::tagged_enum("Tagged", false)]
#[case::number("u32", false)]
#[case::pair("(u8, u8)", false)]
fn a_flattened_field_read_from_a_string_keeps_its_schema(#[case] ty: &str, #[case] kept: bool) {
    let page = format!("struct Page {{ sort: {ty} }}");
    let definitions = HashMap::from([
        ("Q", "struct Q { #[serde(flatten)] page: Page }"),
        ("Page", page.as_str()),
        ("Sort", "enum Sort { Asc, Desc }"),
        (
            "Level",
            r#"#[serde(try_from = "u8")] enum Level { Low, High }"#,
        ),
        ("Tagged", r#"#[serde(tag = "t")] enum Tagged { A, B }"#),
    ]);
    let known_schemas: HashSet<&str> = definitions.keys().copied().collect();
    // In the request view, as `operation.rs` reads the arguments of a handler.
    let schema_of = |root: &str| {
        let ty: Type = syn::parse_str(root).unwrap();
        let parameters = with_request_view(|| {
            parse_query_struct_to_parameters(&ty, &known_schemas, &definitions).unwrap()
        });
        assert_eq!((parameters.len(), parameters[0].name.as_str()), (1, "sort"));
        serde_json::to_value(&parameters[0].schema).unwrap()
    };
    let (own, flattened) = (schema_of("Page"), schema_of("Q"));
    let string = serde_json::json!({ "type": "string" });
    assert_eq!(flattened, if kept { own.clone() } else { string });
    assert_eq!(flattened == own, kept);
}
