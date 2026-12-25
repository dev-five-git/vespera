//! End-to-end OpenAPI accuracy tests: renamed schemas, typed responses,
//! recursive generics, and route-level doc/deprecation metadata.

use vespera_core::{openapi::OpenApi, schema::SchemaRef};

use super::generate_openapi_doc_with_metadata;
use crate::{
    metadata::{CollectedMetadata, RouteMetadata, StructMetadata},
    route_impl::StoredRouteInfo,
};

mod as_served;

/// A GET route at `path` handled by `fn_name` in `virtual/<fn_name>.rs` (its
/// signature comes from the matching [`stored`] entry).
pub(super) fn route(path: &str, fn_name: &str) -> RouteMetadata {
    RouteMetadata {
        method: "get".to_string(),
        path: path.to_string(),
        function_name: fn_name.to_string(),
        module_path: "routes".to_string(),
        file_path: format!("virtual/{fn_name}.rs"),
        error_status: None,
        typed_responses: None,
        tags: None,
        security: None,
        headers: Vec::new(),
        success_status: None,
        operation_id: None,
        summary: None,
        request_example: None,
        response_example: None,
        deprecated: false,
        mcp: None,
        description: None,
    }
}

pub(super) fn stored(fn_name: &str, sig: &str) -> StoredRouteInfo {
    StoredRouteInfo {
        own_test_only: false,
        macro_call: None,
        fn_name: fn_name.to_string(),
        method: Some("get".to_string()),
        custom_path: None,
        success_status: None,
        error_status: None,
        typed_responses: None,
        tags: None,
        security: None,
        headers: Vec::new(),
        operation_id: None,
        summary: None,
        request_example: None,
        response_example: None,
        deprecated: false,
        mcp: None,
        description: None,
        file_path: None,
        fn_sig_str: sig.to_string(),
        inline_module: None,
    }
}

pub(super) fn schema(name: &str, definition: &str) -> StructMetadata {
    StructMetadata::new(name.to_string(), definition.to_string())
}

/// `schema` registered under a `#[schema(name = ...)]` that differs from the
/// Rust ident, as `#[derive(Schema)]` records it.
pub(super) fn renamed(name: &str, ident: &str, definition: &str) -> StructMetadata {
    StructMetadata {
        explicit_schema_name: true,
        rust_ident: Some(ident.to_string()),
        ..schema(name, definition)
    }
}

pub(super) fn generate(metadata: &CollectedMetadata, storage: &[StoredRouteInfo]) -> OpenApi {
    generate_openapi_doc_with_metadata(None, None, None, None, metadata, None, storage)
}

pub(super) fn pretty(doc: &OpenApi) -> String {
    serde_json::to_string_pretty(doc).unwrap()
}

#[test]
fn renamed_schema_is_referenced_by_its_custom_name() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.push(renamed(
        "UserDto",
        "User",
        r#"#[derive(Schema)] #[schema(name = "UserDto")] pub struct User { pub id: i32 }"#,
    ));
    metadata.structs.push(renamed(
        "KindDto",
        "Kind",
        r#"#[schema(name = "KindDto")] pub enum Kind { A, B }"#,
    ));
    metadata.structs.push(schema(
        "Post",
        "pub struct Post { pub author: User, pub kind: Option<Kind> }",
    ));
    let mut get = route("/users/{id}", "get_user");
    get.typed_responses = Some(vec![
        (404, "User".to_string()),
        (409, "Elsewhere".to_string()),
    ]);
    metadata.routes.push(get);
    let storage = [stored(
        "get_user",
        "async fn get_user(Json(post): Json<Post>) -> Json<User>",
    )];

    let doc = generate(&metadata, &storage);

    insta::assert_snapshot!("accuracy_renamed_schema_refs", pretty(&doc));
}

#[test]
fn renamed_schema_alias_never_shadows_a_real_schema() {
    let mut metadata = CollectedMetadata::new();
    metadata
        .structs
        .push(schema("User", "pub struct User { pub real: bool }"));
    metadata.structs.push(renamed(
        "UserDto",
        "User",
        r#"#[schema(name = "UserDto")] pub struct User { pub id: i32 }"#,
    ));
    metadata.routes.push(route("/user", "user"));
    let doc = generate(
        &metadata,
        &[stored("user", "async fn user() -> Json<User>")],
    );

    let content = doc.paths["/user"].get.as_ref().unwrap().responses["200"]
        .content
        .as_ref()
        .unwrap();
    let Some(SchemaRef::Ref(reference)) = &content["application/json"].schema else {
        panic!("expected a $ref");
    };
    assert_eq!(reference.ref_path, "#/components/schemas/User");
}

