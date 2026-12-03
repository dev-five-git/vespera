//! Parallel worker plumbing of the path jobs.

use crate::openapi_generator::paths::{
    OperationBuilder, PARALLEL_THRESHOLD, RouteJob, parallel_filter_map_on,
    run_route_jobs_parallel_on,
};

/// R32-MR3-01: a parallel worker reads the call-site module its caller read
/// (a worker's own span has no file), so the parallel and the sequential path
/// resolve an ecosystem-named type at the same module.
#[test]
fn parallel_workers_see_the_callers_call_site_module() {
    let _call_site = crate::schema_macro::set_test_call_site_module("crate::routes::money");
    let jobs: Vec<usize> = (0..(PARALLEL_THRESHOLD * 2)).collect();
    let probe = |_: &usize| -> syn::Result<Option<Option<Vec<String>>>> {
        Ok(Some(crate::schema_macro::call_site_module()))
    };
    let expected = vec![
        Some(vec![
            "crate".to_string(),
            "routes".to_string(),
            "money".to_string(),
        ]);
        jobs.len()
    ];
    let sequential = parallel_filter_map_on(&jobs, &probe, 1).expect("sequential");
    let parallel = parallel_filter_map_on(&jobs, &probe, 2).expect("parallel");
    assert_eq!(sequential, expected);
    assert_eq!(parallel, expected);
}

/// R33-MR3-02: an error a worker returns is rebuilt after the fallback guard
/// drops. The invariant is the `cfg(test)` assert on that branch in
/// `parallel_filter_map_on`, which this run exercises (a rebuild made while
/// the fallback is still forced would panic here).
#[test]
fn parallel_worker_error_is_rebuilt_for_compile_error() {
    let jobs: Vec<usize> = (0..(PARALLEL_THRESHOLD * 2)).collect();
    let failing = |n: &usize| -> syn::Result<Option<usize>> {
        if *n == 1 {
            Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "worker boom",
            ))
        } else {
            Ok(Some(*n))
        }
    };
    let error = parallel_filter_map_on(&jobs, &failing, 2).expect_err("the worker error");
    assert_eq!(error.to_string(), "worker boom");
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
