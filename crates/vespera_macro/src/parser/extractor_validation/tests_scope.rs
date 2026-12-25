//! Only paths that name the route module's own items are matched against its
//! local types (`serde_json::Value` is not a local `struct Value`), and
//! `Path<T>` / `OptionalQuery<T>` / `WithRejection` / `Cached` extractors are
//! checked like `Json<T>`.

use rstest::rstest;

use super::*;
use crate::metadata::{CollectedMetadata, RouteMetadata};

fn run(src: &str) -> syn::Result<()> {
    run_with_test_only(src, &[])
}

/// `run` with `test_only` `(file_path, function_name)` entries in
/// `CollectedMetadata::test_only_routes`.
fn run_with_test_only(src: &str, test_only: &[(&str, &str)]) -> syn::Result<()> {
    let mut metadata = CollectedMetadata::new();
    metadata.test_only_routes = test_only
        .iter()
        .map(
            |(file_path, function_name)| crate::metadata::TestOnlyRoute {
                file_path: (*file_path).to_string(),
                function_name: (*function_name).to_string(),
                // Legacy entry without a method: matches by name alone.
                method: String::new(),
            },
        )
        .collect();
    metadata.routes.push(handler_route("get"));
    check_with(&metadata, src)
}

/// The `handler` route of `x.rs` with `method`.
fn handler_route(method: &str) -> RouteMetadata {
    RouteMetadata {
        method: method.to_string(),
        path: "/x".to_string(),
        function_name: "handler".to_string(),
        module_path: "routes::x".to_string(),
        file_path: "x.rs".to_string(),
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

/// [`check_extractors`] over `src` as the `x.rs` file of `metadata`.
fn check_with(metadata: &CollectedMetadata, src: &str) -> syn::Result<()> {
    let ast: syn::File = syn::parse_str(src).expect("source parses");
    let file_cache = HashMap::from([("x.rs".to_string(), ast)]);
    check_extractors(metadata, &file_cache)
}

#[rstest]
#[case::foreign_value("pub fn handler(Json(v): Json<serde_json::Value>) {}")]
#[case::foreign_nested("pub fn handler(Json(v): Json<Vec<serde_json::Value>>) {}")]
#[case::other_crate_module("pub fn handler(Json(v): Json<crate::models::Value>) {}")]
#[case::leading_colon("pub fn handler(Json(v): Json<::Value>) {}")]
#[case::qself("pub fn handler(Json(v): Json<<T as Tr>::Value>) {}")]
#[case::foreign_tuple("pub fn handler(Path((a, b)): Path<(serde_json::Value, u32)>) {}")]
fn foreign_paths_are_not_local_types(#[case] handler: &str) {
    let src = format!("pub struct Value {{ pub a: i32 }} {handler}");
    assert!(run(&src).is_ok(), "{handler}");
}

#[rstest]
#[case::bare("pub fn handler(Json(v): Json<Value>) {}", "Json<Value>")]
#[case::self_path("pub fn handler(Json(v): Json<self::Value>) {}", "Json<Value>")]
#[case::crate_path(
    "pub fn handler(Json(v): Json<crate::routes::x::Value>) {}",
    "Json<Value>"
)]
#[case::path_struct("pub fn handler(Path(v): Path<Value>) {}", "Path<Value>")]
#[case::option_path("pub fn handler(v: Option<Path<Value>>) {}", "Path<Value>")]
#[case::optional_query(
    "pub fn handler(OptionalQuery(v): OptionalQuery<Value>) {}",
    "OptionalQuery<Value>"
)]
#[case::with_rejection(
    "pub fn handler(v: WithRejection<Json<Value>, ApiError>) {}",
    "Json<Value>"
)]
#[case::cached("pub fn handler(v: Cached<Query<Value>>) {}", "Query<Value>")]
// Tuples, arrays, slices (and parenthesised types) are inspected too.
#[case::path_tuple("pub fn handler(Path((a, b)): Path<(Value, u32)>) {}", "Path<Value>")]
#[case::array("pub fn handler(Json(v): Json<[Value; 2]>) {}", "Json<Value>")]
#[case::boxed_slice("pub fn handler(Json(v): Json<Box<[Value]>>) {}", "Json<Value>")]
#[case::paren("pub fn handler(Json(v): Json<(Value)>) {}", "Json<Value>")]
fn local_paths_are_flagged(#[case] handler: &str, #[case] expected: &str) {
    let src = format!("pub struct Value {{ pub a: i32 }} {handler}");
    let message = run(&src).expect_err(handler).to_string();
    assert!(message.contains(&format!("`{expected}`")), "{message}");
}