/// A recursive generic becomes the named component `Tree_i32` (referenced
/// from inside itself); a non-recursive generic stays inline.
#[test]
fn recursive_generic_instantiation_becomes_a_component() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.push(schema(
        "Tree",
        "pub struct Tree<T> { pub value: T, pub children: Vec<Tree<T>> }",
    ));
    metadata.structs.push(schema(
        "Page",
        "pub struct Page<T> { pub items: Vec<T>, pub total: u64 }",
    ));
    metadata.routes.push(route("/tree", "tree"));
    metadata.routes.push(route("/page", "page"));
    let storage = [
        stored("tree", "async fn tree() -> Json<Tree<i32>>"),
        stored("page", "async fn page() -> Json<Page<Tree<i32>>>"),
    ];

    let doc = generate(&metadata, &storage);

    insta::assert_snapshot!("accuracy_recursive_generic_component", pretty(&doc));
}

/// A generic internally tagged enum is only instantiated by the paths (an
/// inline response schema, or a materialized recursive component): its
/// non-object newtype variant is the same compile error as a plain enum's.
#[test]
fn internally_tagged_generic_instances_are_checked() {
    let check = |definition: &str, sig: &str| {
        let mut metadata = CollectedMetadata::new();
        metadata.structs.push(schema("Event", definition));
        metadata.routes.push(route("/events", "events"));
        super::try_generate_openapi_doc_with_metadata(
            None,
            None,
            None,
            None,
            &metadata,
            None,
            &[stored("events", sig)],
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
    };
    let inline = check(
        r#"#[serde(tag = "type")] pub enum Event<T> { Ping, Data(T) }"#,
        "async fn events() -> Json<Event<String>>",
    );
    let error = inline.expect_err("inline instance is checked");
    assert!(error.starts_with("`GET /events`: "), "{error}");
    let recursive = check(
        r#"#[serde(tag = "type")] pub enum Event<T> { Ping, Data(T), Next(Box<Event<T>>) }"#,
        "async fn events() -> Json<Event<i32>>",
    );
    assert!(
        recursive
            .expect_err("component instance is checked")
            .contains("integer")
    );
    // An object payload is fine.
    assert_eq!(
        check(
            r#"#[serde(tag = "type")] pub enum Event<T> { Ping, Data(T) }"#,
            "async fn events() -> Json<Event<std::collections::HashMap<String, i32>>>",
        ),
        Ok(())
    );
}

pub(super) fn post(path: &str, fn_name: &str) -> RouteMetadata {
    RouteMetadata {
        method: "post".to_string(),
        ..route(path, fn_name)
    }
}

pub(super) fn stored_post(fn_name: &str, sig: &str) -> StoredRouteInfo {
    StoredRouteInfo {
        own_test_only: false,
        method: Some("post".to_string()),
        ..stored(fn_name, sig)
    }
}

/// Request bodies reference `{Name}Input` when serde reads a different shape
/// than it writes; responses keep `{Name}`. Identical views emit nothing.
#[test]
fn request_views_get_input_components() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.push(schema(
        "Settings",
        r#"pub struct Settings {
            #[serde(default)] pub theme: String,
            #[serde(skip_deserializing)] pub updated_at: String,
            #[serde(skip_serializing)] pub secret: String,
            #[serde(rename(serialize = "displayName", deserialize = "display_name"))] pub name: String,
            pub plain: bool,
        }"#,
    ));
    metadata.structs.push(schema(
        "Profile",
        "pub struct Profile { pub settings: Settings, pub tags: Vec<String> }",
    ));
    metadata
        .structs
        .push(schema("Page", "pub struct Page<T> { pub items: Vec<T> }"));
    metadata.structs.push(renamed(
        "AccountDto",
        "Account",
        r#"#[schema(name = "AccountDto")] #[serde(default)] pub struct Account { pub id: u32 }"#,
    ));
    // A real type already owns `AccountDtoInput`.
    metadata.structs.push(schema(
        "AccountDtoInput",
        "pub struct AccountDtoInput { pub x: u8 }",
    ));
    metadata
        .structs
        .push(schema("Plain", "pub struct Plain { pub x: u8 }"));
    for (path, name) in [
        ("/profile", "save"),
        ("/page", "page"),
        ("/account", "account"),
    ] {
        metadata.routes.push(post(path, name));
    }
    metadata.routes.push(route("/plain", "plain"));
    let storage = [
        stored_post(
            "save",
            "async fn save(Json(p): Json<Profile>) -> Json<Profile>",
        ),
        stored_post(
            "page",
            "async fn page(Form(p): Form<Page<Settings>>) -> Json<Page<Settings>>",
        ),
        stored_post(
            "account",
            "async fn account(Json(a): Json<Account>) -> Json<Account>",
        ),
        stored(
            "plain",
            "async fn plain(Json(p): Json<Plain>) -> Json<Plain>",
        ),
    ];

    let doc = generate(&metadata, &storage);

    insta::assert_snapshot!("accuracy_request_view_inputs", pretty(&doc));
}

