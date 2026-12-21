use std::fs;

use rstest::rstest;
use tempfile::TempDir;

use super::*;
use crate::collector::collect_metadata;
use crate::metadata::CronOptions;

fn create_temp_file(dir: &TempDir, filename: &str, content: &str) -> std::path::PathBuf {
    let file_path = dir.path().join(filename);
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent).expect("Failed to create parent directory");
    }
    fs::write(&file_path, content).expect("Failed to write temp file");
    file_path
}

#[test]
fn test_generate_router_code_empty() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "routes";

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Should generate empty router
    // quote! generates "vespera :: axum :: Router :: new ()" format
    assert!(
        code.contains("Router") && code.contains("new"),
        "Code should contain Router::new(), got: {code}"
    );
    assert!(
        !code.contains("route"),
        "Code should not contain route, got: {code}"
    );

    drop(temp_dir);
}

#[rstest]
#[case::single_get_route(
    "routes",
    vec![(
        "users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    )],
    "get",
    "/users",
    "routes::users::get_users",
)]
#[case::single_post_route(
    "routes",
    vec![(
        "create_user.rs",
        r#"
#[route(post)]
pub fn create_user() -> String {
"created".to_string()
}
"#,
    )],
    "post",
    "/create-user",
    "routes::create_user::create_user",
)]
#[case::single_put_route(
    "routes",
    vec![(
        "update_user.rs",
        r#"
#[route(put)]
pub fn update_user() -> String {
"updated".to_string()
}
"#,
    )],
    "put",
    "/update-user",
    "routes::update_user::update_user",
)]
#[case::single_delete_route(
    "routes",
    vec![(
        "delete_user.rs",
        r#"
#[route(delete)]
pub fn delete_user() -> String {
"deleted".to_string()
}
"#,
    )],
    "delete",
    "/delete-user",
    "routes::delete_user::delete_user",
)]
#[case::single_patch_route(
    "routes",
    vec![(
        "patch_user.rs",
        r#"
#[route(patch)]
pub fn patch_user() -> String {
"patched".to_string()
}
"#,
    )],
    "patch",
    "/patch-user",
    "routes::patch_user::patch_user",
)]
#[case::route_with_custom_path(
    "routes",
    vec![(
        "users.rs",
        r#"
#[route(get, path = "/api/users")]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    )],
    "get",
    "/users/api/users",
    "routes::users::get_users",
)]
#[case::nested_module(
    "routes",
    vec![(
        "api/users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    )],
    "get",
    "/api/users",
    "routes::api::users::get_users",
)]
#[case::deeply_nested_module(
    "routes",
    vec![(
        "api/v1/users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    )],
    "get",
    "/api/v1/users",
    "routes::api::v1::users::get_users",
)]
fn test_generate_router_code_single_route(
    #[case] folder_name: &str,
    #[case] files: Vec<(&str, &str)>,
    #[case] expected_method: &str,
    #[case] expected_path: &str,
    #[case] expected_function_path: &str,
) {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");

    for (filename, content) in files {
        create_temp_file(&temp_dir, filename, content);
    }

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Check router initialization (quote! generates "vespera :: axum :: Router :: new ()")
    assert!(
        code.contains("Router") && code.contains("new"),
        "Code should contain Router::new(), got: {code}"
    );

    // Check route method
    // The routing function itself: a bare `contains(method)` also matched
    // the handler names (`get_users`).
    assert!(
        code.contains(&format!("routing :: {expected_method} (")),
        "Code should contain method: {expected_method}, got: {code}"
    );

    // Check route path
    assert!(
        code.contains(expected_path),
        "Code should contain path: {expected_path}, got: {code}"
    );

    // The whole handler path, whitespace-stripped (quote! spaces the tokens):
    // a segment alone also matches elsewhere (`api` in `"/api/users"`).
    let compact: String = code.split_whitespace().collect();
    let function_path = format!("crate::{expected_function_path}");
    assert!(
        compact.contains(&function_path),
        "Code should contain function path: {function_path}, got: {code}"
    );

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_multiple_routes() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "routes";

    // Create multiple route files
    create_temp_file(
        &temp_dir,
        "users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    );

    create_temp_file(
        &temp_dir,
        "create_user.rs",
        r#"
#[route(post)]
pub fn create_user() -> String {
"created".to_string()
}
"#,
    );

    create_temp_file(
        &temp_dir,
        "update_user.rs",
        r#"
#[route(put)]
pub fn update_user() -> String {
"updated".to_string()
}
"#,
    );

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Check router initialization (quote! generates "vespera :: axum :: Router :: new ()")
    assert!(code.contains("Router") && code.contains("new"));

    // Check all routes are present
    assert!(code.contains("get_users"));
    assert!(code.contains("create_user"));
    assert!(code.contains("update_user"));

    // Check methods
    assert!(code.contains("routing :: get ("));
    assert!(code.contains("routing :: post ("));
    assert!(code.contains("routing :: put ("));

    // Count route calls (quote! generates ". route (" with spaces)
    // Count occurrences of ". route (" pattern
    let route_count = code.matches(". route (").count();
    assert_eq!(
        route_count, 3,
        "Should have 3 route calls, got: {route_count}, code: {code}"
    );

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_same_path_different_methods() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "routes";

    // Create routes with same path but different methods
    create_temp_file(
        &temp_dir,
        "users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}

#[route(post)]
pub fn create_users() -> String {
"created".to_string()
}
"#,
    );

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Check router initialization (quote! generates "vespera :: axum :: Router :: new ()")
    assert!(code.contains("Router") && code.contains("new"));

    // Check both routes are present
    assert!(code.contains("get_users"));
    assert!(code.contains("create_users"));

    // Check methods
    assert!(code.contains("routing :: get ("));
    assert!(code.contains("routing :: post ("));

    // Should have 2 routes (quote! generates ". route (" with spaces)
    let route_count = code.matches(". route (").count();
    assert_eq!(
        route_count, 2,
        "Should have 2 routes, got: {route_count}, code: {code}"
    );

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_with_mod_rs() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "routes";

    // Create mod.rs file
    create_temp_file(
        &temp_dir,
        "mod.rs",
        r#"
#[route(get)]
pub fn index() -> String {
"index".to_string()
}
"#,
    );

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Check router initialization (quote! generates "vespera :: axum :: Router :: new ()")
    assert!(code.contains("Router") && code.contains("new"));

    // Check route is present
    assert!(code.contains("index"));

    // Path should be / (mod.rs maps to root, segments is empty)
    // quote! generates "\"/\""
    assert!(code.contains("\"/\""));

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_empty_folder_name() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "";

    create_temp_file(
        &temp_dir,
        "users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    );

    let result = generate_router_code(
        &collect_metadata(temp_dir.path(), folder_name, &[])
            .unwrap()
            .0,
        None,
        None,
        None,
        None,
        &[],
        &[],
    );
    let code = result.to_string();

    // Check router initialization (quote! generates "vespera :: axum :: Router :: new ()")
    assert!(code.contains("Router") && code.contains("new"));

    // Check route is present
    assert!(code.contains("get_users"));

    // An empty folder name adds no segment: the handler is `crate::users::get_users`.
    let compact: String = code.split_whitespace().collect();
    assert!(compact.contains("crate::users::get_users"), "{code}");
    assert!(!compact.contains("::::"), "{code}");

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_with_docs() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;

    let result = generate_router_code(
        &metadata,
        Some("/docs"),
        None,
        None,
        Some(quote::quote!(#spec).into()),
        &[],
        &[],
    );
    let code = result.to_string();

    assert!(code.contains("/docs"));
    assert!(code.contains("swagger_ui_html"));
    assert!(code.contains("__VESPERA_SPEC"));
    assert!(code.contains("__docs :: CachedDocument"));
}

#[test]
fn test_generate_router_code_with_redoc() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;

    let result = generate_router_code(
        &metadata,
        None,
        Some("/redoc"),
        None,
        Some(quote::quote!(#spec).into()),
        &[],
        &[],
    );
    let code = result.to_string();

    assert!(code.contains("/redoc"));
    // The ReDoc page renderer, not just the `/redoc` URL.
    assert!(code.contains("docs :: redoc_html"), "{code}");
    assert!(code.contains("__VESPERA_SPEC"));
    assert!(code.contains("__docs :: CachedDocument"));
}

#[test]
fn test_generate_router_code_with_both_docs() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;

    let result = generate_router_code(
        &metadata,
        Some("/docs"),
        Some("/redoc"),
        None,
        Some(quote::quote!(#spec).into()),
        &[],
        &[],
    );
    let code = result.to_string();

    assert!(code.contains("/docs"));
    assert!(code.contains("/redoc"));
    assert!(code.contains("__VESPERA_SPEC"));
}

#[test]
fn test_generate_router_code_unknown_http_method() {
    // Unknown methods surface as compile_error! instead of stderr-only skips.
    let mut metadata = CollectedMetadata {
        routes: Vec::new(),
        structs: Vec::new(),
        crons: Vec::new(),
        cfg_routes: Vec::new(),
        test_only_routes: Vec::new(),
        documented_twins: Vec::new(),
    };
    metadata.routes.push(crate::metadata::RouteMetadata {
        method: "INVALID".to_string(),
        path: "/users".to_string(),
        function_name: "get_users".to_string(),
        module_path: "routes::users".to_string(),
        file_path: "dummy.rs".to_string(),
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
        description: None,
    });

    let result = generate_router_code(&metadata, None, None, None, None, &[], &[]);
    let code = result.to_string();

    assert!(
        code.contains("compile_error"),
        "Invalid method should produce compile_error!, got: {code}"
    );
    assert!(
        code.contains("unsupported HTTP method"),
        "Diagnostic should mention invalid method, got: {code}"
    );

    // Router should still be generated but without any invalid route calls.
    assert!(
        code.contains("Router") && code.contains("new"),
        "Code should contain Router::new(), got: {code}"
    );
    assert!(
        !code.contains(". route ("),
        "Route with unknown HTTP method should be skipped, got: {code}"
    );
}

#[test]
fn test_generate_router_code_unknown_method_skipped_valid_kept() {
    // Test that unknown methods produce compile_error while valid routes are still generated.
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let folder_name = "routes";

    create_temp_file(
        &temp_dir,
        "users.rs",
        r#"
#[route(get)]
pub fn get_users() -> String {
"users".to_string()
}
"#,
    );

    let (mut metadata, _file_asts) = collect_metadata(temp_dir.path(), folder_name, &[]).unwrap();
    // Inject an additional route with invalid method
    metadata.routes.push(crate::metadata::RouteMetadata {
        method: "CONNECT".to_string(),
        path: "/invalid".to_string(),
        function_name: "connect_handler".to_string(),
        module_path: "routes::invalid".to_string(),
        file_path: "dummy.rs".to_string(),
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
        description: None,
    });

    let result = generate_router_code(&metadata, None, None, None, None, &[], &[]);
    let code = result.to_string();

    // Valid route should be present
    assert!(
        code.contains("get_users"),
        "Valid route should be present, got: {code}"
    );
    assert!(
        code.contains("compile_error"),
        "Invalid method should produce compile_error!, got: {code}"
    );
    // Invalid route should not be emitted as an axum route.
    assert!(
        !code.contains("connect_handler"),
        "Invalid method route should be skipped, got: {code}"
    );

    drop(temp_dir);
}

#[test]
fn test_generate_router_code_with_merge_apps() {
    let metadata = CollectedMetadata::new();
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(third::ThirdApp)];

    let result = generate_router_code(&metadata, None, None, None, None, &merge_apps, &[]);
    let code = result.to_string();

    // Should use VesperaRouter instead of plain Router
    assert!(
        code.contains("VesperaRouter"),
        "Should use VesperaRouter for merge, got: {code}"
    );
    assert!(
        code.contains("third :: ThirdApp") || code.contains("third::ThirdApp"),
        "Should reference merged app, got: {code}"
    );
}

#[test]
fn test_generate_router_code_with_docs_and_merge() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(app::MyApp)];

    let result = generate_router_code(
        &metadata,
        Some("/docs"),
        None,
        None,
        Some(quote::quote!(#spec).into()),
        &merge_apps,
        &[],
    );
    let code = result.to_string();

    // Should have merge code for docs
    assert!(
        code.contains("OnceLock"),
        "Should use OnceLock for merged docs, got: {code}"
    );
    // quote! generates "merged . merge" with spaces
    assert!(
        code.contains("merged . merge") || code.contains("merged.merge"),
        "Should call merge on spec, got: {code}"
    );
    // The docs handler serves the merged spec. The helper's own definition
    // also contains the name, so count the call sites apart from it: the
    // blocking-pool `prepare` and the `respond` that follows.
    assert_eq!(
        code.matches("__vespera_merged_spec ()").count()
            - code.matches("fn __vespera_merged_spec ()").count(),
        2,
        "{code}"
    );
}

#[test]
fn test_generate_router_code_with_redoc_and_merge() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(other::OtherApp)];

    let result = generate_router_code(
        &metadata,
        None,
        Some("/redoc"),
        None,
        Some(quote::quote!(#spec).into()),
        &merge_apps,
        &[],
    );
    let code = result.to_string();

    // Should have merge code for redoc
    assert!(
        code.contains("OnceLock"),
        "Should use OnceLock for merged redoc"
    );
    assert!(code.contains("docs :: redoc_html"), "{code}");
    // The ReDoc handler serves the merged spec (`prepare`, then `respond`).
    assert_eq!(
        code.matches("__vespera_merged_spec ()").count()
            - code.matches("fn __vespera_merged_spec ()").count(),
        2,
        "{code}"
    );
}

#[test]
fn test_generate_router_code_with_both_docs_and_merge() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(merged::App)];

    let result = generate_router_code(
        &metadata,
        Some("/docs"),
        Some("/redoc"),
        None,
        Some(quote::quote!(#spec).into()),
        &merge_apps,
        &[],
    );
    let code = result.to_string();

    // Both the docs and the redoc handler serve the merged spec (`prepare`,
    // then `respond`, each): four calls besides the helper's own definition (`MERGED_SPEC` appears only inside
    // the helper, so counting it proved nothing about the handlers).
    let merged_calls = code.matches("__vespera_merged_spec ()").count()
        - code.matches("fn __vespera_merged_spec ()").count();
    assert_eq!(
        merged_calls, 4,
        "docs and redoc must call the merged spec: {code}"
    );
    assert!(code.contains("docs :: swagger_ui_html") && code.contains("docs :: redoc_html"));
    // __VESPERA_SPEC should appear exactly once (the const declaration)
    let vespera_spec_count = code.matches("const __VESPERA_SPEC").count();
    assert_eq!(
        vespera_spec_count, 1,
        "Should have __VESPERA_SPEC const, got: {vespera_spec_count}"
    );
    // Both docs_url and redoc_url should be present
    assert!(
        code.contains("/docs") && code.contains("/redoc"),
        "Should contain both /docs and /redoc"
    );
}

#[test]
fn test_generate_router_code_with_multiple_merge_apps() {
    let metadata = CollectedMetadata::new();
    let merge_apps: Vec<syn::Path> = vec![
        syn::parse_quote!(first::App),
        syn::parse_quote!(second::App),
    ];

    let result = generate_router_code(&metadata, None, None, None, None, &merge_apps, &[]);
    let code = result.to_string();

    // Should reference both apps
    assert!(
        code.contains("first") && code.contains("second"),
        "Should reference both merge apps, got: {code}"
    );
}

// ========== Tests for generate_router_code with cron jobs ==========

#[test]
fn test_generate_router_code_with_merge_and_cron() {
    let metadata = CollectedMetadata::new();
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(third::ThirdApp)];
    let cron_jobs = vec![CronMetadata {
        expression: "0 */5 * * * *".to_string(),
        function_name: "cleanup".to_string(),
        module_path: "tasks".to_string(),
        file_path: "src/tasks.rs".to_string(),
        cfg: Vec::new(),
        options: CronOptions::default(),
    }];

    let result = generate_router_code(&metadata, None, None, None, None, &merge_apps, &cron_jobs);
    let code = result.to_string();

    assert!(
        code.contains("VesperaRouter"),
        "Should use VesperaRouter for merge, got: {code}"
    );
    assert!(
        code.contains("CronJob"),
        "Should contain cron scheduler code, got: {code}"
    );
    assert!(
        code.contains("cleanup"),
        "Should reference cron function, got: {code}"
    );
}

#[test]
fn test_generate_router_code_with_cron_no_merge() {
    let metadata = CollectedMetadata::new();
    let cron_jobs = vec![CronMetadata {
        expression: "1/10 * * * * *".to_string(),
        function_name: "heartbeat".to_string(),
        module_path: "cron::health".to_string(),
        file_path: "src/cron/health.rs".to_string(),
        cfg: Vec::new(),
        options: CronOptions::default(),
    }];

    let result = generate_router_code(&metadata, None, None, None, None, &[], &cron_jobs);
    let code = result.to_string();

    assert!(
        !code.contains("VesperaRouter"),
        "Should NOT use VesperaRouter without merge, got: {code}"
    );
    assert!(
        code.contains("CronJob"),
        "Should contain cron scheduler code, got: {code}"
    );
    assert!(
        code.contains("heartbeat"),
        "Should reference cron function, got: {code}"
    );
}

/// Cron jobs start through a per-invocation `static Once` guard, so building
/// the router repeatedly never stacks schedulers.
#[test]
fn cron_scheduler_code_starts_jobs_once_per_invocation() {
    let cron_jobs = vec![
        CronMetadata {
            expression: "0 */5 * * * *".to_string(),
            function_name: "cleanup".to_string(),
            module_path: "tasks".to_string(),
            file_path: "src/tasks.rs".to_string(),
            cfg: Vec::new(),
            options: CronOptions::default(),
        },
        CronMetadata {
            expression: "1/10 * * * * *".to_string(),
            function_name: "heartbeat".to_string(),
            module_path: "cron::health".to_string(),
            file_path: "src/cron/health.rs".to_string(),
            cfg: Vec::new(),
            options: CronOptions::default(),
        },
    ];
    let body = generate_cron_scheduler_code(&cron_jobs);
    let file: syn::File = syn::parse2(quote!(fn create_app() { #body })).expect("valid fn");
    insta::assert_snapshot!(
        "cron_scheduler_code_starts_jobs_once_per_invocation",
        prettyplease::unparse(&file)
    );
}

/// `tz` / `overlap = "skip"` become builder calls; a root-module job is named
/// by its bare function name.
#[test]
fn cron_scheduler_code_applies_job_options() {
    let cron_jobs = vec![
        CronMetadata {
            expression: "0 0 9 * * *".to_string(),
            function_name: "morning_report".to_string(),
            module_path: String::new(),
            file_path: "src/lib.rs".to_string(),
            cfg: Vec::new(),
            options: CronOptions {
                timezone: Some("Asia/Seoul".to_string()),
                skip_overlap: true,
            },
        },
        CronMetadata {
            expression: "0 */5 * * * *".to_string(),
            function_name: "reindex".to_string(),
            module_path: "tasks".to_string(),
            file_path: "src/tasks.rs".to_string(),
            cfg: Vec::new(),
            options: CronOptions {
                timezone: None,
                skip_overlap: true,
            },
        },
    ];
    let body = generate_cron_scheduler_code(&cron_jobs);
    let file: syn::File = syn::parse2(quote!(fn create_app() { #body })).expect("valid fn");
    insta::assert_snapshot!(
        "cron_scheduler_code_applies_job_options",
        prettyplease::unparse(&file)
    );
}

/// A job whose `cfg_attr` predicate the scan could not decide is pushed under
/// that predicate, so rustc keeps its registration exactly when it keeps the
/// attribute; the ungated jobs stay in the plain array.
#[test]
fn cron_scheduler_code_gates_an_undecided_job_on_its_predicate() {
    let cron_jobs = vec![
        CronMetadata {
            expression: "1 * * * * *".to_string(),
            function_name: "tick".to_string(),
            module_path: "live".to_string(),
            file_path: "src/live.rs".to_string(),
            cfg: vec!["unix".to_string()],
            options: CronOptions::default(),
        },
        CronMetadata {
            expression: "2 * * * * *".to_string(),
            function_name: "tock".to_string(),
            module_path: "live".to_string(),
            file_path: "src/live.rs".to_string(),
            cfg: Vec::new(),
            options: CronOptions::default(),
        },
    ];
    let body = generate_cron_scheduler_code(&cron_jobs);
    let file: syn::File = syn::parse2(quote!(fn create_app() { #body })).expect("valid fn");
    let text = prettyplease::unparse(&file);
    assert!(text.contains("#[cfg(all(unix))]"), "{text}");
    // R49-MR4-L1: with every predicate false the `mut` list is never mutated.
    assert!(text.contains("#[allow(unused_mut)]"), "{text}");
    assert_eq!(text.matches(".push(").count(), 1, "{text}");
    assert!(text.contains("::std::vec!["), "{text}");
    assert!(text.contains("\"2 * * * * *\""), "{text}");
}

/// A merged child whose OpenAPI document fails to parse is reported at
/// runtime by name, not dropped silently (R56-MR4-L2).
#[test]
fn test_merge_code_reports_a_child_spec_that_fails_to_parse() {
    let metadata = CollectedMetadata::new();
    let spec = r#"{"openapi":"3.1.0"}"#;
    let merge_apps: Vec<syn::Path> = vec![syn::parse_quote!(app::MyApp)];

    let result = generate_router_code(
        &metadata,
        Some("/docs"),
        None,
        None,
        Some(quote::quote!(#spec).into()),
        &merge_apps,
        &[],
    );
    let code = result.to_string();
    assert!(code.contains("Err (error)"), "{code}");
    assert!(code.contains("eprintln !"), "{code}");
    assert!(code.contains("stringify ! (app :: MyApp)"), "{code}");
    assert!(code.contains("does not parse"), "{code}");
}
