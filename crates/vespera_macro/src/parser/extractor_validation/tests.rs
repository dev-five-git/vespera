use super::*;
use crate::metadata::{CollectedMetadata, RouteMetadata, StructMetadata};

fn route(function_name: &str, file_path: &str) -> RouteMetadata {
    RouteMetadata {
        method: "get".to_string(),
        path: "/x".to_string(),
        function_name: function_name.to_string(),
        module_path: "routes::x".to_string(),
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
    }
}

fn run(src: &str, fn_name: &str) -> syn::Result<()> {
    run_route(src, route(fn_name, "f.rs"))
}

fn run_route(src: &str, route: RouteMetadata) -> syn::Result<()> {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(route);
    let ast: syn::File = syn::parse_str(src).expect("source parses");
    let mut file_cache = HashMap::new();
    file_cache.insert("f.rs".to_string(), ast);
    check_extractors(&metadata, &file_cache)
}

#[test]
fn local_struct_without_schema_in_query_errors() {
    let src = r"
        pub struct Local { pub a: i32 }
        pub fn handler(Query(q): Query<Local>) -> String { String::new() }
    ";
    let err = run(src, "handler").expect_err("should error");
    let msg = err.to_string();
    assert!(msg.contains("Local"), "got: {msg}");
    assert!(msg.contains("Query<Local>"), "got: {msg}");
    assert!(msg.contains("does not derive `Schema`"), "got: {msg}");
}

#[rstest::rstest]
#[case::get("get", "#[route(get)]")]
#[case::trace("trace", "#[route(trace)]")]
fn non_schema_extractor_is_checked_for_every_route_method(
    #[case] method: &str,
    #[case] attr: &str,
) {
    // `trace` is a `HttpMethod::ALL` method: its handler is found and the
    // non-`Schema` body type is flagged like any other method.
    let src = format!(
        "{attr} pub fn handler(Json(b): Json<Local>) -> String {{ String::new() }}
         pub struct Local {{ pub a: i32 }}"
    );
    let mut route = route("handler", "f.rs");
    route.method = method.to_string();
    let err = run_route(&src, route).expect_err("should error");
    assert!(
        err.to_string().contains("does not derive `Schema`"),
        "got: {err}"
    );
}

#[test]
fn local_struct_with_schema_is_ok() {
    // `Local` derives Schema in its own declaration ⇒ not flagged.
    let src = r"
        #[derive(Schema)] pub struct Local { pub a: i32 }
        pub fn handler(Query(q): Query<Local>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_ok());
}

#[test]
fn external_non_local_type_is_not_flagged() {
    // `External` is not declared as a struct in this file ⇒ skipped.
    let src = r"
        pub fn handler(Query(q): Query<External>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_ok());
}

#[test]
fn validated_json_unwraps_and_flags_inner_local_struct() {
    let src = r"
        pub struct Local { pub a: i32 }
        pub fn handler(Validated(Json(b)): Validated<Json<Local>>) -> String { String::new() }
    ";
    let err = run(src, "handler").expect_err("should error");
    assert!(err.to_string().contains("Json<Local>"), "{err}");
}

#[test]
fn result_and_option_wrapped_extractors_flag_inner_local_struct() {
    for arg in [
        "b: Result<Json<Local>, JsonRejection>",
        "b: std::result::Result<Query<Local>, QueryRejection>",
        "b: Option<Form<Local>>",
        "b: Cached<Validated<Json<Local>>>",
        "b: TypedMultipartWithLimits<Local, 1024, 8>",
    ] {
        let src = format!(
            "pub struct Local {{ pub a: i32 }} pub fn handler({arg}) -> String {{ String::new() }}"
        );
        let err = run(&src, "handler").expect_err(arg);
        assert!(err.to_string().contains("<Local>"), "{arg}: {err}");
    }
}

#[test]
fn nested_container_inner_local_struct_is_flagged() {
    let src = r"
        pub struct Local { pub a: i32 }
        pub fn handler(Json(b): Json<Vec<Local>>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_err());
}

#[test]
fn primitive_query_is_ok() {
    let src = r"
        pub fn handler(Query(q): Query<String>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_ok());
}