#[test]
fn input_names_skip_unparsable_definitions() {
    let mut metadata = CollectedMetadata::new();
    metadata
        .structs
        .push(schema("Broken", "pub struct Broken { serde"));
    metadata
        .structs
        .push(schema("A", "pub struct A { #[serde(default)] pub x: u8 }"));
    let known = std::collections::HashSet::from(["A", "Broken"]);
    let names = super::component_schemas::input_names(&metadata, &known, &[], &[true, true]);
    assert_eq!(names.get("A").map(String::as_str), Some("AInput"));
    assert_eq!(names.len(), 1);
}

/// Inputs no request body reaches emit no `Input` component (`Out`). A
/// field-level `default` makes the request view differ: serde always writes
/// the field, so the response keeps it required while the request view does
/// not (and `Holder` follows transitively). `Holder` / `Opt` are only read
/// (no response returns them), so their request views keep the plain names
/// instead of an orphan response view plus `HolderInput` / `OptInput`.
#[test]
fn identical_or_unused_request_views_emit_nothing() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.push(schema(
        "Opt",
        "pub struct Opt { #[serde(default)] pub x: u8 }",
    ));
    metadata.structs.push(schema(
        "Holder",
        "pub struct Holder { pub opt: Opt, pub same: Same }",
    ));
    // `default` on a field serde may omit: optional in both views, so the
    // built `SameInput` equals `Same` and is dropped.
    metadata.structs.push(schema(
        "Same",
        r#"pub struct Same { #[serde(default, skip_serializing_if = "is_zero")] pub x: u8 }"#,
    ));
    metadata.structs.push(schema(
        "Out",
        "pub struct Out { #[serde(skip_deserializing)] pub id: u8 }",
    ));
    metadata.routes.push(post("/holder", "holder"));
    let storage = [stored_post(
        "holder",
        "async fn holder(Json(h): Json<Holder>) -> Json<Out>",
    )];

    let doc = generate(&metadata, &storage);

    let names: Vec<&String> = doc
        .components
        .as_ref()
        .and_then(|c| c.schemas.as_ref())
        .unwrap()
        .keys()
        .collect();
    assert_eq!(names, ["Holder", "Opt", "Out", "Same"]);
    let json = serde_json::to_value(&doc).unwrap();
    assert_eq!(
        json["paths"]["/holder"]["post"]["requestBody"]["content"]["application/json"]["schema"],
        serde_json::json!({"$ref": "#/components/schemas/Holder"})
    );
    // `Opt` is the request view: the defaulted field is optional.
    assert_eq!(
        json["components"]["schemas"]["Opt"]["required"],
        serde_json::Value::Null
    );
}

/// An enum whose request view differs (here a deserialize-only variant name)
/// gets an `{Name}Input` component, and the request body references it
/// through the containing struct's input view.
#[test]
fn enums_get_input_components() {
    let mut metadata = CollectedMetadata::new();
    metadata.structs.push(schema(
        "Mode",
        r#"pub enum Mode { #[serde(rename(deserialize = "on"))] On, Off }"#,
    ));
    metadata
        .structs
        .push(schema("Toggle", "pub struct Toggle { pub mode: Mode }"));
    metadata.routes.push(post("/toggle", "toggle"));
    let storage = [stored_post(
        "toggle",
        "async fn toggle(Json(t): Json<Toggle>) -> Json<Toggle>",
    )];

    let doc = generate(&metadata, &storage);

    insta::assert_snapshot!("accuracy_enum_input_components", pretty(&doc));
}