#[test]
fn crate_path_into_another_route_module_is_not_local() {
    let src = "pub struct Value { pub a: i32 } \
               pub fn handler(Json(v): Json<crate::routes::other::Value>) {}";
    assert!(run(src).is_ok());
}

/// A route file collected through the `#[route]` fast path has no AST in
/// the collector's cache: it is parsed (memoized) and checked all the same,
/// next to files the cache does hold; an unreadable path is skipped.
#[test]
fn fast_path_route_files_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("users.rs");
    std::fs::write(
        &file,
        "pub struct Local { pub a: i32 }\n\
         pub fn create(Json(v): Json<Local>) {}\n\
         pub fn list() {}",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let route = |function_name: &str, file_path: &str| RouteMetadata {
        method: "get".to_string(),
        path: "/x".to_string(),
        function_name: function_name.to_string(),
        module_path: "routes::users".to_string(),
        file_path: file_path.to_string(),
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
    };
    let real = file.to_string_lossy().into_owned();
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(route("handler", "x.rs"));
    metadata.routes.push(route("gone", "missing/nowhere.rs"));
    metadata.routes.push(route("list", &real));
    metadata.routes.push(route("create", &real));
    let cached: syn::File = syn::parse_str("pub fn handler() {}").unwrap();
    let file_cache = HashMap::from([("x.rs".to_string(), cached)]);

    let message = validate_schema_backed_extractors_with_cache(&metadata, &file_cache, &[])
        .expect_err("the fast-path file declares a non-`Schema` `Local`")
        .to_string();
    assert!(message.contains("`Json<Local>`"), "{message}");

    // Nothing to parse: the cached ASTs alone are checked.
    metadata.routes.truncate(1);
    assert!(validate_schema_backed_extractors_with_cache(&metadata, &file_cache, &[]).is_ok());
}

/// A `cfg(test)`-only route is mounted but never documented, so its
/// non-`Schema` extractor type is no error (`cargo test` passes where
/// `cargo build` does). A test-only entry for another file or function does
/// not exempt the documented route.
#[rstest]
#[case::documented(&[], false)]
#[case::test_only(&[("x.rs", "handler")], true)]
#[case::other_file(&[("y.rs", "handler")], false)]
#[case::other_fn(&[("x.rs", "other")], false)]
fn test_only_routes_are_not_checked(#[case] test_only: &[(&str, &str)], #[case] ok: bool) {
    let src = "pub struct Probe { pub a: i32 } pub fn handler(Json(p): Json<Probe>) {}";
    assert_eq!(run_with_test_only(src, test_only).is_ok(), ok);
}

/// Two-twin layout: a production `#[route(post)] fn handler` next to a
/// `#[cfg(test)] #[route(get)] fn handler`. The `cfg(test)` twin exempts the
/// POST route only when it is the same method (`documented_view` matches the
/// method too); a non-`Schema` extractor on the POST route must still fail.
#[rstest]
#[case::same_method_twin_exempts("post", true)]
#[case::other_method_twin_does_not("get", false)]
fn test_only_twin_must_match_the_route_method(#[case] twin_method: &str, #[case] ok: bool) {
    let mut metadata = CollectedMetadata::new();
    metadata.test_only_routes = vec![crate::metadata::TestOnlyRoute {
        file_path: "x.rs".to_string(),
        function_name: "handler".to_string(),
        method: twin_method.to_string(),
    }];
    metadata.routes.push(handler_route("post"));
    let src = "pub struct Probe { pub a: i32 } pub fn handler(Json(p): Json<Probe>) {}";
    assert_eq!(check_with(&metadata, src).is_ok(), ok);
}

