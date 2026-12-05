//! Two spellings of one OpenAPI template (round-86 MR3-L1): axum serves the
//! escaped `{{x}}` brace and the literal `%7Bx%7D` as two paths, but an OpenAPI
//! document has one entry per template, so the document names the collision
//! instead of reporting a duplicate route.

use super::*;

fn build_error(routes: &[(&str, &str, &str)]) -> String {
    let route_file_path = "/virtual/collision.rs".to_string();
    let route_src = "pub fn first() -> String { String::new() }\n\
                     pub fn second() -> String { String::new() }";
    let parsed: syn::File = syn::parse_str(route_src).expect("route src parses");
    let mut file_cache: HashMap<String, syn::File> = HashMap::new();
    file_cache.insert(route_file_path.clone(), parsed);

    let mut metadata = CollectedMetadata::new();
    for (method, path, fn_name) in routes {
        metadata
            .routes
            .push(route_meta(method, path, fn_name, &route_file_path));
    }

    super::super::build_path_items(
        &metadata,
        &std::collections::HashSet::new(),
        &HashMap::new(),
        &file_cache,
        &[],
    )
    .expect_err("the routes must be rejected")
    .to_string()
}

/// `{{x}}` and `%7Bx%7D` both document as `/a/%7Bx%7D`: the second route names
/// the first, both spellings, and the one template they share.
#[test]
fn escaped_brace_and_literal_percent_are_named_as_an_openapi_collision() {
    let msg = build_error(&[
        ("GET", "/a/{{x}}", "first"),
        ("GET", "/a/%7Bx%7D", "second"),
    ]);

    assert!(
        msg.contains(
            "OpenAPI path collision: `/a/%7Bx%7D` (`second`) and `/a/{{x}}` (`first`) \
             are both documented as `/a/%7Bx%7D`"
        ),
        "unexpected message: {msg}"
    );
    assert!(
        !msg.contains("duplicate route"),
        "unexpected message: {msg}"
    );
}

/// R95-MR3-L1: the collision holds under another method too. The merged entry
/// would otherwise carry the GET of `{{x}}` and the POST of `%7Bx%7D` together,
/// though the GET is served on the literal `/a/{x}`.
#[test]
fn escaped_brace_and_literal_percent_collide_across_methods() {
    let msg = build_error(&[
        ("GET", "/a/{{x}}", "first"),
        ("POST", "/a/%7Bx%7D", "second"),
    ]);

    assert!(
        msg.contains(
            "OpenAPI path collision: `/a/%7Bx%7D` (`second`) and `/a/{{x}}` (`first`) \
             are both documented as `/a/%7Bx%7D`"
        ),
        "unexpected message: {msg}"
    );
}
