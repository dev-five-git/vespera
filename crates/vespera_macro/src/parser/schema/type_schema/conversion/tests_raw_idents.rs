//! Raw-identifier spellings (`r#serde_json::Map`, `r#chrono::Duration`,
//! `r#std::time::Duration`) name the same crate as the plain spelling, so they
//! document the same shape (sidecar of `conversion`; `use super::*` semantics
//! preserved).

use rstest::rstest;

use super::*;

/// The `plain` path with its first segment written as a raw identifier.
fn raw_first_segment(plain: &str) -> String {
    format!("r#{plain}")
}

/// A raw-identifier crate root documents the schema its plain spelling does,
/// never the any-value `{}` a crate it cannot tell apart would get.
#[rstest]
#[case::serde_json_map("serde_json::Map<String, u8>")]
#[case::std_duration("std::time::Duration")]
#[case::chrono_duration("chrono::Duration")]
fn raw_crate_root_documents_the_plain_shape(#[case] plain: &str) {
    let known: HashSet<String> = HashSet::new();
    let defs: HashMap<String, String> = HashMap::new();
    let raw = raw_first_segment(plain);
    let plain_ty: Type = syn::parse_str(plain).unwrap();
    let raw_ty: Type = syn::parse_str(&raw).unwrap();
    let expected =
        serde_json::to_value(parse_type_to_schema_ref(&plain_ty, &known, &defs)).unwrap();
    let actual = serde_json::to_value(parse_type_to_schema_ref(&raw_ty, &known, &defs)).unwrap();
    assert_ne!(expected, serde_json::json!({}), "{plain}: {expected}");
    assert_eq!(actual, expected, "{raw}");
}