/// The production twin of a stored `cfg(test)` route is documented from the
/// file (`documented_twins`), not from `routes`. The stored test-only entry
/// matches it by name and method, but the twin is never test-only, so its
/// `Json<T>` must name a `Schema` type (the spec would otherwise lose the body).
#[rstest]
#[case::non_schema("pub struct Local { pub a: i32 }", false)]
#[case::schema("#[derive(Schema)] pub struct Local { pub a: i32 }", true)]
fn documented_production_twin_of_a_test_only_route_is_checked(
    #[case] decl: &str,
    #[case] ok: bool,
) {
    let mut metadata = CollectedMetadata::new();
    metadata.test_only_routes = vec![crate::metadata::TestOnlyRoute {
        file_path: "x.rs".to_string(),
        function_name: "handler".to_string(),
        method: "post".to_string(),
    }];
    metadata.routes.push(handler_route("post"));
    metadata.documented_twins.push(handler_route("post"));
    let src = format!(
        "{decl} \
         #[cfg(test)] #[route(post)] pub fn handler() -> String {{ String::new() }} \
         #[cfg(not(test))] #[route(post)] pub fn handler(Json(l): Json<Local>) -> String {{ String::new() }}"
    );
    assert_eq!(check_with(&metadata, &src).is_ok(), ok, "{src}");
}

/// A documented production twin whose file is not in the collector's cache is
/// parsed here (the shallow-parse map covers `documented_twins` too), so its
/// non-`Schema` `Json<Local>` is flagged.
#[test]
fn documented_twin_route_files_are_parsed_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("create.rs");
    std::fs::write(
        &file,
        "pub struct Local { pub a: i32 }\n\
         #[cfg(test)] #[route(post)] pub async fn create() -> String { String::new() }\n\
         #[cfg(not(test))] #[route(post)] pub async fn create(Json(body): Json<Local>) -> String { String::new() }",
    )
    .unwrap();
    crate::schema_macro::file_cache::bump_epoch();
    let real = file.to_string_lossy().into_owned();
    let mut stored = handler_route("post");
    stored.function_name = "create".to_string();
    stored.module_path = "routes::create".to_string();
    stored.file_path = real.clone();
    let mut metadata = CollectedMetadata::new();
    metadata.test_only_routes = vec![crate::metadata::TestOnlyRoute {
        file_path: real,
        function_name: "create".to_string(),
        method: "post".to_string(),
    }];
    metadata.routes.push(stored.clone());
    metadata.documented_twins.push(stored);

    let message = validate_schema_backed_extractors_with_cache(&metadata, &HashMap::new(), &[])
        .expect_err("the documented twin takes a non-`Schema` `Local`")
        .to_string();
    assert!(message.contains("`Json<Local>`"), "{message}");
}

/// The handler of a route is the same-named fn of its own method that is not
/// test-only, whatever order the twins come in. Here the `cfg(test)` GET twin
/// comes first and takes a non-`Schema` `Query<Fixture>`; the production POST
/// fn takes a `Schema` `Json<Body>` and must be checked against its own
/// signature (the first-match lookup checked the twin and rejected valid code).
#[test]
fn production_twin_is_checked_not_the_cfg_test_twin() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("post"));
    let src = "pub struct Fixture { pub a: i32 } #[derive(Schema)] pub struct Body { pub a: i32 } \
               #[cfg(test)] #[route(get)] pub fn handler(Query(q): Query<Fixture>) {} \
               #[route(post)] pub fn handler(Json(b): Json<Body>) {}";
    assert!(check_with(&metadata, src).is_ok());
}

/// The mirror case: the `cfg(test)` GET twin with a `Schema` extractor comes
/// first, and the production POST fn with a non-`Schema` `Json<Local>` must
/// still be flagged.
#[test]
fn production_twin_non_schema_extractor_is_flagged() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("post"));
    let src = "pub struct Local { pub a: i32 } #[derive(Schema)] pub struct Body { pub a: i32 } \
               #[cfg(test)] #[route(get)] pub fn handler(Json(b): Json<Body>) {} \
               #[route(post)] pub fn handler(Json(l): Json<Local>) {}";
    let message = check_with(&metadata, src)
        .expect_err("POST handler")
        .to_string();
    assert!(message.contains("`Json<Local>`"), "{message}");
}

