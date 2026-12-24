//! Parallel worker plumbing of the path jobs.

use std::collections::{HashMap, HashSet};

use vespera_core::route::HttpMethod;

use crate::openapi_generator::paths::{OperationBuilder, RouteJob, run_route_jobs_parallel_on};
use crate::openapi_generator::workers::PARALLEL_THRESHOLD;
use crate::parser::{
    OperationRouteConfig, build_operation_from_function, schema::generic_instances,
};

/// Whether a route inlines or references a recursive generic instance is its
/// own business. `File<u8>` was inlined after a route of the same worker that
/// returned the `Folder<u8>` it names, and a component elsewhere: the document
/// depended on the number of cores.
#[test]
fn generic_instances_do_not_depend_on_the_worker() {
    let definitions = HashMap::from([
        ("Folder", "struct Folder<T> { files: Vec<File<T>>, tag: T }"),
        (
            "File",
            "struct File<T> { parent: Option<Box<Folder<T>>>, tag: T }",
        ),
    ]);
    let known: HashSet<&str> = definitions.keys().copied().collect();
    let route: crate::metadata::RouteMetadata = serde_json::from_value(serde_json::json!({
        "method": "get", "path": "/h", "function_name": "h",
        "module_path": "routes", "file_path": "src/routes/mod.rs",
    }))
    .expect("route metadata");
    let jobs: Vec<RouteJob<'_>> = (0..PARALLEL_THRESHOLD * 4)
        .map(|idx| match idx % 3 {
            0 => (idx, &route, "async fn h() -> Json<Folder<u8>>"),
            _ => (idx, &route, "async fn h() -> Json<File<u8>>"),
        })
        .collect();
    let build: &OperationBuilder<'_> = &|route, sig| {
        let config = OperationRouteConfig::default();
        let operation =
            build_operation_from_function(sig, &route.path, &known, &definitions, config);
        Ok(Some((HttpMethod::Get, operation)))
    };
    let documented = |cores: usize| {
        let results = run_route_jobs_parallel_on(&jobs, build, cores).expect("operations");
        let operations: Vec<_> = results
            .into_iter()
            .map(|(_, _, operation)| operation)
            .collect();
        let instances = generic_instances::take_materialized();
        serde_json::to_value((operations, instances)).expect("JSON")
    };
    let sequential = documented(1);
    assert_eq!(
        sequential[1]
            .as_object()
            .map(|instances| instances.keys().collect::<Vec<_>>()),
        Some(vec![&"File_u8".to_string(), &"Folder_u8".to_string()])
    );
    for cores in 2..=4 {
        assert_eq!(documented(cores), sequential, "{cores} threads");
    }
}

/// R69-MR3-L2: a worker's error is rebuilt after the fan-out, which drops its
/// span; the message names the handler and its file so a 17+-route build still
/// says which route was rejected.
#[test]
fn parallel_route_error_names_its_handler() {
    let routes: Vec<crate::metadata::RouteMetadata> = (0..=PARALLEL_THRESHOLD)
        .map(|n| {
            let name = if n == 9 {
                "rejected_handler".to_string()
            } else {
                format!("handler_{n}")
            };
            serde_json::from_value(serde_json::json!({
                "method": "get", "path": format!("/{name}"), "function_name": name,
                "module_path": "routes::x", "file_path": "src/routes/x.rs",
            }))
            .expect("route metadata")
        })
        .collect();
    let jobs: Vec<RouteJob<'_>> = routes
        .iter()
        .enumerate()
        .map(|(idx, route)| (idx, route, "fn handler()"))
        .collect();
    let build: &OperationBuilder<'_> = &|route, _sig| {
        if route.function_name == "rejected_handler" {
            Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "return type cannot carry the declared status",
            ))
        } else {
            Ok(None)
        }
    };
    // Two threads, so the parallel path (and its rebuilt error) runs even on a
    // 1-vCPU runner.
    let error = run_route_jobs_parallel_on(&jobs, build, 2).expect_err("the rejected route");
    let message = error.to_string();
    assert!(message.contains("return type cannot carry the declared status"));
    assert!(message.contains("`rejected_handler`"), "{message}");
    assert!(message.contains("src/routes/x.rs"), "{message}");
}
