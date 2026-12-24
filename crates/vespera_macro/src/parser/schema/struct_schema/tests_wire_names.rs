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
// A flattened member whose keys are unknown may carry the tag key too: the
// key is left unconstrained (see `opaque_member_carrying_the_tag_key_*`).
#[case::flatten_unknown(
    "flatten_unknown",
    r#"#[serde(tag = "type")] struct Created { id: u32, #[serde(flatten)] extra: Unknown }"#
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

/// `render` with a `Meta` whose own key is `kind: u8` (it clashes with the
/// tag).
fn render_clashing_meta(src: &str, request: bool) -> String {
    let known = HashSet::from(["Meta".to_string()]);
    let defs = HashMap::from([("Meta".to_string(), "struct Meta { kind: u8 }".to_string())]);
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let build = || parse_struct_to_schema(&item, &known, &defs);
    let schema = if request {
        with_request_view(build)
    } else {
        build()
    };
    serde_json::to_string_pretty(&schema).unwrap()
}

/// An OPTIONAL flattened member (a flattened `Option`, or one a
/// `skip_serializing_if` may omit) that carries the tag key: serde writes the
/// tag alone when the member is absent, so the `"Ev"` placeholder must stay
/// and the member's own schema joins it as an `anyOf` branch.
#[rstest]
#[case::flatten_option(
    "flatten_option",
    r#"#[serde(tag = "kind")] struct Ev { id: u32, #[serde(flatten)] meta: Option<Meta> }"#
)]
#[case::skip_serializing_if(
    "skip_serializing_if",
    r#"#[serde(tag = "kind")] struct Ev { id: u32, #[serde(flatten, skip_serializing_if = "Meta::is_absent")] meta: Meta }"#
)]
fn struct_tag_optional_member_named_like_tag(#[case] name: &str, #[case] src: &str) {
    insta::assert_snapshot!(
        format!("struct_tag_optional_member_{name}"),
        format!(
            "response:\n{}\nrequest:\n{}",
            render_clashing_meta(src, false),
            render_clashing_meta(src, true)
        )
    );
}

/// Serde-pinned: the documented `kind` accepts both bodies serde writes for
/// `Option<Meta>`. `None` writes the tag alone; `Some` writes the tag and then
/// the member's own key (a duplicate key a reader resolves to the last one).
#[test]
fn optional_flattened_member_documents_the_tag_serde_writes() {
    #[derive(serde::Serialize)]
    #[serde(tag = "kind")]
    struct Ev {
        id: u32,
        #[serde(flatten)]
        meta: Option<Meta>,
    }
    #[derive(serde::Serialize)]
    struct Meta {
        kind: u8,
    }

    assert_eq!(
        serde_json::to_string(&Ev { id: 1, meta: None }).unwrap(),
        r#"{"kind":"Ev","id":1}"#
    );
    assert_eq!(
        serde_json::to_string(&Ev {
            id: 1,
            meta: Some(Meta { kind: 5 }),
        })
        .unwrap(),
        r#"{"kind":"Ev","id":1,"kind":5}"#
    );

    let item: syn::ItemStruct = syn::parse_str(
        r#"#[serde(tag = "kind")] struct Ev { id: u32, #[serde(flatten)] meta: Option<Meta> }"#,
    )
    .unwrap();
    let known = HashSet::from(["Meta".to_string()]);
    let defs = HashMap::from([("Meta".to_string(), "struct Meta { kind: u8 }".to_string())]);
    let schema = serde_json::to_value(parse_struct_to_schema(&item, &known, &defs)).unwrap();
    assert_eq!(schema["required"], serde_json::json!(["kind", "id"]));
    // serde writes the placeholder `kind` and the member's `kind`: the response
    // documents either of them (the pinned own key joins them with `anyOf`).
    let kind = &schema["properties"]["kind"]["anyOf"][0]["anyOf"];
    assert_eq!(kind[0]["enum"], serde_json::json!(["Ev"]));
    assert_eq!(kind[1]["type"], serde_json::json!("integer"));
}

