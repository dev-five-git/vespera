//! Wire-name fidelity of struct schemas.
//!
//! `#[serde(tag = "...")]` on a struct with named fields: serde WRITES the
//! tag (the container's serialize name) but never reads it, so only the
//! response view documents it. Multipart form fields are named the way the
//! `Multipart` derive reads them.

use rstest::rstest;

use super::*;
use crate::parser::schema::request_view::with_request_view;

fn render(src: &str, request: bool) -> String {
    let known = HashSet::from(["Meta".to_string()]);
    let defs = HashMap::from([("Meta".to_string(), "struct Meta { at: String }".to_string())]);
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let build = || parse_struct_to_schema(&item, &known, &defs);
    let schema = if request {
        with_request_view(build)
    } else {
        build()
    };
    serde_json::to_string_pretty(&schema).unwrap()
}

#[rstest]
#[case::plain("plain", r#"#[serde(tag = "type")] struct Created { id: u32 }"#)]
#[case::container_rename(
    "container_rename",
    r#"#[serde(tag = "kind", rename = "created")] struct Created { id: u32 }"#
)]
#[case::sided_rename(
    "sided_rename",
    r#"#[serde(tag = "kind", rename(serialize = "out", deserialize = "in"))] struct Created { id: u32 }"#
)]
#[case::deny_unknown_fields(
    "deny_unknown_fields",
    r#"#[serde(tag = "type", deny_unknown_fields)] struct Created { id: u32 }"#
)]
#[case::flatten(
    "flatten",
    r#"#[serde(tag = "type")] struct Created { id: u32, #[serde(flatten)] meta: Meta }"#
)]
#[case::no_fields("no_fields", r#"#[serde(tag = "type")] struct Ping {}"#)]
// A field already named like the tag keeps its own schema and appears once
// in `required`; the tag is not inserted a second time.
#[case::field_named_like_tag(
    "field_named_like_tag",
    r#"#[serde(tag = "kind")] struct Created { kind: String, id: u32 }"#
)]
#[case::raw_ident("raw_ident", r#"#[serde(tag = "t")] struct r#Match { id: u32 }"#)]
// The shape `schema_type!` emits for a tagged source: the DTO is renamed to
// the source's serde name, so the documented tag value stays the source's.
#[case::schema_type_dto(
    "schema_type_dto",
    r#"#[serde(rename_all = "camelCase")] #[serde(tag = "type")] #[serde(rename = "Created")] pub struct CreatedDto { user_id: u32 }"#
)]
fn struct_tag(#[case] name: &str, #[case] src: &str) {
    insta::assert_snapshot!(
        format!("struct_tag_{name}"),
        format!(
            "response:\n{}\nrequest:\n{}",
            render(src, false),
            render(src, true)
        )
    );
}

/// A flattened member that carries the tag key itself (its own `kind: u8`)
/// documents that key: serde writes the tag, then the flattened value, which a
/// reader keeps, so the `"Ev"` placeholder must not shadow it.
#[test]
fn flattened_member_named_like_the_tag_replaces_the_placeholder() {
    let item: syn::ItemStruct = syn::parse_str(
        r#"#[serde(tag = "kind")] struct Ev { id: u32, #[serde(flatten)] meta: Meta }"#,
    )
    .unwrap();
    let known = HashSet::from(["Meta".to_string()]);
    let defs = HashMap::from([("Meta".to_string(), "struct Meta { kind: u8 }".to_string())]);
    let schema = parse_struct_to_schema(&item, &known, &defs);
    insta::assert_snapshot!(
        "struct_tag_flatten_member_named_like_tag",
        serde_json::to_string_pretty(&schema).unwrap()
    );
}

/// Multipart form field names: the request view uses the `Multipart`
/// derive's order (`form_data(field_name)` > deserialize-side serde rename >
/// deserialize-side `rename_all`). The response view keeps serde's
/// serialize-side rename. Without one, a struct that does not derive
/// `Serialize` (multipart-only) documents `form_data(field_name)` (`doc`, not
/// `DOC_FILE`); a `Serialize` struct writes its Rust name instead (`doc_file`).
#[rstest]
#[case::form_data_over_serde_rename(
    "form_data_over_serde_rename",
    r#"struct Upload { #[serde(rename = "a")] #[form_data(field_name = "b")] file: String }"#
)]
#[case::form_data_without_serialize(
    "form_data_without_serialize",
    r#"struct Upload { #[form_data(field_name = "doc")] doc_file: String }"#
)]
#[case::form_data_with_serialize(
    "form_data_with_serialize",
    r#"#[derive(serde::Serialize)] struct Upload { #[form_data(field_name = "doc")] doc_file: String }"#
)]
#[case::sided_rename(
    "sided_rename",
    r#"struct Upload { #[serde(rename(serialize = "out", deserialize = "in"))] file: String }"#
)]
#[case::sided_rename_all(
    "sided_rename_all",
    r#"#[serde(rename_all(serialize = "SCREAMING_SNAKE_CASE", deserialize = "camelCase"))] struct Upload { file_name: String, #[form_data(field_name = "doc")] doc_file: String }"#
)]
// `try_from_multipart(rename_all)` names the form fields only: a `Serialize`
// owner's response view keeps serde's Rust names (`file_name`), while the
// request view reads the form field name (`fileName`).
#[case::serialize_owner_ignores_try_from_multipart_rename_all(
    "serialize_owner_ignores_try_from_multipart_rename_all",
    r#"#[derive(serde::Serialize)] #[try_from_multipart(rename_all = "camelCase")] struct Upload { file_name: String }"#
)]
fn multipart_field_names(#[case] name: &str, #[case] src: &str) {
    insta::assert_snapshot!(
        format!("multipart_field_names_{name}"),
        format!(
            "response:\n{}\nrequest:\n{}",
            render(src, false),
            render(src, true)
        )
    );
}