#[test]
fn same_file_enum_without_schema_is_flagged() {
    // Same-file enums are documentable too — a non-`Schema` enum in a body
    // extractor is the same footgun as a struct.
    let src = r"
        pub enum Kind { A, B }
        pub fn handler(Json(b): Json<Kind>) -> String { String::new() }
    ";
    let err = run(src, "handler").expect_err("should error");
    assert!(err.to_string().contains("Kind"), "{err}");
}

#[test]
fn relative_super_import_non_schema_type_is_flagged() {
    // `use super::other::Bar` from `routes::handler` resolves to sibling route
    // file `other` (`super` → `routes`); lacking Schema it must be flagged.
    let err = run_with_route_sibling(
        "use super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
        "routes::other",
        "pub struct Bar { pub a: i32 }",
    )
    .expect_err("should flag relative route import");
    assert!(err.to_string().contains("Bar"), "{err}");
}

#[test]
fn relative_super_import_schema_type_is_ok() {
    // Same relative import, but `Bar` derives Schema in its declaration ⇒ not flagged.
    assert!(
        run_with_route_sibling(
            "use super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "#[derive(Schema)] pub struct Bar { pub a: i32 }",
        )
        .is_ok()
    );
}

#[test]
fn absolute_crate_import_outside_routes_is_not_flagged() {
    // `crate::models::…` resolves outside the route folder, so it is not in
    // the route module map → conservatively skipped (no false positive).
    let src = r"
        use crate::models::Bar;
        pub fn handler(Json(b): Json<Bar>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_ok());
}

/// Two-file metadata: a `handler` route plus a sibling route module `other`.
fn run_with_route_sibling(
    handler_src: &str,
    sibling_module: &str,
    sibling_src: &str,
) -> syn::Result<()> {
    check_siblings(handler_src, sibling_module, sibling_src, &[])
}

/// [`run_with_route_sibling`] plus `crate_schema_names`: `Schema` structs the
/// crate documents elsewhere (a `models` file, say). They are registered in
/// the metadata, and must not change the verdict for the sibling's own
/// declaration of the same name.
fn check_siblings(
    handler_src: &str,
    sibling_module: &str,
    sibling_src: &str,
    crate_schema_names: &[&str],
) -> syn::Result<()> {
    let mut metadata = CollectedMetadata::new();
    let mut handler = route("handler", "handler.rs");
    handler.module_path = "routes::handler".to_string();
    metadata.routes.push(handler);
    let sibling_file = format!("{}.rs", sibling_module.rsplit("::").next().unwrap());
    let mut sibling = route("sibling", &sibling_file);
    sibling.module_path = sibling_module.to_string();
    metadata.routes.push(sibling);
    for name in crate_schema_names {
        metadata
            .structs
            .push(StructMetadata::new((*name).to_string(), String::new()));
    }
    let mut file_cache = HashMap::new();
    file_cache.insert(
        "handler.rs".to_string(),
        syn::parse_str(handler_src).expect("handler parses"),
    );
    file_cache.insert(
        sibling_file,
        syn::parse_str(sibling_src).expect("sibling parses"),
    );
    check_extractors(&metadata, &file_cache)
}

#[test]
fn absolute_crate_import_into_routes_is_flagged() {
    // `use crate::routes::other::Bar` resolves to the route file `other`,
    // which declares a non-Schema `Bar` → flagged despite the absolute path.
    let err = run_with_route_sibling(
        "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
        "routes::other",
        "pub struct Bar { pub a: i32 }",
    )
    .expect_err("should flag absolute route import");
    assert!(err.to_string().contains("Bar"), "{err}");
}

#[test]
fn absolute_crate_import_into_routes_with_schema_is_ok() {
    // Same absolute import, but `Bar` derives Schema in its declaration → not flagged.
    assert!(
        run_with_route_sibling(
            "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "#[derive(Schema)] pub struct Bar { pub a: i32 }",
        )
        .is_ok()
    );
}

