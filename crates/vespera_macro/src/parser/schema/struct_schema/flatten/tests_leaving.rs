//! Request-view keys of a flattened member that leaves them in serde's buffer,
//! against the members declared before and after it (sidecar of `flatten`;
//! `use super::*` semantics).

use rstest::rstest;

use super::*;
use crate::parser::schema::struct_schema::{parse_struct_to_schema, tests_serde_fidelity::accepts};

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
    (
        "AdjOpt",
        r#"#[serde(tag = "type", content = "data")] enum AdjOpt { A(u8), B(String) }"#,
    ),
    (
        "TypeReq",
        r#"struct TypeReq { #[serde(rename = "type")] kind: String }"#,
    ),
    ("KindNum", "struct KindNum { kind: u8 }"),
    ("ExtAKC", "enum ExtAKC { A(u8), K(u8), C(u8) }"),
    ("Limit", "struct Limit { limit: u32 }"),
    ("OptLimit", "struct OptLimit { limit: Option<String> }"),
    ("StrLimit", "struct StrLimit { limit: String }"),
    ("TagNum", "struct TagNum { tag: u8 }"),
    ("Ext", "enum Ext { A(u8), B(String) }"),
    ("ExtAK", "enum ExtAK { A(u8), K(u8) }"),
    ("MK", "struct MK { K: u8 }"),
    ("OneK", "enum OneK { K(u8) }"),
    (
        "TagExt",
        r#"enum TagExt { #[serde(rename = "tag")] Tag(u8), Other(String) }"#,
    ),
    ("KindOpt", "struct KindOpt { kind: Option<u8> }"),
    ("MetaOpt", "struct MetaOpt { tag: Option<String> }"),
    (
        "MetaTag",
        "struct MetaTag { tag: u8, #[serde(flatten)] audit: Audit }",
    ),
    (
        "AdjUnit",
        r#"#[serde(tag = "t", content = "c")] enum AdjUnit { U, B(String) }"#,
    ),
    (
        "Internal",
        r#"#[serde(tag = "t")] enum Internal { A { x: u8 }, B { y: String } }"#,
    ),
    ("TReq", "struct TReq { t: String }"),
    ("OnlyA", "enum OnlyA { A(u8) }"),
    ("ANum", "struct ANum { A: u8 }"),
    (
        "Page",
        "struct Page { page: u32, #[serde(default)] size: u32 }",
    ),
    (
        "TagOrOther",
        r#"enum TagOrOther { #[serde(rename = "tag")] Tag(String), Other(u8) }"#,
    ),
    (
        "Meta2",
        "struct Meta2 { tag: String, #[serde(flatten)] opt: OptBy }",
    ),
    (
        "Other",
        r#"struct Other { #[serde(rename = "Bytes")] bytes: String }"#,
    ),
];

/// The known names and the definitions of [`DEFINITIONS`].
fn catalog() -> (HashSet<String>, HashMap<String, String>) {
    let known = DEFINITIONS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();
    let definitions = DEFINITIONS
        .iter()
        .map(|(name, def)| ((*name).to_string(), (*def).to_string()))
        .collect();
    (known, definitions)
}

/// The request and response schemas of `src`, whose flattened members are
/// [`DEFINITIONS`].
fn views(src: &str) -> (serde_json::Value, serde_json::Value) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let (known, definitions) = catalog();
    let response = parse_struct_to_schema(&item, &known, &definitions);
    let request =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    (
        serde_json::to_value(&request).unwrap(),
        serde_json::to_value(&response).unwrap(),
    )
}

/// Every `key` property the request view of `src` documents: one per object
/// (the view itself, or each of its `allOf` members) that documents it.
fn request_properties(src: &str, key: &str) -> Vec<serde_json::Value> {
    let (request, _) = views(src);
    let members = request
        .get("allOf")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_else(|| vec![request.clone()]);
    members
        .iter()
        .map(|member| member["properties"][key].clone())
        .filter(|property| !property.is_null())
        .collect()
}

