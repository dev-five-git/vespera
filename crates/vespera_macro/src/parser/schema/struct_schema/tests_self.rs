//! `Self` in a `#[derive(Schema)]` field names the item itself: a `$ref` to
//! its component (or to its own generic instance), never an unknown `{}`
//! (sidecar of `struct_schema`; `use super::*` semantics preserved).

use std::collections::{HashMap, HashSet};

use super::*;
use crate::parser::schema::enum_schema::parse_enum_to_schema;

/// The schema of `src` (a struct) with its own component known, and the
/// generated `$ref` of a field's `items` / the field itself as JSON.
fn struct_props(src: &str, name: &str) -> serde_json::Value {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known: HashSet<String> = HashSet::from([name.to_string()]);
    let definitions: HashMap<String, String> = HashMap::from([(name.to_string(), src.to_string())]);
    let schema = parse_struct_to_schema(&item, &known, &definitions);
    serde_json::to_value(schema.properties.expect("properties")).unwrap()
}

#[test]
fn self_in_a_vec_is_a_ref_to_the_struct() {
    let props = struct_props("struct Tree { value: u32, children: Vec<Self> }", "Tree");
    assert_eq!(
        props["children"]["items"],
        serde_json::json!({"$ref": "#/components/schemas/Tree"}),
        "{props}"
    );
}

#[test]
fn self_inside_option_box_is_a_ref_to_the_struct() {
    let props = struct_props("struct Node { next: Option<Box<Self>> }", "Node");
    // An `Option` is nullable: its `$ref` is the first `anyOf` member.
    assert_eq!(
        props["next"]["anyOf"][0],
        serde_json::json!({"$ref": "#/components/schemas/Node"}),
        "{props}"
    );
}

#[test]
fn self_names_the_item_under_its_own_component_name() {
    // `Self` written in a struct renamed by `#[schema(name)]` refers to the
    // renamed component (the Rust ident is an alias of it).
    let src = r#"#[schema(name = "Branch")] struct Tree { children: Vec<Self> }"#;
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known: HashSet<String> = HashSet::from(["Branch".to_string(), "Tree".to_string()]);
    let definitions: HashMap<String, String> = HashMap::from([
        ("Branch".to_string(), src.to_string()),
        ("Tree".to_string(), src.to_string()),
    ]);
    let schema = parse_struct_to_schema(&item, &known, &definitions);
    let props = serde_json::to_value(schema.properties.expect("properties")).unwrap();
    assert_eq!(
        props["children"]["items"],
        serde_json::json!({"$ref": "#/components/schemas/Branch"}),
        "{props}"
    );
}

#[test]
fn self_in_a_generic_struct_refers_back_to_its_own_definition() {
    let props = struct_props("struct Tree<T> { value: T, children: Vec<Self> }", "Tree");
    assert_eq!(
        props["children"]["items"],
        serde_json::json!({"$ref": "#/components/schemas/Tree"}),
        "{props}"
    );
}

#[test]
fn self_in_an_enum_variant_is_a_ref_to_the_enum() {
    let src = "enum Expr { Leaf(u32), Sum(Vec<Self>) }";
    let item: syn::ItemEnum = syn::parse_str(src).unwrap();
    let known: HashSet<String> = HashSet::from(["Expr".to_string()]);
    let definitions: HashMap<String, String> =
        HashMap::from([("Expr".to_string(), src.to_string())]);
    let schema = parse_enum_to_schema(&item, &known, &definitions);
    let rendered = serde_json::to_string(&schema).unwrap();
    assert!(
        rendered.contains(r##"{"$ref":"#/components/schemas/Expr"}"##)
            && !rendered.contains("Self"),
        "{rendered}"
    );
}

// `value_type` names the documented type, so a `Self` in it is the item's own
// `$ref` too (the module doc: every `Self` in a field's schema).
#[test]
fn self_in_a_value_type_is_a_ref_to_the_struct() {
    let props = struct_props(
        "struct Node { #[schema(value_type = Vec<Self>)] children: Vec<Node> }",
        "Node",
    );
    assert_eq!(
        props["children"]["items"],
        serde_json::json!({"$ref": "#/components/schemas/Node"}),
        "{props}"
    );
}

#[test]
fn self_in_an_enum_variant_value_type_is_a_ref_to_the_enum() {
    let src = "enum Expr { Leaf(u32), Sum { #[schema(value_type = Vec<Self>)] items: Vec<Expr> } }";
    let item: syn::ItemEnum = syn::parse_str(src).unwrap();
    let known: HashSet<String> = HashSet::from(["Expr".to_string()]);
    let definitions: HashMap<String, String> =
        HashMap::from([("Expr".to_string(), src.to_string())]);
    let schema = parse_enum_to_schema(&item, &known, &definitions);
    let rendered = serde_json::to_string(&schema).unwrap();
    assert!(
        rendered.contains(r##"{"$ref":"#/components/schemas/Expr"}"##)
            && !rendered.contains("Self"),
        "{rendered}"
    );
}