/// A bare `#[route]` is a GET, `#[vespera::route(..)]` counts too, and a fn
/// routed to another method is not this route's handler. The name-value form
/// (`#[route = "post"]`) is no route, so its fn matches any method (see
/// `is_handler_of`).
#[rstest]
#[case::bare_is_get("#[route] pub fn handler(Json(l): Json<Local>) {}", "get", true)]
#[case::qualified_post(
    "#[vespera::route(post)] pub fn handler(Json(l): Json<Local>) {}",
    "post",
    true
)]
// The route method is `post`, not `get`: a name-value attribute read as
// `#[route(get)]` would be a GET route and miss this POST, so `true` holds
// only when the fn matches any method.
#[case::name_value_is_no_route(
    "#[route = \"put\"] pub fn handler(Json(l): Json<Local>) {}",
    "post",
    true
)]
#[case::other_method_ignored("#[route(put)] pub fn handler(Json(l): Json<Local>) {}", "get", false)]
// A brace-form `headers` entry is not a `Meta`: the method is still read from
// the entries around it (before or after the group).
#[case::brace_headers_before_method(
    "#[route(post, headers = [{ name = \"X-Trace-Id\", required = true }])] pub fn handler(Json(l): Json<Local>) {}",
    "post",
    true
)]
#[case::brace_headers_after_method(
    "#[route(headers = [{ name = \"X-Trace-Id\", required = true }], post)] pub fn handler(Json(l): Json<Local>) {}",
    "post",
    true
)]
#[case::brace_headers_other_method_ignored(
    "#[route(put, headers = [{ name = \"X-Trace-Id\", required = true }])] pub fn handler(Json(l): Json<Local>) {}",
    "post",
    false
)]
fn route_attribute_spellings_pick_the_handler(
    #[case] handler: &str,
    #[case] method: &str,
    #[case] checked: bool,
) {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route(method));
    let src = format!("pub struct Local {{ pub a: i32 }} {handler}");
    assert_eq!(check_with(&metadata, &src).is_err(), checked, "{handler}");
}

/// The stored `function_name` of a raw-identifier handler keeps its `r#`
/// (`route_impl` records `ident.to_string()`), while the parsed signature
/// names it unraw. The handler is still matched, so its non-`Schema`
/// `Json<Local>` is flagged, exactly like the plain `create` control.
#[rstest]
#[case::raw_handler_stored_with_r_hash(
    "r#create",
    "#[route(post)] pub async fn r#create(Json(l): Json<Local>) {}",
    true,
    false
)]
#[case::raw_handler_documented_twin(
    "r#create",
    "#[route(post)] pub async fn r#create(Json(l): Json<Local>) {}",
    true,
    true
)]
#[case::plain_handler_control(
    "create",
    "#[route(post)] pub async fn create(Json(l): Json<Local>) {}",
    true,
    false
)]
#[case::raw_handler_value_extractor_ok(
    "r#create",
    "#[route(post)] pub async fn r#create(Json(l): Json<serde_json::Value>) {}",
    false,
    false
)]
fn raw_identifier_handlers_are_matched_by_their_unraw_name(
    #[case] stored_name: &str,
    #[case] handler: &str,
    #[case] flagged: bool,
    #[case] documented_twin: bool,
) {
    let mut metadata = CollectedMetadata::new();
    let mut route = handler_route("post");
    route.function_name = stored_name.to_string();
    if documented_twin {
        metadata.documented_twins.push(route);
    } else {
        metadata.routes.push(route);
    }
    let src = format!("pub struct Local {{ pub a: i32 }} {handler}");
    assert_eq!(check_with(&metadata, &src).is_err(), flagged, "{handler}");
}

/// Two route files: the handler `x.rs` (`routes::x`) and the sibling `other.rs`
/// (`routes::other`) with `sibling_src`.
fn check_with_sibling(handler_src: &str, sibling_src: &str) -> syn::Result<()> {
    check_with_sibling_at(handler_src, sibling_src, "routes::other", "other.rs")
}

/// `check_with_sibling` with the sibling route file at `module_path` /
/// `file_path` (route metadata stores module segments unraw).
fn check_with_sibling_at(
    handler_src: &str,
    sibling_src: &str,
    module_path: &str,
    file_path: &str,
) -> syn::Result<()> {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("get"));
    let mut sibling = handler_route("get");
    sibling.function_name = "sibling".to_string();
    sibling.module_path = module_path.to_string();
    sibling.file_path = file_path.to_string();
    metadata.routes.push(sibling);
    let file_cache = HashMap::from([
        (
            "x.rs".to_string(),
            syn::parse_str(handler_src).expect("handler parses"),
        ),
        (
            file_path.to_string(),
            syn::parse_str(sibling_src).expect("sibling parses"),
        ),
    ]);
    check_extractors(&metadata, &file_cache)
}