/// The `key` property the request view of `src` documents (`Null` when none
/// does). Two objects documenting it would be ambiguous, so it fails then.
fn request_property(src: &str, key: &str) -> serde_json::Value {
    let mut properties = request_properties(src, key);
    assert!(
        properties.len() <= 1,
        "{src}: `{key}` documented {} times: {properties:?}",
        properties.len()
    );
    properties.pop().unwrap_or(serde_json::Value::Null)
}

/// The request views of the struct members of [`DEFINITIONS`], by name, the
/// `$ref` targets the test-only evaluator resolves.
fn request_components() -> HashMap<String, serde_json::Value> {
    let (known, definitions) = catalog();
    DEFINITIONS
        .iter()
        .map(|(name, _)| {
            // A dropped entry would make its `$ref` refuse everything vacuously.
            let item: syn::Item = syn::parse_str(&definitions[*name])
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let schema = request_view::with_request_view(|| match &item {
                syn::Item::Struct(item) => parse_struct_to_schema(item, &known, &definitions),
                syn::Item::Enum(item) => crate::parser::schema::enum_schema::parse_enum_to_schema(
                    item,
                    &known,
                    &definitions,
                ),
                _ => unreachable!("only structs and enums are defined here"),
            });
            ((*name).to_string(), serde_json::to_value(schema).unwrap())
        })
        .collect()
}

/// Whether the request schema of `src` accepts `body` (the evaluator the
/// fidelity tests use, which also checks the keywords beside a `$ref`).
fn request_accepts(src: &str, body: &serde_json::Value) -> bool {
    let (request, _) = views(src);
    accepts(&request, body, &request_components())
}

/// serde takes `tag` for the earlier `TagPage` (before `Lean` reads the
/// buffer), so `Lean`'s own `tag` is never seen by it. Under the outer deny the
/// request view keeps only `TagPage`'s `tag`: no `{not: {}}`, no joined schema.
/// The optional leaver (`Option<Lean>`) is accepted with `{tag, page}` alone;
/// the required one is not (its `Audit` still needs `by`).
#[rstest]
#[case::required_leaver(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: Lean }",
    false
)]
#[case::optional_leaver(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: Option<Lean> }",
    true
)]
fn leaver_does_not_see_a_key_taken_earlier(#[case] src: &str, #[case] alone_accepted: bool) {
    assert_eq!(
        request_property(src, "tag"),
        serde_json::json!({"type": "string"}),
        "{src}"
    );
    assert_eq!(
        request_accepts(src, &serde_json::json!({"tag": "x", "page": 1})),
        alone_accepted,
        "{src}"
    );
    // Under the outer deny serde refuses the leaver's own `by` as well (checked
    // against serde_json for both shapes), so the request schema refuses it too.
    assert!(
        !request_accepts(src, &serde_json::json!({"tag": "x", "page": 1, "by": "me"})),
        "{src}"
    );
}

/// Without the outer deny the leaver's `tag` (`Option<u8>`) is not joined with
/// `TagPage`'s string: serde gives `tag` to `TagPage` alone, so the request view
/// documents no `u8` for it (`{"tag": "x", "page": 1, "by": "me"}` is valid).
#[test]
fn leaver_does_not_join_a_key_taken_earlier_when_open() {
    let src = "struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] lean: LeanU8 }";
    // The `TagPage` member is a `$ref`: only the inline leaver's view is listed.
    for property in &request_properties(src, "tag") {
        let json = property.to_string();
        assert!(!json.contains("integer"), "{json}");
        assert!(!json.contains("\"not\""), "{json}");
    }
    assert!(
        request_accepts(src, &serde_json::json!({"tag": "x", "page": 1, "by": "me"})),
        "{src}"
    );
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

/// An earlier externally tagged enum takes only the FIRST buffered variant key,
/// so the leaver declared after it still sees the other variant keys (R83-P3-3):
/// its `Text` stays lenient (`anyOf`, no `{not: {}}`), joined with the enum's
/// payload.
#[test]
fn leaver_keeps_a_variant_key_an_earlier_enum_may_leave() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] data: DataOnly, #[serde(flatten)] lean: LeanOpt }";
    let json = request_property(src, "Text").to_string();
    assert!(!json.contains("\"not\""), "{json}");
    assert!(json.contains("anyOf"), "{json}");
}

