//! Which fields the default pass looks at, what it looks up for them, and the
//! views of a struct with its defaults in place.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
};

use rstest::rstest;
use serde_json::{Value, json};
use vespera_core::schema::{Reference, Schema, SchemaRef};

use super::*;
use crate::parser::{
    extract_default, parse_struct_to_schema, schema::request_view::with_request_view,
};

/// Every attribute one of the readers takes a default from is looked at; the
/// other way round the walk may only be spared.
#[rstest]
#[case::bare(syn::parse_quote!(#[serde(default)]), true)]
#[case::function(syn::parse_quote!(#[serde(rename = "a", default = "f")]), true)]
#[case::literal(syn::parse_quote!(#[schema(minimum = 1, default = "1")]), true)]
#[case::raw(syn::parse_quote!(#[serde(r#default)]), true)]
#[case::unreadable_list(syn::parse_quote!(#[serde(rename = , default)]), true)]
#[case::unreadable_group(syn::parse_quote!(#[serde(x = (a, default = "f"))]), true)]
#[case::rename(syn::parse_quote!(#[serde(rename = "default")]), false)]
#[case::longer_name(syn::parse_quote!(#[schema(default_response)]), false)]
#[case::no_list(syn::parse_quote!(#[schema = "default"]), false)]
#[case::other_attribute(syn::parse_quote!(#[garde(default)]), false)]
fn an_attribute_that_may_name_a_default(#[case] attribute: syn::Attribute, #[case] looked: bool) {
    assert_eq!(may_name_default(&attribute), looked);
    let attributes = [attribute];
    let read = extract_default(&attributes).is_some()
        || extract_schema_default_attr(&attributes).is_some();
    assert!(looked || !read);
}

/// The place of a struct is found through its source files: only a field that
/// takes its type's default asks what that is.
#[rstest]
#[case::types_default("struct S { #[serde(default)] a: u8, #[serde(default)] b: u8 }", 2)]
#[case::absent_key("struct S { #[serde(default)] a: Option<Option<u8>> }", 0)]
#[case::read_by_nobody("struct S { #[schema(other(default))] a: u8 }", 0)]
#[case::other(
    "struct S { #[serde(default = \"f\")] a: u8, #[schema(default = \"1\")] b: u8, c: u8 }",
    0
)]
fn a_types_default_is_looked_up_on_demand(#[case] src: &str, #[case] lookups: usize) {
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let mut schema = Schema::object();
    let asked = Cell::new(0);
    let type_default = |_: &syn::Type| {
        asked.set(asked.get() + 1);
        None
    };
    let stored = BTreeMap::from([("c".to_string(), json!(1))]);
    process_default_functions_in(
        &item,
        None,
        &mut schema,
        &stored,
        SerdeSide::Serialize,
        &type_default,
    );
    assert_eq!(asked.get(), lookups);
}

/// A key has the default of the field serde reads or writes under it: not the
/// one of a field of that name that this view leaves out, or that is flattened
/// (its own keys are others).
#[rstest]
#[case::read_only_beside_write_only(
    r#"#[serde(rename = "a", skip_serializing)] i: bool,
       #[serde(rename = "a", skip_deserializing, default = "make")] o: String"#,
    (json!({"type": "boolean"}), true),
    (json!({"type": "string", "default": "stored", "readOnly": true}), true)
)]
#[case::optional_write_only(
    r#"#[serde(rename = "a", skip_serializing, default)] i: bool,
       #[serde(rename = "a", skip_deserializing)] out: String"#,
    (json!({"type": "boolean", "default": false}), false),
    (json!({"type": "string", "readOnly": true}), true)
)]
#[case::flattened(
    r#"#[serde(flatten, default)] a: HashMap<String, u8>, #[serde(rename = "a")] b: bool"#,
    (json!({"type": "boolean"}), true),
    (json!({"type": "boolean"}), true)
)]
#[case::two_of_one_name(
    r#"#[serde(rename = "a")] first: bool, #[serde(rename = "a", default)] last: Last"#,
    (json!({"type": "boolean"}), true),
    (json!({}), true)
)]
fn a_key_has_the_default_of_its_own_field(
    #[case] fields: &str,
    #[case] request: (Value, bool),
    #[case] response: (Value, bool),
) {
    let stored = BTreeMap::from([("o".to_string(), json!("stored"))]);
    let views = views(fields, None, &stored);
    assert_eq!(views.map(|view| key_of(view, "a")), [request, response]);
}

