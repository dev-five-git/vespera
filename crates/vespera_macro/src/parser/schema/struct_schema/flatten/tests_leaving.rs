//! Request-view keys of a flattened member that leaves them in serde's buffer,
//! against the members declared before and after it (sidecar of `flatten`;
//! `use super::*` semantics).

use rstest::rstest;

use super::*;

const DEFINITIONS: &[(&str, &str)] = &[
    ("Audit", "struct Audit { by: String }"),
    ("OptBy", "struct OptBy { by: Option<String> }"),
    ("TagPage", "struct TagPage { tag: String, page: u32 }"),
    (
        "Lean",
        "struct Lean { tag: Option<String>, #[serde(flatten)] audit: Audit }",
    ),
    (
        "LeanU8",
        "struct LeanU8 { tag: Option<u8>, #[serde(flatten)] audit: Audit }",
    ),
    (
        "LeanOpt",
        r#"struct LeanOpt { #[serde(rename = "Text")] text: Option<String>, #[serde(flatten)] opt: OptBy }"#,
    ),
    (
        "LeanT",
        "struct LeanT { t: Option<String>, #[serde(flatten)] audit: Audit }",
    ),
    ("DataOnly", "enum DataOnly { Text(String), Bytes(String) }"),
    (
        "Adjacent",
        r#"#[serde(tag = "t", content = "c")] enum Adjacent { A(u8), B(String) }"#,
    ),
    ("KindNum", "struct KindNum { kind: u8 }"),
    ("Limit", "struct Limit { limit: u32 }"),
    ("OptLimit", "struct OptLimit { limit: Option<String> }"),
    ("StrLimit", "struct StrLimit { limit: String }"),
];

/// The request and response schemas of `src`, whose flattened members are
/// [`DEFINITIONS`].
fn views(src: &str) -> (serde_json::Value, serde_json::Value) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known: HashSet<String> = DEFINITIONS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let definitions: HashMap<String, String> = DEFINITIONS
        .iter()
        .map(|(name, def)| ((*name).to_string(), (*def).to_string()))
        .collect();
    let response = parse_struct_to_schema(&item, &known, &definitions);
    let request =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    (
        serde_json::to_value(&request).unwrap(),
        serde_json::to_value(&response).unwrap(),
    )
}

/// The first `key` property the request view of `src` documents, in its
/// object or in one of its `allOf` members (`Null` when none does).
fn request_property(src: &str, key: &str) -> serde_json::Value {
    let (request, _) = views(src);
    let members = request
        .get("allOf")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![request.clone()]);
    members
        .iter()
        .map(|member| member["properties"][key].clone())
        .find(|property| !property.is_null())
        .unwrap_or(serde_json::Value::Null)
}

/// serde takes `tag` for the earlier `TagPage` (before `Lean` reads the
/// buffer), so `Lean`'s own `tag` is never seen by it. Under the outer deny the
/// request view keeps only `TagPage`'s `tag`: no `{not: {}}`, no joined schema.
/// The optional leaver (`Option<Lean>`) is accepted with `{tag, page}` alone.
#[rstest]
#[case::required_leaver(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: Lean }"
)]
#[case::optional_leaver(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: Option<Lean> }"
)]
fn leaver_does_not_see_a_key_taken_earlier(#[case] src: &str) {
    assert_eq!(
        request_property(src, "tag"),
        serde_json::json!({"type": "string"}),
        "{src}"
    );
}

/// Without the outer deny the leaver's `tag` (`Option<u8>`) is not joined with
/// `TagPage`'s string: serde gives `tag` to `TagPage` alone, so the request view
/// documents no `u8` for it (`{"tag": "x", "page": 1, "by": "me"}` is valid).
#[test]
fn leaver_does_not_join_a_key_taken_earlier_when_open() {
    let src = "struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: LeanU8 }";
    let json = request_property(src, "tag").to_string();
    assert!(!json.contains("integer"), "{json}");
    assert!(!json.contains("\"not\""), "{json}");
}

/// A later adjacently tagged enum takes its tag key: the leaver declared before
/// it still sees that key, so its own schema stays (not `{not: {}}`).
#[test]
fn leaver_keeps_a_key_a_later_adjacent_enum_takes() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] lean: LeanT, #[serde(flatten)] adj: Adjacent }";
    let json = request_property(src, "t").to_string();
    assert!(!json.contains("\"not\""), "{json}");
}

/// A later externally tagged enum takes only ONE of its variant keys: the
/// leaver declared before it keeps its `Text` schema (lenient) instead of
/// `{not: {}}`, and the enum's own branch is not replaced by it.
#[test]
fn leaver_keeps_a_variant_key_a_later_enum_may_take() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] lean: LeanOpt, #[serde(flatten)] data: DataOnly }";
    let json = request_property(src, "Text").to_string();
    assert!(!json.contains("\"not\""), "{json}");
    assert!(json.contains("anyOf"), "{json}");
}

/// An earlier externally tagged enum owns its variant keys: the leaver declared
/// after it does not see them, so its `Text` schema is not joined with the
/// enum's payload (no `{not: {}}`).
#[test]
fn leaver_drops_a_variant_key_an_earlier_enum_owns() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] data: DataOnly, #[serde(flatten)] lean: LeanOpt }";
    assert_eq!(
        request_property(src, "Text"),
        serde_json::json!({"type": "string"})
    );
}

/// serde writes an own field and a flattened member with the same key twice
/// (`{"kind": "x", "kind": 5}`): the response view documents either schema,
/// while the request view keeps the own field's schema alone.
#[test]
fn pinned_own_key_is_either_in_the_response_view() {
    let src =
        "#[serde(deny_unknown_fields)] struct Ev { kind: String, #[serde(flatten)] num: KindNum }";
    let (request, response) = views(src);
    assert_eq!(
        request["properties"]["kind"],
        serde_json::json!({"type": "string"})
    );
    assert!(
        response["properties"]["kind"]["anyOf"].is_array(),
        "{response}"
    );
}

/// serde gives `limit` to the first taker (`Limit`), so the `Option<String>`
/// member declared after it never sees the key (R82-P3-M1). The open request
/// view must not document that member's `limit` (no `OptLimit` reference or
/// string schema is joined in).
#[test]
fn taker_after_taker_does_not_document_a_key_an_earlier_taker_took() {
    let src = "struct Req { #[serde(flatten)] a: Limit, #[serde(flatten)] b: OptLimit }";
    let (request, _) = views(src);
    let json = request.to_string();
    assert!(!json.contains("OptLimit"), "{json}");
    assert!(!json.contains("string"), "{json}");
}

/// Under the outer `deny_unknown_fields` the merged object used to join the
/// two `limit` schemas (`u32` and `Option<String>`), rejecting `{"limit": 5}`
/// that serde accepts. The later taker's `limit` is dropped instead.
#[test]
fn denied_taker_after_taker_drops_a_key_an_earlier_taker_took() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] a: Limit, #[serde(flatten)] b: OptLimit }";
    let json = request_property(src, "limit").to_string();
    assert!(json.contains("uint32"), "{json}");
    assert!(!json.contains("string"), "{json}");
}

/// A later member that REQUIRES the shared key can never get it from serde
/// (the earlier taker removed it, and a missing required field is an error), so
/// its `limit` documents as `{not: {}}` rather than being dropped.
#[test]
fn taker_after_taker_rejects_a_required_key_an_earlier_taker_took() {
    let src = "struct Req { #[serde(flatten)] a: Limit, #[serde(flatten)] b: StrLimit }";
    assert_eq!(
        request_property(src, "limit"),
        serde_json::json!({"not": {}})
    );
}