/// serde writes an own field and a flattened member with the same key twice
/// (`{"kind": "x", "kind": 5}`): the response view documents either schema.
/// The request view refuses the key instead: serde matches the own field first,
/// so the required `kind` of `KindNum` never arrives (R83-P3-2; the serde proof
/// is `flatten_request_fidelity_r83.rs` in `vespera`'s tests).
#[test]
fn pinned_own_key_is_either_in_the_response_view() {
    let src =
        "#[serde(deny_unknown_fields)] struct Ev { kind: String, #[serde(flatten)] num: KindNum }";
    let (request, response) = views(src);
    assert_eq!(
        request["properties"]["kind"],
        serde_json::json!({"not": {}})
    );
    assert!(
        response["properties"]["kind"]["anyOf"].is_array(),
        "{response}"
    );
}

/// R83-P3-2: an own field consumes a key before any flattened member reads the
/// buffer. A non-optional member that REQUIRES that key never gets it, so the
/// request view refuses it whether or not the outer struct denies unknown
/// fields.
#[rstest]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Ev { kind: String, #[serde(flatten)] num: KindNum }"
)]
#[case::open("struct Ev { kind: String, #[serde(flatten)] num: KindNum }")]
fn own_field_shadowing_a_required_key_refuses_it(#[case] src: &str) {
    assert_eq!(
        request_property(src, "kind"),
        serde_json::json!({"not": {}}),
        "{src}"
    );
}

/// An OPTIONAL flattened member is `None` when its key fails, so an own field
/// shadowing its key keeps the own schema (serde then never rejects the body).
#[test]
fn own_field_shadowing_a_key_of_an_optional_member_keeps_it() {
    let src = "#[serde(deny_unknown_fields)] struct Ev { kind: String, #[serde(flatten)] num: Option<KindNum> }";
    assert_eq!(
        request_property(src, "kind"),
        serde_json::json!({"type": "string"})
    );
}

/// R83-P3-1: `TagPage` takes `tag` before `Meta2` (a leaver with its own
/// flatten field) reads the buffer, so `Meta2` never gets its required `tag`.
/// The request view refuses every value: the open view references no `tag`
/// (`{not: {}}`); the denied one merges `TagPage`'s string first, so the refusal
/// joins it (`allOf`).
#[rstest]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Meta2 }",
    serde_json::json!({"allOf": [{"type": "string"}, {"not": {}}]})
)]
#[case::open(
    "struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Meta2 }",
    serde_json::json!({"not": {}})
)]
fn leaver_refuses_a_required_key_an_earlier_taker_took(
    #[case] src: &str,
    #[case] expected: serde_json::Value,
) {
    assert_eq!(request_property(src, "tag"), expected, "{src}");
}

/// An optional leaver (`Option<Meta2>`) is `None` when its key fails: the key
/// is only removed from it, and the earlier taker's schema stands.
#[test]
fn optional_leaver_keeps_an_earlier_takers_required_key() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] meta: Option<Meta2> }";
    assert_eq!(
        request_property(src, "tag"),
        serde_json::json!({"type": "string"})
    );
}

/// R83-P3-3: an earlier externally tagged enum takes only the FIRST buffered
/// variant key (`Text`). `Other` reads `Bytes` whenever the enum took another
/// variant key first, so its `Bytes` is lenient (`anyOf`, joined with the enum's
/// payload) instead of `{not: {}}`, which would refuse `{"Text": .., "Bytes": ..}`
/// that serde accepts.
#[test]
fn later_member_keeps_a_variant_key_an_earlier_enum_may_take() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] data: DataOnly, #[serde(flatten)] other: Other }";
    let json = request_property(src, "Bytes").to_string();
    assert!(!json.contains("\"not\""), "{json}");
    assert!(json.contains("anyOf"), "{json}");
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

