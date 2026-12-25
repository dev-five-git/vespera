use super::*;
use crate::metadata::HeaderParam;

fn route() -> StoredRouteInfo {
    StoredRouteInfo {
        fn_name: "get_user".to_owned(),
        file_path: Some("src/routes/users.rs".to_owned()),
        fn_sig_str: "fn get_user () -> Result < A , B >".to_owned(),
        ..StoredRouteInfo::default()
    }
}

/// Whatever `#[route]` stores decides the router or the document, so each field
/// alone is another hash.
#[test]
fn every_stored_field_is_hashed() {
    type Mutation = (&'static str, fn(&mut StoredRouteInfo));
    let header = |name: &str, required, description: Option<&str>| HeaderParam {
        name: name.to_owned(),
        required,
        description: description.map(str::to_owned),
    };
    let mutations: [Mutation; 19] = [
        ("fn_name", |route| route.fn_name.push('s')),
        ("method", |route| route.method = Some("post".to_owned())),
        ("custom_path", |route| {
            route.custom_path = Some("/x".to_owned());
        }),
        ("success_status", |route| route.success_status = Some(201)),
        ("error_status", |route| route.error_status = Some(vec![404])),
        ("typed_responses", |route| {
            route.typed_responses = Some(vec![(404, "Error".to_owned())]);
        }),
        ("tags", |route| route.tags = Some(vec!["users".to_owned()])),
        ("security", |route| route.security = Some(Vec::new())),
        ("operation_id", |route| {
            route.operation_id = Some("x".to_owned());
        }),
        ("summary", |route| route.summary = Some("x".to_owned())),
        ("request_example", |route| {
            route.request_example = Some(serde_json::json!({ "a": 1 }));
        }),
        ("response_example", |route| {
            route.response_example = Some(serde_json::json!({ "a": 1 }));
        }),
        ("deprecated", |route| route.deprecated = true),
        ("mcp", |route| route.mcp = Some(String::new())),
        ("description", |route| {
            route.description = Some("x".to_owned());
        }),
        ("file_path", |route| route.file_path = None),
        ("fn_sig_str", |route| route.fn_sig_str.push(' ')),
        ("inline_module", |route| {
            route.inline_module = Some("x".to_owned());
        }),
        ("own_test_only", |route| route.own_test_only = true),
    ];
    let mut seen = std::collections::HashMap::from([(with_route_hash(7, &[route()]), "none")]);
    for (field, mutate) in mutations {
        let mut changed = route();
        mutate(&mut changed);
        let other = seen.insert(with_route_hash(7, &[changed]), field);
        assert_eq!(other, None, "{field}");
    }
    for headers in [
        vec![header("X-A", false, None)],
        vec![header("X-B", false, None)],
        vec![header("X-A", true, None)],
        vec![header("X-A", false, Some("a"))],
    ] {
        let changed = StoredRouteInfo { headers, ..route() };
        let other = seen.insert(with_route_hash(7, &[changed]), "headers");
        assert_eq!(other, None);
    }
}

/// The hash is of the set of entries: neither the order `#[route]` stored them
/// in nor the time counts, their number does.
#[test]
fn the_entries_are_hashed_in_any_order() {
    let mut other = route();
    other.fn_name = "list".to_owned();
    let hash = |routes: &[StoredRouteInfo]| with_route_hash(7, routes);
    assert_eq!(
        hash(&[route(), other.clone()]),
        hash(&[other.clone(), route()])
    );
    assert_ne!(hash(&[route()]), hash(&[route(), other]));
    assert_ne!(hash(&[]), hash(&[route()]));
    assert_ne!(with_route_hash(7, &[]), with_route_hash(8, &[]));
}
