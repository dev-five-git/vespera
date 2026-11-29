//! Several `Path<T>` extractors in one handler (sidecar of `operation`;
//! `use super::*` semantics). axum deserializes each one from the same route
//! segments, so every extractor documents them; a segment only one of them
//! types takes that type, and the first typed one wins over a placeholder.

use std::collections::HashMap;

use rstest::rstest;

use super::*;

fn parameter_schema(sig: &str, path: &str, name: &str) -> serde_json::Value {
    let sig: syn::Signature = syn::parse_str(sig).unwrap();
    let known = HashSet::from(["Tenant", "UserKey"]);
    let definitions = HashMap::from([
        ("Tenant", "pub struct Tenant { pub tenant: String }"),
        ("UserKey", "pub struct UserKey { pub id: u64 }"),
    ]);
    let op = build_operation_from_function(
        &sig,
        path,
        &known,
        &definitions,
        OperationRouteConfig::default(),
    );
    let parameters = op.parameters.unwrap_or_default();
    let parameter = parameters
        .iter()
        .find(|parameter| parameter.name == name)
        .unwrap_or_else(|| panic!("{name} is documented: {parameters:?}"));
    serde_json::to_value(&parameter.schema).unwrap()
}

#[rstest]
// The struct without `id` types only `tenant`: its `id` is the string
// placeholder, and the second extractor's `u64` field types it.
#[case::later_typed_segment_replaces_the_placeholder(
    "async fn f(Path(a): Path<Tenant>, Path(b): Path<UserKey>) -> String",
    "integer"
)]
// The first typed segment is kept when a later struct does not type it.
#[case::first_typed_segment_is_kept(
    "async fn f(Path((t, i)): Path<(String, u64)>, Path(a): Path<Tenant>) -> String",
    "integer"
)]
fn every_path_extractor_documents_the_segments(#[case] sig: &str, #[case] id_type: &str) {
    let schema = parameter_schema(sig, "/{tenant}/{id}", "id");
    assert_eq!(schema["type"], id_type, "{sig}");
}

#[test]
fn a_segment_no_extractor_types_is_a_string() {
    let schema = parameter_schema(
        "async fn f(Path(a): Path<Tenant>, Path(b): Path<UserKey>) -> String",
        "/{tenant}/{id}/{other}",
        "other",
    );
    assert_eq!(schema["type"], "string");
}

/// R49-P0-L1: a `Path<String>` is a string schema like the placeholder, so a
/// later integer extractor for the same segment refines it (both extractors
/// accept the segment; the integer one is the stricter constraint).
#[test]
fn a_string_path_extractor_is_refined_by_a_later_integer() {
    let schema = parameter_schema(
        "async fn f(Path(a): Path<String>, Path(b): Path<u64>) -> String",
        "/{id}",
        "id",
    );
    assert_eq!(schema["type"], "integer");
}