/// The enum branches (`anyOf` / `oneOf` of the members after the first) of the
/// request view of `src`, as JSON values.
fn enum_branches(src: &str) -> Vec<serde_json::Value> {
    let (request, _) = views(src);
    request
        .get("allOf")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .skip(1)
        .flat_map(|member| {
            member
                .get("anyOf")
                .or_else(|| member.get("oneOf"))
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// The property names of each branch of [`enum_branches`].
fn branch_keys(src: &str) -> Vec<Vec<String>> {
    enum_branches(src)
        .iter()
        .map(|branch| {
            branch["properties"]
                .as_object()
                .map(|props| props.keys().cloned().collect())
                .unwrap_or_default()
        })
        .collect()
}

/// The request view of an own `A` field shadows the variant `A` of the enum
/// (serde matches the own field first): only the `B` branch remains, open or
/// denied. serde refuses `{"A": 5}` (no variant key is left for `Ext`), and
/// accepts `{"A": 5, "B": "x"}`.
#[rstest]
#[case::open("struct Req { A: u8, #[serde(flatten)] e: Ext }")]
#[case::denied("#[serde(deny_unknown_fields)] struct Req { A: u8, #[serde(flatten)] e: Ext }")]
fn shadowed_variant_branch_is_dropped(#[case] src: &str) {
    assert_eq!(branch_keys(src), vec![vec!["B".to_string()]], "{src}");
}

/// Every variant key of the enum is shadowed: the enum can never be taken, so
/// the member is `{not: {}}` (every request is refused, as serde refuses them).
#[test]
fn all_variants_shadowed_refuses_every_body() {
    let src = "struct Req { A: u8, B: String, #[serde(flatten)] e: Ext }";
    let (request, _) = views(src);
    assert_eq!(request["allOf"][1], serde_json::json!({"not": {}}));
}

/// An own `t` field consumes the tag of the adjacently tagged enum, which needs
/// it in every variant: no body is accepted.
#[test]
fn shadowed_adjacent_tag_refuses_every_body() {
    let src = "struct Req { t: String, #[serde(flatten)] adj: Adjacent }";
    let (request, _) = views(src);
    assert_eq!(request["allOf"][1], serde_json::json!({"not": {}}));
}

/// The same for an internally tagged enum: its variants read the tag.
#[test]
fn shadowed_internal_tag_refuses_every_body() {
    let src = "struct Req { t: String, #[serde(flatten)] i: Internal }";
    let (request, _) = views(src);
    assert_eq!(request["allOf"][1], serde_json::json!({"not": {}}));
}

/// An own `c` field shadows the content key: the unit variant `U` never reads
/// it, so its branch stays (without `c`), while the payload variant `B`, which
/// needs the content, is dropped.
#[test]
fn shadowed_adjacent_content_drops_the_payload_variants() {
    let src = "#[serde(deny_unknown_fields)] struct Req { c: u8, #[serde(flatten)] adj: AdjUnit }";
    assert_eq!(branch_keys(src), vec![vec!["t".to_string()]]);
}

/// An optional enum is `None` when its variant fails: its branches keep every
/// variant. Under the outer deny only the keys it can take are counted (the
/// shadowed key is not listed).
#[test]
fn optional_enum_keeps_its_branches_for_a_shadowed_key() {
    // Open: the branches sit inside a `lenient` `anyOf`, so both keys appear.
    let open = "struct Req { A: u8, #[serde(flatten)] e: Option<Ext> }";
    let branches = serde_json::Value::Array(enum_branches(open)).to_string();
    assert!(branches.contains(r#""required":["A"]"#), "{branches}");
    assert!(branches.contains(r#""required":["B"]"#), "{branches}");
    let denied =
        "#[serde(deny_unknown_fields)] struct Req { A: u8, #[serde(flatten)] e: Option<Ext> }";
    assert_eq!(
        branch_keys(denied),
        vec![vec!["B".to_string()], Vec::<String>::new()],
        "exactly one listed key (B) or none"
    );
}

/// R84-P3-M2: an OPTIONAL taker whose key an earlier taker took keeps its
/// other keys: the taken key is only removed (`Option<Page>` is `None` when
/// `page` fails), so no `{not: {}}` joins the earlier taker's `page`.
#[rstest]
#[case::open(
    "struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] more: Option<Page> }"
)]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] page: TagPage, #[serde(flatten)] more: Option<Page> }"
)]
fn optional_taker_drops_a_key_an_earlier_taker_took(#[case] src: &str) {
    let json = request_property(src, "page").to_string();
    assert!(!json.contains("\"not\""), "{json}");
}

/// R84-P3-M3: a later taker REQUIRES `Bytes`, which the earlier enum lists. The
/// enum takes the first variant key, so a body holding only `Bytes` is refused
/// (the enum's `Bytes` branch needs another key). Both views.
#[rstest]
#[case::open("struct Req { #[serde(flatten)] data: DataOnly, #[serde(flatten)] other: Other }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] data: DataOnly, #[serde(flatten)] other: Other }"
)]
fn earlier_enum_branch_of_a_key_a_later_taker_requires_needs_another_key(#[case] src: &str) {
    let bytes = enum_branches(src)
        .into_iter()
        .find(|branch| branch["properties"]["Bytes"].is_object())
        .expect("the Bytes branch");
    assert_eq!(
        bytes["anyOf"],
        serde_json::json!([{"required": ["Text"]}]),
        "{src}"
    );
    // The `Text` branch is untouched: `Other` does not require `Text`.
    let text = enum_branches(src)
        .into_iter()
        .find(|branch| branch["properties"]["Text"].is_object())
        .expect("the Text branch");
    assert!(text.get("anyOf").is_none(), "{src}");
}