/// A key serde fills in is none a request must have, whatever its value is
/// found to be. A response has it always.
#[rstest]
#[case::unknown_value(r#"#[serde(default = "complex")] a: Vec<String>"#, None)]
#[case::types_default("#[serde(default)] a: Vec<String>", Some(json!([])))]
#[case::function(r#"#[serde(default = "sort")] a: String"#, Some(json!("asc")))]
#[case::stored(r#"#[serde(default = "elsewhere")] stored: String"#, Some(json!("s")))]
fn a_request_may_leave_a_default_out(#[case] field: &str, #[case] default: Option<Value>) {
    let file = r#"fn complex() -> Vec<String> { compute() }
        fn sort() -> String { "asc".to_string() }"#;
    let file: syn::File = syn::parse_str(file).unwrap();
    let stored = BTreeMap::from([("stored".to_string(), json!("s"))]);
    let key = if field.contains("stored") {
        "stored"
    } else {
        "a"
    };
    let views = views(&format!("name: String, {field}"), Some(&file), &stored);
    assert_eq!(views[0].required.as_deref(), Some(&["name".to_owned()][..]));
    let both = ["name", key].map(ToOwned::to_owned);
    assert_eq!(views[1].required.as_deref(), Some(&both[..]));
    for view in views {
        let (schema, _) = key_of(view, key);
        assert_eq!(schema.get("default"), default.as_ref());
    }
}

/// The `None` serde fills a missing key with is no default of a request that
/// garde refuses for it (`#[garde(required)]`), a `Some` is.
#[rstest]
#[case::types_default("default", None, None, true)]
#[case::function_of_none("default = \"f\"", Some(json!(null)), None, false)]
#[case::function_of_some("default = \"f\"", Some(json!(7)), Some(json!(7)), false)]
fn a_none_garde_refuses_is_no_default(
    #[case] serde: &str,
    #[case] stored: Option<Value>,
    #[case] request: Option<Value>,
    #[case] required: bool,
) {
    let field = format!("#[serde({serde})] #[garde(required)] a: Option<u8>");
    let response = stored.clone().unwrap_or(Value::Null);
    let stored = stored.map(|value| ("a".to_string(), value));
    let views = views(&field, None, &stored.into_iter().collect());
    let [asked, answered] = views.map(|view| key_of(view, "a"));
    assert_eq!(
        (asked.0.get("default"), asked.1),
        (request.as_ref(), required)
    );
    assert_eq!(
        (answered.0.get("default"), answered.1),
        (Some(&response), true)
    );
}

/// A codec or a `value_type` may give a key another type than its field has: no
/// default is documented then, for what the wire makes of the Rust value is not
/// known (`"type": "string", "default": []`). One the field names itself is.
#[rstest]
#[case::array_as_text("default, with = \"hex\"", "value_type = String", "Vec<u8>", None)]
#[case::text_as_number("default", "value_type = f64", "Decimal", None)]
#[case::object_as_text("default", "value_type = String", "HashMap<String, u8>", None)]
#[case::from_a_function("default = \"f\"", "value_type = String", "Vec<u8>", None)]
#[case::of_the_type("default", "value_type = Vec<String>", "Vec<u8>", Some(json!([])))]
#[case::number_as_text("default", "value_type = String", "u8", Some(json!("0")))]
#[case::none("default", "value_type = Option<String>", "Option<u8>", Some(json!(null)))]
#[case::named("default", "value_type = String, default = \"00\"", "Vec<u8>", Some(json!("00")))]
fn a_default_is_of_the_documented_type(
    #[case] serde: &str,
    #[case] schema: &str,
    #[case] ty: &str,
    #[case] expected: Option<Value>,
) {
    let field = format!("#[serde({serde})] #[schema({schema})] a: {ty}");
    let stored = if serde.contains("= \"f\"") {
        BTreeMap::from([("a".to_string(), json!([1, 2]))])
    } else {
        BTreeMap::new()
    };
    for view in views(&field, None, &stored) {
        assert_eq!(key_of(view, "a").0.get("default"), expected.as_ref());
    }
}

/// What a `$ref` stands for is not looked up: its default is documented.
#[test]
fn a_reference_takes_the_default_it_is_given() {
    let reference = SchemaRef::Ref(Reference::schema("Status"));
    assert!(is_of_documented_type(Some(&reference), &json!("active")));
}

/// The request and the response view of a struct of these `fields`, with the
/// defaults of its keys.
fn views(fields: &str, file: Option<&syn::File>, stored: &BTreeMap<String, Value>) -> [Schema; 2] {
    let source = format!("#[derive(Serialize)] struct S {{ {fields} }}");
    let item: syn::ItemStruct = syn::parse_str(&source).unwrap();
    let known = HashSet::<&str>::new();
    let definitions = HashMap::<&str, &str>::new();
    let view = |side| {
        let mut schema = parse_struct_to_schema(&item, &known, &definitions);
        process_default_functions_for(&item, file, &mut schema, stored, side, &[]);
        schema
    };
    [
        with_request_view(|| view(SerdeSide::Deserialize)),
        view(SerdeSide::Serialize),
    ]
}

/// The property `key` of the object `schema` holds, and whether it is required.
fn key_of(mut schema: Schema, key: &str) -> (Value, bool) {
    let object = field_bearing_schema_mut(&mut schema).unwrap();
    let property = serde_json::to_value(&object.properties.as_ref().unwrap()[key]).unwrap();
    let required = object.required.iter().flatten().any(|name| name == key);
    (property, required)
}
