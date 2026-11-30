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

/// The schema of `use_site` (a generic instance of the definition `defs`).
fn instance_schema(
    use_site: &str,
    known: &HashSet<String>,
    defs: &HashMap<String, String>,
) -> Schema {
    let ty: Type = syn::parse_str(use_site).unwrap();
    match parse_type_to_schema_ref(&ty, known, defs) {
        SchemaRef::Inline(schema) => *schema,
        SchemaRef::Ref(reference) => panic!("expected an inline schema: {reference:?}"),
    }
}

/// A raw type parameter (`struct W<r#T> { a: T }`) is substituted for the
/// plain `T` its body spells: `W<u8>` documents `a` as `uint8`, never `{}`.
#[test]
fn raw_type_parameter_is_substituted_for_its_plain_use() {
    let known: HashSet<String> = HashSet::from(["W".to_string()]);
    let defs = HashMap::from([("W".to_string(), "struct W<r#T> { a: T }".to_string())]);
    let schema = instance_schema("W<u8>", &known, &defs);
    let properties = schema.properties.expect("the struct's fields");
    let field = serde_json::to_value(&properties["a"]).unwrap();
    let expected = parse_type_to_schema_ref(&syn::parse_str("u8").unwrap(), &known, &defs);
    assert_eq!(field, serde_json::to_value(expected).unwrap(), "{field}");
}

/// A raw const parameter (`struct B<const r#N: usize> { d: [u8; N] }`) pins
/// the array length of `B<4>` like its plain spelling does.
#[test]
fn raw_const_parameter_pins_the_inlined_array_length() {
    let known: HashSet<String> = HashSet::from(["B".to_string()]);
    let defs = HashMap::from([(
        "B".to_string(),
        "struct B<const r#N: usize> { d: [u8; N] }".to_string(),
    )]);
    let schema = instance_schema("B<4>", &known, &defs);
    let properties = schema.properties.expect("the struct's fields");
    let SchemaRef::Inline(data) = &properties["d"] else {
        panic!("the array is inline");
    };
    assert_eq!(data.min_items, Some(4));
    assert_eq!(data.max_items, Some(4));
}

/// A raw use site of a const parameter (`[u8; r#N]`) is the parameter: the
/// instantiation `B<4>` pins the array length to four, as the plain `[u8; N]`
/// does, instead of leaving the array unbounded.
#[test]
fn raw_const_parameter_use_site_pins_the_array_length() {
    let known: HashSet<String> = ["B"].into_iter().map(String::from).collect();
    let defs = HashMap::from([(
        "B".to_string(),
        "struct B<const N: usize> { d: [u8; r#N] }".to_string(),
    )]);
    let ty: Type = syn::parse_str("B<4>").unwrap();
    let SchemaRef::Inline(schema) = parse_type_to_schema_ref(&ty, &known, &defs) else {
        panic!("B<4> is inlined");
    };
    let properties = schema.properties.expect("the struct's fields");
    let SchemaRef::Inline(array) = &properties["d"] else {
        panic!("the array is inline");
    };
    assert_eq!(array.min_items, Some(4));
    assert_eq!(array.max_items, Some(4));
}