/// R84-P3-M3: an earlier enum whose only key a later taker requires can never
/// satisfy both: that branch is `{not: {}}`.
#[test]
fn earlier_enum_only_key_a_later_taker_requires_is_unsatisfiable() {
    let src = "struct Req { #[serde(flatten)] only: OnlyA, #[serde(flatten)] a: ANum }";
    assert!(
        enum_branches(src).contains(&serde_json::json!({"not": {}})),
        "{src}"
    );
}

/// R85-P3-1: the reverse order. An enum declared AFTER an earlier taker sees
/// that taker's keys gone (serde takes them first), so an enum whose only
/// variant key the taker took is unsatisfiable: the enum's member is
/// `{not: {}}`, both views' `{"A": 5}` refused.
#[test]
fn later_enum_only_key_an_earlier_taker_took_is_unsatisfiable() {
    let src = "struct Req { #[serde(flatten)] a: ANum, #[serde(flatten)] only: OnlyA }";
    let (request, _) = views(src);
    assert!(
        request["allOf"]
            .as_array()
            .is_some_and(|members| members.contains(&serde_json::json!({"not": {}}))),
        "{src}"
    );
}

/// R85-P3-1: a later enum keeps the variants an earlier taker did not take, and
/// its taken variant is gone from every branch and from the listed keys.
#[rstest]
#[case::open("struct Req { #[serde(flatten)] a: ANum, #[serde(flatten)] e: Ext }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] a: ANum, #[serde(flatten)] e: Ext }"
)]
fn later_enum_drops_the_variant_an_earlier_taker_took(#[case] src: &str) {
    let branches = enum_branches(src);
    assert!(
        branches
            .iter()
            .all(|branch| branch["properties"]["A"].is_null()),
        "{src}"
    );
    assert!(
        branches
            .iter()
            .any(|branch| branch["properties"]["B"].is_object()),
        "{src}"
    );
}

/// R84-P3-M4: a flattened struct declared BEFORE an enum always reads its own
/// keys first, so an enum's `tag` variant key does not make the struct's
/// required `tag` lenient (serde refuses `{"tag": "x"}`).
#[rstest]
#[case::open("struct Req { #[serde(flatten)] t: TagNum, #[serde(flatten)] e: TagOrOther }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] t: TagNum, #[serde(flatten)] e: TagOrOther }"
)]
fn taker_before_a_later_enum_keeps_a_strict_key(#[case] src: &str) {
    let json = request_property(src, "tag").to_string();
    assert!(!json.contains("anyOf"), "{json}");
    assert!(!json.contains("\"not\""), "{json}");
}

