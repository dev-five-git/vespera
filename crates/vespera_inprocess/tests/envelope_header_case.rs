//! Envelope header names that differ only in ASCII case.
//!
//! The envelope API carries headers in a `HashMap`, which keeps both
//! `Content-Type` and `content-type` and iterates them in a random order per
//! process. Before the fix the request builder appended both, so axum's `Json`
//! saw a different first `content-type` on each run (accepted vs `415`). Such a
//! request is now refused with `400`, and the answer does not depend on order.

use std::collections::HashMap;

use axum::Json;
use axum::routing::post;
use vespera_inprocess::{RequestEnvelope, Router, dispatch_owned};

async fn echo_json(Json(value): Json<serde_json::Value>) -> String {
    value.to_string()
}

fn router() -> Router {
    Router::new().route("/j", post(echo_json))
}

fn envelope(headers: &[(&str, &str)]) -> RequestEnvelope {
    RequestEnvelope {
        principal: None,
        method: "POST".to_owned(),
        path: "/j".to_owned(),
        query: String::new(),
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<HashMap<_, _>>(),
        body: r#"{"a":1}"#.to_owned(),
    }
}

#[tokio::test]
async fn case_variant_content_type_pair_is_refused_with_400() {
    let response = dispatch_owned(
        router(),
        envelope(&[
            ("Content-Type", "application/json"),
            ("content-type", "text/plain"),
        ]),
    )
    .await;
    assert_eq!(response.status, 400, "{}", response.body);
    assert!(
        response.body.contains("duplicate header `content-type`"),
        "{}",
        response.body
    );
}

#[tokio::test]
async fn refusal_names_the_smallest_repeated_name() {
    let response = dispatch_owned(
        router(),
        envelope(&[
            ("X-B", "1"),
            ("x-b", "2"),
            ("X-A", "3"),
            ("x-a", "4"),
            ("Content-Type", "application/json"),
        ]),
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(response.body.contains("`x-a`"), "{}", response.body);
}

#[tokio::test]
async fn a_single_spelling_is_unaffected() {
    let response =
        dispatch_owned(router(), envelope(&[("Content-Type", "application/json")])).await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.body, r#"{"a":1}"#);
}

#[tokio::test]
async fn distinct_names_are_not_treated_as_case_variants() {
    let response = dispatch_owned(
        router(),
        envelope(&[
            ("Content-Type", "application/json"),
            ("x-trace", "a"),
            ("X-Trace-Id", "b"),
        ]),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
}

#[tokio::test]
async fn the_refusal_comes_before_any_other_fault_of_the_request() {
    let twice = [("X-A", "1"), ("x-a", "2")];
    let mut bad_header = envelope(&twice);
    bad_header
        .headers
        .insert("bad name".to_owned(), "3".to_owned());
    let mut bad_method = envelope(&twice);
    bad_method.method = "BAD METHOD".to_owned();
    let mut bad_path = envelope(&twice);
    bad_path.path = "bad path".to_owned();
    // Names `http` refuses are compared too.
    let bad_twice = envelope(&[("BAD NAME", "1"), ("bad name", "2")]);
    for (request, name) in [
        (bad_header, "x-a"),
        (bad_method, "x-a"),
        (bad_path, "x-a"),
        (bad_twice, "bad name"),
    ] {
        let response = dispatch_owned(router(), request).await;
        assert_eq!(response.status, 400);
        assert_eq!(
            response.body,
            format!("duplicate header `{name}`: names differing only in case")
        );
    }
}

#[tokio::test]
async fn refusal_echoes_a_long_header_name_only_as_a_bounded_prefix() {
    // Two 500 000-byte case variants: the refusal must not repeat either name
    // verbatim (the crate's echo policy caps client text at 64 bytes).
    let long = "a".repeat(500_000);
    let upper = long.to_ascii_uppercase();
    let response = dispatch_owned(router(), envelope(&[(&long, "1"), (&upper, "2")])).await;
    assert_eq!(response.status, 400);
    assert!(
        response.body.contains(&"a".repeat(64)),
        "bounded prefix kept"
    );
    assert!(
        response.body.contains("...`: names differing"),
        "{}",
        response.body
    );
    assert!(
        response.body.len() < 300,
        "body was {} bytes",
        response.body.len()
    );
}
