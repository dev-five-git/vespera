//! A qualified projection of the conversion, as a sidecar of `conversion`
//! (`use super::*` semantics).

use super::*;

/// A qualified projection (`<Vec<Entry> as IntoIterator>::Item`) names an
/// associated type, never the same-named component: any value (`{}`).
#[test]
fn qualified_projection_is_any_value_not_a_same_named_component() {
    let known = HashSet::from(["Item".to_string()]);
    let ty: Type = syn::parse_str("<Vec<Entry> as IntoIterator>::Item").unwrap();
    let schema_ref = parse_type_to_schema_ref(&ty, &known, &HashMap::<String, String>::new());
    assert_eq!(
        serde_json::to_value(&schema_ref).unwrap(),
        serde_json::json!({})
    );
}