/// A sibling route module named with a raw identifier (`routes::r#type`) is
/// the module its plain segment names: its non-`Schema` struct is flagged
/// however the handler reaches it (imported name, renamed import, inline path,
/// module alias).
#[rstest]
#[case::imported_name(
    "use crate::routes::r#type::Filter; pub fn handler(Query(f): Query<Filter>) {}"
)]
#[case::renamed_import(
    "use crate::routes::r#type::Bar as Baz; pub fn handler(Json(b): Json<Baz>) {}"
)]
#[case::inline_path("pub fn handler(Json(b): Json<crate::routes::r#type::Bar>) {}")]
#[case::module_alias("use crate::routes::r#type; pub fn handler(Json(b): Json<r#type::Bar>) {}")]
fn raw_module_segments_name_the_route_module(#[case] handler: &str) {
    let sibling = "pub struct Filter { pub q: String } pub struct Bar { pub a: i32 }";
    let result = check_with_sibling_at(handler, sibling, "routes::type", "type.rs");
    assert!(result.is_err(), "{handler}");
}

/// A non-`Schema` struct declared with a raw identifier (`pub struct r#match`),
/// or reached through a raw import name, a raw `as` alias or a raw module alias,
/// is flagged like its plain spelling: the declaration, the `use` binding and the
/// handler's type all key the name unraw.
#[rstest]
#[case::raw_struct_imported(
    "use crate::routes::other::r#match; pub fn handler(Json(b): Json<r#match>) {}"
)]
#[case::raw_alias_of_plain_struct(
    "use crate::routes::other::Bar as r#type; pub fn handler(Json(b): Json<r#type>) {}"
)]
#[case::raw_module_alias(
    "use crate::routes::other as r#o; pub fn handler(Query(b): Query<r#o::Bar>) {}"
)]
fn raw_names_are_keyed_like_their_plain_spelling(#[case] handler: &str) {
    let sibling = "pub struct r#match { pub a: i32 } pub struct Bar { pub a: i32 }";
    assert!(check_with_sibling(handler, sibling).is_err(), "{handler}");
}

/// A qualified path (`crate::` / `super::`) into another route file names its
/// type inline, with no `use`: a non-`Schema` struct there is flagged, however
/// the path is nested in the extractor's type.
#[rstest]
#[case::crate_path("pub fn handler(Json(b): Json<crate::routes::other::Bar>) {}")]
#[case::super_path("pub fn handler(Json(b): Json<super::other::Bar>) {}")]
#[case::nested_containers(
    "pub fn handler(Json(b): Json<Vec<Option<crate::routes::other::Bar>>>) {}"
)]
#[case::reference("pub fn handler(Json(b): Json<&crate::routes::other::Bar>) {}")]
#[case::array("pub fn handler(Json(b): Json<[super::other::Bar; 2]>) {}")]
#[case::slice("pub fn handler(Json(b): Json<Box<[super::other::Bar]>>) {}")]
#[case::paren("pub fn handler(Json(b): Json<(super::other::Bar)>) {}")]
#[case::tuple("pub fn handler(Path((a, b)): Path<(u8, crate::routes::other::Bar)>) {}")]
#[case::path_extractor("pub fn handler(Path(b): Path<crate::routes::other::Bar>) {}")]
#[case::optional_extractor("pub fn handler(v: Option<Query<crate::routes::other::Bar>>) {}")]
fn inline_qualified_route_types_are_flagged(#[case] handler: &str) {
    let sibling = "pub struct Bar { pub a: i32 }";
    let message = check_with_sibling(handler, sibling)
        .expect_err(handler)
        .to_string();
    assert!(message.contains("`Bar`"), "{message}");
}