#[test]
fn absolute_crate_import_to_non_type_is_not_flagged() {
    // The sibling route module exists but declares no `Bar` type (only a
    // re-export / fn) → no non-`Schema` declaration of `Bar` → not flagged.
    assert!(
        run_with_route_sibling(
            "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
            "routes::other",
            "pub fn helper() {}",
        )
        .is_ok()
    );
}

#[test]
fn aliased_schema_type_import_is_not_flagged() {
    // Aliasing a Schema-deriving type (`use … as X`) must NOT be flagged: the
    // Schema check uses the declared name, not the alias. (Regression for the
    // alias false positive.)
    assert!(
        run_with_route_sibling(
            "use crate::routes::other::Bar as B; pub fn handler(Query(q): Query<B>) -> String { String::new() }",
            "routes::other",
            "#[derive(Schema)] pub struct Bar { pub a: i32 }",
        )
        .is_ok()
    );
}

#[test]
fn aliased_non_schema_type_import_is_flagged() {
    // Aliasing a non-Schema route type is still flagged, under the alias name.
    let err = run_with_route_sibling(
        "use crate::routes::other::Bar as B; pub fn handler(Query(q): Query<B>) -> String { String::new() }",
        "routes::other",
        "pub struct Bar { pub a: i32 }",
    )
    .expect_err("should flag aliased non-Schema import");
    assert!(err.to_string().contains("`Query<B>`"), "{err}");
}

#[test]
fn multi_super_into_routes_is_flagged() {
    // From a nested module, `super::super` rises to `routes`, so
    // `super::super::other::Bar` resolves to the route file `other`.
    let mut metadata = CollectedMetadata::new();
    let mut handler = route("handler", "stats.rs");
    handler.module_path = "routes::admin::stats".to_string();
    metadata.routes.push(handler);
    let mut other = route("other_handler", "other.rs");
    other.module_path = "routes::other".to_string();
    metadata.routes.push(other);

    let mut file_cache = HashMap::new();
    file_cache.insert(
        "stats.rs".to_string(),
        syn::parse_str(
            "use super::super::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
        )
        .unwrap(),
    );
    file_cache.insert(
        "other.rs".to_string(),
        syn::parse_str("pub struct Bar { pub a: i32 }").unwrap(),
    );

    assert!(check_extractors(&metadata, &file_cache).is_err());
}

#[test]
fn multi_super_escaping_routes_is_not_flagged() {
    // `super::super` from a top-level route file rises to the crate root, so
    // `super::super::models::Bar` resolves to `models` — outside the route
    // folder → not flagged (no false positive).
    let src = r"
        use super::super::models::Bar;
        pub fn handler(Json(b): Json<Bar>) -> String { String::new() }
    ";
    assert!(run(src, "handler").is_ok());
}

#[test]
fn missing_ast_receiver_and_non_extractor_are_skipped() {
    let mut metadata = CollectedMetadata::new();
    metadata.routes.push(route("handler", "missing.rs"));
    assert!(check_extractors(&metadata, &HashMap::new()).is_ok());

    let src = "struct Local; fn handler(&self, value: Local) {}";
    assert!(run(src, "handler").is_ok());
}

