//! The real serde behaviour of a leaving flattened member (`Lean`, which owns
//! the flattened `Audit`) under an outer `deny_unknown_fields`, next to an
//! earlier flattened `TagPage` that takes `tag` (R91-3B-L3). The schema side is
//! pinned by the request-view assertions of `leaver_does_not_see_a_key_taken_earlier`
//! in `vespera_macro`'s `struct_schema/flatten/tests_leaving.rs`: each body the
//! request schema refuses must be refused by serde_json too, and the optional
//! leaver accepts `{tag, page}` alone while the required one does not.

use serde::Deserialize;

#[derive(Deserialize)]
#[allow(dead_code)]
struct Audit {
    by: String,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct TagPage {
    tag: String,
    page: u32,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct Lean {
    tag: Option<String>,
    #[serde(flatten)]
    audit: Audit,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct RequiredLeaver {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    lean: Lean,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OptionalLeaver {
    #[serde(flatten)]
    page: TagPage,
    #[serde(flatten)]
    lean: Option<Lean>,
}

#[test]
fn required_leaver_under_outer_deny_refuses_the_leavers_own_by_key() {
    assert!(serde_json::from_str::<RequiredLeaver>(r#"{"tag":"x","page":1}"#).is_err());
    assert!(serde_json::from_str::<RequiredLeaver>(r#"{"tag":"x","page":1,"by":"me"}"#).is_err());
}

#[test]
fn optional_leaver_under_outer_deny_accepts_tag_and_page_alone_but_refuses_by() {
    assert!(serde_json::from_str::<OptionalLeaver>(r#"{"tag":"x","page":1}"#).is_ok());
    assert!(serde_json::from_str::<OptionalLeaver>(r#"{"tag":"x","page":1,"by":"me"}"#).is_err());
}