/// Qualified paths that do not name a non-`Schema` type of a route file are
/// left alone: a `Schema` type, another module, an external crate, a leading
/// `::` (an external crate), a `self` path into a child module that is no route
/// file, a `super` chain that lands outside the route folder, and a `super`
/// chain that climbs above the crate root.
#[rstest]
#[case::schema_declared("pub fn handler(Json(b): Json<crate::routes::other::Bar>) {}", true)]
#[case::other_module("pub fn handler(Json(b): Json<crate::models::Bar>) {}", false)]
#[case::external_crate("pub fn handler(Json(b): Json<serde_json::Bar>) {}", false)]
#[case::leading_colon("pub fn handler(Json(b): Json<::routes::other::Bar>) {}", false)]
#[case::self_path_into_a_child_module("pub fn handler(Json(b): Json<self::other::Bar>) {}", false)]
// A type the walk does not descend into (a fn pointer) names no document type.
#[case::fn_pointer_is_not_a_document_type(
    "pub fn handler(Json(b): Json<fn(crate::routes::other::Bar)>) {}",
    false
)]
#[case::super_chain_leaves_routes(
    "pub fn handler(Json(b): Json<super::super::other::Bar>) {}",
    false
)]
#[case::super_chain_above_root(
    "pub fn handler(Json(b): Json<super::super::super::other::Bar>) {}",
    false
)]
fn inline_qualified_paths_outside_non_schema_route_types_are_ok(
    #[case] handler: &str,
    #[case] sibling_derives_schema: bool,
) {
    let sibling = if sibling_derives_schema {
        "#[derive(Schema)] pub struct Bar { pub a: i32 }"
    } else {
        "pub struct Bar { pub a: i32 }"
    };
    assert!(check_with_sibling(handler, sibling).is_ok(), "{handler}");
}

/// A handler's own generic parameter shadows a same-named non-`Schema` struct
/// of its module: `Body` is the generic (no document type), while a `Body` the
/// signature does not declare as a parameter is still the flagged struct.
#[rstest]
#[case::type_param("fn handler<Body: Tr>(Json(b): Json<Body>) {}", true)]
#[case::where_clause("fn handler<Body>(Json(b): Json<Body>) where Body: Tr {}", true)]
#[case::nested_param("fn handler<Body: Tr>(Path(b): Path<Wrap<Body>>) {}", true)]
#[case::const_param("fn handler<const Body: usize>(Path(b): Path<Wrap<Body>>) {}", true)]
#[case::undeclared_name("fn handler<Other: Tr>(Json(b): Json<Body>) {}", false)]
fn generic_parameters_shadow_module_items(#[case] handler: &str, #[case] ok: bool) {
    let src = format!("pub struct Body {{ pub a: i32 }} {handler}");
    assert_eq!(run(&src).is_ok(), ok, "{handler}");
}

/// R49-P0-L2: a `cfg`-gated attribute-less fn with the handler's name is not a
/// route, so it does not stand in for the routed POST handler that comes after
/// it in source order (the first-match lookup checked the legacy `Json<Local>`
/// and reported a false error).
#[test]
fn routed_twin_wins_over_an_attribute_less_same_named_fn() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("post"));
    let src = "pub struct Local { pub a: i32 } #[derive(Schema)] pub struct Body { pub a: i32 } \
               #[cfg(feature = \"legacy\")] pub fn handler(Json(l): Json<Local>) {} \
               #[cfg(not(feature = \"legacy\"))] #[route(post)] pub fn handler(Json(b): Json<Body>) {}";
    assert!(check_with(&metadata, src).is_ok());
}

/// Without a routed twin the attribute-less fn is still the handler, so its
/// non-`Schema` extractor is flagged.
#[test]
fn attribute_less_fn_is_the_handler_without_a_routed_twin() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("post"));
    let src = "pub struct Local { pub a: i32 } pub fn handler(Json(l): Json<Local>) {}";
    let message = check_with(&metadata, src).expect_err("handler").to_string();
    assert!(message.contains("`Json<Local>`"), "{message}");
}

/// A route module imported by name or alias (`use crate::routes::other;`,
/// `use super::other as o;`) names its types through that alias: a
/// non-`Schema` struct there is flagged, a `Schema` one is not.
#[rstest]
#[case::module_import("use crate::routes::other;", "other::Bar", true)]
#[case::module_alias("use super::other as o;", "o::Bar", true)]
#[case::schema_type_through_import("use crate::routes::other;", "other::Schemed", false)]
#[case::not_a_module("use crate::models::other;", "other::Bar", false)]
#[case::grouped_module_rename("use crate::routes::{other as o2};", "o2::Bar", true)]
#[case::glob_then_module("use crate::routes::*; use crate::routes::other;", "other::Bar", true)]
// `{self}` in a group binds the group's module under its own name, and
// `{self as o}` under the rename, the same as the module's path would.
#[case::group_self("use crate::routes::other::{self};", "other::Bar", true)]
#[case::renamed_self("use crate::routes::other::{self as o};", "o::Bar", true)]
#[case::group_self_schema_type("use crate::routes::other::{self};", "other::Schemed", false)]
fn module_alias_paths_are_checked(#[case] import: &str, #[case] ty: &str, #[case] flagged: bool) {
    let handler = format!("{import}\npub fn handler(Json(b): Json<{ty}>) {{}}");
    let sibling = "pub struct Bar { pub a: i32 } \
                   #[derive(Schema)] pub struct Schemed { pub a: i32 }";
    assert_eq!(
        check_with_sibling(&handler, sibling).is_err(),
        flagged,
        "{handler}"
    );
}