/// R87-P3-L1: a later LEAVING member REQUIRES `tag`, which the earlier enum
/// lists. The enum takes `tag` first, so the leaver never sees it: the `Tag`
/// branch needs another listed key too (`anyOf: [{required: [Other]}]`), as for a
/// later non-leaving taker (R84-P3-M3). Open and denied alike.
#[rstest]
#[case::open("struct Req { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaTag }"
)]
fn earlier_enum_branch_of_a_key_a_later_leaver_requires_needs_another_key(#[case] src: &str) {
    let tag = enum_branches(src)
        .into_iter()
        .find(|branch| branch["properties"]["tag"].is_object())
        .expect("the tag branch");
    assert_eq!(
        tag["anyOf"],
        serde_json::json!([{"required": ["Other"]}]),
        "{src}"
    );
}

/// R87-P3-M1: an own `kind` pins the key the referenced `KindNum` declares. The
/// member is merged, not referenced: a `$ref` would make the response's `kind`
/// unsatisfiable (`string` and `u8`), and the request view refuses the key
/// (serde matches the own field first, so the required `kind` never arrives).
#[test]
fn pinned_key_of_a_referenced_member_is_merged_not_referenced() {
    let src = "struct Ev { kind: String, #[serde(flatten)] num: KindNum }";
    let (request, response) = views(src);
    assert!(response.get("allOf").is_none(), "{response}");
    assert!(!request.to_string().contains("KindNum"), "{request}");
    assert!(!response.to_string().contains("KindNum"), "{response}");
}

/// R87-P3-M1: an own `kind` pins the key of a member whose `kind` is
/// `Option<u8>`. serde gives the key to the own field alone, so the request view
/// keeps the own `string` (no `$ref` that would also declare `u8`).
#[test]
fn pinned_key_of_an_optional_keyed_member_keeps_the_own_schema() {
    let src = "struct Ev { kind: String, #[serde(flatten)] opt: KindOpt }";
    assert_eq!(
        request_property(src, "kind"),
        serde_json::json!({"type": "string"}),
        "{src}"
    );
    let (request, _) = views(src);
    assert!(!request.to_string().contains("KindOpt"), "{request}");
}

/// R87-P3-M1: an earlier externally tagged enum lists `tag` (its `Tag` variant).
/// The later member declares `tag` too: serde's enum takes the key first, so the
/// member is merged and its `tag` stays lenient (`Option<String>` documents no
/// `$ref`, and the enum's branch is kept).
#[test]
fn later_member_sharing_an_earlier_enum_variant_key_is_merged() {
    let src = "struct Req { #[serde(flatten)] e: TagExt, #[serde(flatten)] m: MetaOpt }";
    let (request, _) = views(src);
    assert!(!request.to_string().contains("MetaOpt"), "{request}");
    // The merged `tag` stays lenient: no `$ref`, no `{not: {}}` refusal.
    let tag = request_property(src, "tag");
    assert!(!tag.is_null(), "{request}");
    let json = tag.to_string();
    assert!(!json.contains("$ref"), "{json}");
    assert!(!json.contains("\"not\""), "{json}");
    // The enum's own `Tag` branch survives the merge.
    let branch = enum_branches(src)
        .into_iter()
        .find(|branch| branch["properties"]["tag"].is_object())
        .expect("the tag branch");
    assert!(branch.get("anyOf").is_none(), "{branch}");
}

/// R96-P3-L1: an OPTIONAL externally tagged enum whose key `K` a later
/// non-optional taker REQUIRES. serde takes the enum's first variant key, so
/// the taker sees `K` only when the enum took another key: `{"K": 2}` is
/// refused (the enum takes `K`, `MK` misses it) and `{"A": 1, "K": 2}` is
/// accepted, open and denied alike (the denied view keeps the one-key rule,
/// with `K` as the key the taker needs).
#[rstest]
#[case::open("struct Req { #[serde(flatten)] e: Option<ExtAK>, #[serde(flatten)] m: MK }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] e: Option<ExtAK>, #[serde(flatten)] m: MK }"
)]
fn optional_enum_key_a_later_taker_requires_needs_another_key(#[case] src: &str) {
    assert!(!request_accepts(src, &serde_json::json!({"K": 2})), "{src}");
    assert!(
        request_accepts(src, &serde_json::json!({"A": 1, "K": 2})),
        "{src}"
    );
}