/// An internally tagged flattened enum writes its own `type` after the outer
/// struct's `type` (`{"type":"Ev","id":1,"type":"A","x":1}`); a reader keeps
/// the last value, so the outer placeholder (`enum: ["Ev"]`) must not be the
/// only thing documented for the key. The member is opaque (its keys are not
/// listed), so the key is left unconstrained, optional member or not.
#[rstest]
#[case::flattened_enum(
    "flattened_enum",
    r#"#[serde(tag = "type")] struct Ev { id: u32, #[serde(flatten)] inner: Inner }"#
)]
#[case::optional_flattened_enum(
    "optional_flattened_enum",
    r#"#[serde(tag = "type")] struct Ev { id: u32, #[serde(flatten)] inner: Option<Inner> }"#
)]
fn opaque_member_carrying_the_tag_key_leaves_it_unconstrained(
    #[case] name: &str,
    #[case] src: &str,
) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known = HashSet::from(["Inner".to_string()]);
    let defs = HashMap::from([(
        "Inner".to_string(),
        r#"#[serde(tag = "type")] enum Inner { A { x: u8 } }"#.to_string(),
    )]);
    let schema = serde_json::to_value(parse_struct_to_schema(&item, &known, &defs)).unwrap();
    // The outer object joins the opaque member as `allOf` branch 0.
    let object = &schema["allOf"][0];
    assert_eq!(
        object["required"][0],
        serde_json::json!("type"),
        "{name}: {schema}"
    );
    assert_eq!(
        object["properties"]["type"],
        serde_json::json!({}),
        "{name}: {schema}"
    );
}

/// A known required member and an opaque member both carry the tag key: the
/// known member writes `kind: u8`, and the opaque one may write its own value
/// after it (a reader keeps the last). The key is the union of the two, so it
/// stays unconstrained (`{}`) and required, whichever member is merged first
/// (R67-P3-L1).
#[test]
fn known_and_opaque_members_carrying_the_tag_key_leave_it_unconstrained() {
    let item: syn::ItemStruct = syn::parse_str(
        r#"#[serde(tag = "kind")] struct Ev { id: u32, #[serde(flatten)] meta: Meta, #[serde(flatten)] inner: Inner }"#,
    )
    .unwrap();
    let known = HashSet::from(["Meta".to_string(), "Inner".to_string()]);
    let defs = HashMap::from([
        ("Meta".to_string(), "struct Meta { kind: u8 }".to_string()),
        (
            "Inner".to_string(),
            r#"#[serde(tag = "type")] enum Inner { A { x: u8 } }"#.to_string(),
        ),
    ]);
    let schema = serde_json::to_value(parse_struct_to_schema(&item, &known, &defs)).unwrap();
    let object = &schema["allOf"][0];
    assert_eq!(object["required"][0], serde_json::json!("kind"), "{schema}");
    // The `Meta` member is merged (its pinned `kind` is an own key, R87-P3-M1), so
    // the response documents `kind` as `anyOf: [{}, u8]`: it still accepts any value.
    let kind = &object["properties"]["kind"];
    assert_eq!(
        kind["anyOf"],
        serde_json::json!([
            {},
            {"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255}
        ]),
        "{schema}"
    );
}

/// Two fields of one wire name (serde takes them): `required` holds the key
/// once, or no validator accepts the document. serde reads the key into the
/// first field, and writes both entries, of which a reader keeps the last.
#[rstest]
#[case::both_required(
    r#"struct S { #[serde(rename = "a")] first: bool, #[serde(rename = "a")] last: String }"#,
    true,
    true
)]
#[case::renamed_to_the_next_field(
    r#"struct S { #[serde(rename = "a")] first: bool, a: String }"#,
    true,
    true
)]
#[case::the_last_may_be_missing(
    r#"struct S { #[serde(rename = "a")] first: bool, #[serde(default)] a: String }"#,
    true,
    true
)]
#[case::the_first_may_be_missing(
    r#"struct S { #[serde(rename = "a", default)] first: bool, a: String }"#,
    true,
    true
)]
#[case::both_may_be_missing(
    r#"struct S { #[serde(rename = "a", default)] first: bool, #[serde(default)] a: String }"#,
    false,
    true
)]
fn two_fields_of_one_wire_name_are_one_key(
    #[case] src: &str,
    #[case] required_in_requests: bool,
    #[case] required_in_responses: bool,
) {
    for (request, ty, required) in [
        (true, "boolean", required_in_requests),
        (false, "string", required_in_responses),
    ] {
        let schema: serde_json::Value = serde_json::from_str(&render(src, request)).unwrap();
        let expected = if required {
            serde_json::json!(["a"])
        } else {
            serde_json::Value::Null
        };
        assert_eq!(schema["required"], expected, "{request}: {schema}");
        assert_eq!(schema["properties"]["a"]["type"], ty, "{request}: {schema}");
    }
}