/// A `cfg(test)` struct next to a `cfg(not(test))` import of a `Schema` type
/// of the same name: the build that documents the route uses the import, so
/// the handler's `Json<Body>` is not a false error.
#[test]
fn cfg_split_import_of_a_schema_type_is_not_flagged() {
    let handler = "#[cfg(test)] pub struct Body { pub a: i32 }\n\
                   #[cfg(not(test))] pub use crate::routes::other::Body;\n\
                   pub fn handler(Json(b): Json<Body>) {}";
    let sibling = "#[derive(Schema)] pub struct Body { pub a: i32 }";
    assert!(check_with_sibling(handler, sibling).is_ok());
}

/// [`check_extractors`] over the `x.rs` handler `handler_src` plus the route
/// files `siblings` as `(module_path, file_path, source)`.
fn check_with_siblings(handler_src: &str, siblings: &[(&str, &str, &str)]) -> syn::Result<()> {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(handler_route("get"));
    let mut file_cache = HashMap::from([(
        "x.rs".to_string(),
        syn::parse_str(handler_src).expect("handler parses"),
    )]);
    for (index, (module_path, file_path, src)) in siblings.iter().enumerate() {
        let mut sibling = handler_route("get");
        sibling.function_name = format!("sibling{index}");
        sibling.module_path = (*module_path).to_string();
        sibling.file_path = (*file_path).to_string();
        metadata.routes.push(sibling);
        file_cache.insert(
            (*file_path).to_string(),
            syn::parse_str(src).expect("sibling parses"),
        );
    }
    check_extractors(&metadata, &file_cache)
}

/// An import the file binds undecidedly is not flagged: cfg-gated (one side
/// of a `v1`/`v2` pair, or a `cfg(test)` import beside a `Schema` declaration)
/// or bound twice. The ungated imports stay flagged (positive controls).
#[rstest]
#[case::cfg_split_pair_of_imports(
    "#[cfg(feature = \"v1\")] use super::v1::Item;\n\
     #[cfg(not(feature = \"v1\"))] use super::v2::Item;\n\
     pub fn handler(Json(b): Json<Item>) {}",
    false
)]
#[case::cfg_split_module_alias(
    "#[cfg(not(feature = \"v1\"))] use super::v2 as api;\n\
     #[cfg(feature = \"v1\")] use super::v1 as api;\n\
     pub fn handler(Json(b): Json<api::Item>) {}",
    false
)]
#[case::cfg_test_import_beside_schema_declaration(
    "#[cfg(test)] use super::fixtures::Body;\n\
     #[cfg(not(test))] #[derive(Schema)] pub struct Body { pub a: i32 }\n\
     pub fn handler(Json(b): Json<Body>) {}",
    false
)]
#[case::ungated_import_still_flagged(
    "use super::v1::Item;\npub fn handler(Json(b): Json<Item>) {}",
    true
)]
#[case::ungated_module_alias_still_flagged(
    "use super::v1 as api;\npub fn handler(Json(b): Json<api::Item>) {}",
    true
)]
fn cfg_and_duplicate_imports_are_undecided(#[case] handler: &str, #[case] flagged: bool) {
    let siblings = [
        ("routes::v1", "v1.rs", "pub struct Item { pub a: i32 }"),
        (
            "routes::v2",
            "v2.rs",
            "#[derive(Schema)] pub struct Item { pub a: i32 }",
        ),
        (
            "routes::fixtures",
            "fixtures.rs",
            "pub struct Body { pub a: i32 }",
        ),
    ];
    assert_eq!(
        check_with_siblings(handler, &siblings).is_err(),
        flagged,
        "{handler}"
    );
}