/// R96-P3-L1, denied view, with a third listed key: the optional enum takes
/// exactly one listed key, so `C` (listed, not required) beside the required
/// `K` is refused by the one-key rule, not by `additionalProperties`. serde
/// takes the first listed key (`A`, or `C` in `{"C":2,"K":3}`) and leaves any
/// other one to the outer `deny_unknown_fields`. `{"A":1}` alone is refused by
/// the taker.
#[test]
fn optional_enum_denied_takes_one_listed_key_besides_the_required_one() {
    let src = "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] e: Option<ExtAKC>, #[serde(flatten)] m: MK }";
    assert!(
        !request_accepts(src, &serde_json::json!({"A": 1, "C": 2, "K": 3})),
        "{src}"
    );
    assert!(
        request_accepts(src, &serde_json::json!({"A": 1, "K": 2})),
        "{src}"
    );
    assert!(
        request_accepts(src, &serde_json::json!({"C": 2, "K": 3})),
        "{src}"
    );
    assert!(!request_accepts(src, &serde_json::json!({"A": 1})), "{src}");
}

/// R96-P3-L1: an optional enum whose ONLY variant key is the one a later taker
/// requires can never be satisfied: serde gives the key to the enum, so the
/// taker misses it. Every body is refused, open and denied alike.
#[rstest]
#[case::open("struct Req { #[serde(flatten)] e: Option<OneK>, #[serde(flatten)] m: MK }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] e: Option<OneK>, #[serde(flatten)] m: MK }"
)]
fn optional_enum_whose_only_key_a_later_taker_requires_refuses_every_body(#[case] src: &str) {
    assert!(!request_accepts(src, &serde_json::json!({"K": 2})), "{src}");
    assert!(!request_accepts(src, &serde_json::json!({})), "{src}");
}

/// R97-P3-L1: an OPTIONAL adjacently tagged enum whose tag `type` a later
/// non-optional taker REQUIRES. serde's adjacent enum takes `type` (and its
/// content) whole, so the taker never sees `type`: every body is refused, open
/// and denied alike (serde-proven in `flatten_request_fidelity_r97.rs`). The
/// enum's payload keys are not documented either, since no body can use them.
#[rstest]
#[case::open("struct Req { #[serde(flatten)] e: Option<AdjOpt>, #[serde(flatten)] m: TypeReq }")]
#[case::denied(
    "#[serde(deny_unknown_fields)] struct Req { #[serde(flatten)] e: Option<AdjOpt>, #[serde(flatten)] m: TypeReq }"
)]
fn optional_adjacent_enum_whose_tag_a_later_taker_requires_refuses_every_body(#[case] src: &str) {
    for body in [
        serde_json::json!({"type": "A", "data": 1}),
        serde_json::json!({"type": "B", "data": "x"}),
        serde_json::json!({"type": "x"}),
        serde_json::json!({"data": 1}),
        serde_json::json!({}),
    ] {
        assert!(!request_accepts(src, &body), "{src} {body}");
    }
    assert_eq!(
        request_property(src, "data"),
        serde_json::Value::Null,
        "{src}"
    );
}

/// R98-P3-L2: an internally tagged enum borrows its buffered entries (serde's
/// `deserialize_any` path, FlatMapAccess), so a later required `t` still sees
/// the tag: serde accepts `{"t":"A","x":1}` and the request view must too.
#[test]
fn internal_tag_still_satisfies_a_later_required_taker() {
    let src = "struct Req { #[serde(flatten)] i: Internal, #[serde(flatten)] r: TReq }";
    assert!(request_accepts(src, &serde_json::json!({"t": "A", "x": 1})));
    assert!(request_accepts(
        src,
        &serde_json::json!({"t": "B", "y": "s"})
    ));
}