#[test]
fn request_extractor_inner_rejects_non_path_bare_and_lifetime_arguments() {
    let reference: Type = syn::parse_quote!(&Json<Local>);
    assert!(request_extractor_inner(&reference).is_none());
    let bare: Type = syn::parse_quote!(Json);
    assert!(request_extractor_inner(&bare).is_none());
    let lifetime: Type = syn::parse_quote!(Json<'static>);
    assert!(request_extractor_inner(&lifetime).is_none());
}

#[test]
fn custom_type_collection_recurses_references_and_tuples() {
    let mut idents = Vec::new();
    collect_custom_type_idents(&syn::parse_quote!(&Vec<Local>), "routes::x", &mut idents);
    assert_eq!(idents, ["Vec", "Local"]);
    collect_custom_type_idents(&syn::parse_quote!((Local,)), "routes::x", &mut idents);
    assert_eq!(idents, ["Vec", "Local", "Local"]);
    collect_custom_type_idents(&syn::parse_quote!(fn()), "routes::x", &mut idents);
    assert_eq!(idents, ["Vec", "Local", "Local"]);
}

#[test]
fn resolve_use_prefix_handles_self_and_rejects_invalid_prefixes() {
    let self_use: syn::ItemUse = syn::parse_quote!(
        use self::types::Local;
    );
    let (resolved_base, _) =
        resolve_use_prefix(&self_use.tree, &["routes", "handler"]).expect("self prefix resolves");
    assert_eq!(resolved_base, ["routes", "handler"]);

    let bare_import: syn::ItemUse = syn::parse_quote!(
        use Local;
    );
    assert!(resolve_use_prefix(&bare_import.tree, &["routes"]).is_none());
    let external: syn::ItemUse = syn::parse_quote!(
        use external::Local;
    );
    assert!(resolve_use_prefix(&external.tree, &["routes"]).is_none());
    let too_many_supers: syn::ItemUse = syn::parse_quote!(
        use super::super::Local;
    );
    assert!(resolve_use_prefix(&too_many_supers.tree, &["routes"]).is_none());
}

#[test]
fn grouped_renamed_and_glob_route_imports_are_walked() {
    let ast: syn::File = syn::parse_quote! {
        use crate::routes::other::{Bar, Baz as B, *};
    };
    let sibling: syn::File = syn::parse_quote! {
        pub struct Bar;
        pub enum Baz { Value }
    };
    let route_module_files = HashMap::from([("routes::other", "other.rs")]);
    let file_cache = HashMap::from([("other.rs".to_string(), sibling)]);
    let mut out = HashSet::new();
    collect_imported_route_types(
        &ast,
        "routes::handler",
        &route_module_files,
        &file_cache,
        &mut out,
    );
    assert_eq!(out, HashSet::from(["Bar".to_string(), "B".to_string()]));
}

#[test]
fn unresolved_route_file_import_is_ignored() {
    let ast: syn::File = syn::parse_quote! {
        use crate::routes::missing::Bar;
    };
    let route_module_files = HashMap::from([("routes::missing", "missing.rs")]);
    let file_cache = HashMap::new();
    let mut out = HashSet::new();

    collect_imported_route_types(
        &ast,
        "routes::handler",
        &route_module_files,
        &file_cache,
        &mut out,
    );

    assert!(out.is_empty());
}

#[test]
fn schema_type_of_the_same_name_elsewhere_does_not_hide_an_import() {
    // `models` documents a `Schema` `Bar`, but the route file `other` declares
    // its own non-`Schema` `Bar`, which the handler imports: still flagged.
    let err = check_siblings(
        "use crate::routes::other::Bar; pub fn handler(Json(b): Json<Bar>) -> String { String::new() }",
        "routes::other",
        "pub struct Bar { pub a: i32 }",
        &["Bar"],
    )
    .expect_err("a crate-wide `Schema` `Bar` must not hide the non-`Schema` import");
    assert!(err.to_string().contains("Bar"), "{err}");
}

/// `RouteFiles::non_schema` scans a route file once: the second ask answers the
/// same names (the same `Rc`), a plain map answers through the trait's default,
/// and a file with no AST answers nothing.
#[test]
fn non_schema_names_are_computed_once_per_file() {
    let file: syn::File = syn::parse_quote! {
        pub struct Plain { pub a: u8 }
        #[derive(Schema)]
        pub struct Documented { pub b: u8 }
    };
    let asts = HashMap::from([("routes/a.rs".to_string(), file)]);
    let lookup = RouteFiles {
        collected: &asts,
        parsed: HashMap::new(),
        settled: HashSet::new(),
        non_schema: RefCell::default(),
    };
    let first = lookup
        .non_schema("routes/a.rs")
        .expect("the file has an AST");
    let second = lookup
        .non_schema("routes/a.rs")
        .expect("the names are kept");
    assert!(Rc::ptr_eq(&first, &second), "a file is scanned once");
    assert_eq!(*first, HashSet::from(["Plain".to_string()]));
    assert_eq!(
        asts.non_schema("routes/a.rs").as_deref(),
        Some(&*first),
        "a plain map scans the same names"
    );
    assert!(lookup.non_schema("routes/missing.rs").is_none());
    assert!(asts.non_schema("routes/missing.rs").is_none());
}
