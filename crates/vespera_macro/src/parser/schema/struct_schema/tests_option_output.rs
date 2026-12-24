//! How an `Option` field is written: serde writes `None` as `null` (the
//! response view requires the key, with a nullable schema) unless
//! `skip_serializing_if = "Option::is_none"` leaves it out — then the output
//! never holds `null`, and the response view documents the `Some` value as
//! an optional property. The request view accepts `null` either way.

use rstest::rstest;
use serde_json::{Value, json};

use super::*;
use crate::parser::schema::request_view::with_request_view;

/// `(property x, required)` of `struct S { <field> }` in one view.
fn view(field: &str, request: bool) -> (Value, Value) {
    let known = HashSet::from(["User".to_string()]);
    let defs = HashMap::from([("User".to_string(), "struct User { id: u8 }".to_string())]);
    let item: syn::ItemStruct = syn::parse_str(&format!("struct S {{ {field} }}")).unwrap();
    let build = || parse_struct_to_schema(&item, &known, &defs);
    let schema = serde_json::to_value(if request {
        with_request_view(build)
    } else {
        build()
    })
    .unwrap();
    (
        schema["properties"]["x"].clone(),
        schema["required"].clone(),
    )
}

const SKIP_NONE: &str = r#"#[serde(skip_serializing_if = "Option::is_none")]"#;

#[rstest]
#[case::plain("x: Option<String>", json!({"type": ["string", "null"]}), json!(["x"]))]
#[case::skip_none(
    &format!("{SKIP_NONE} x: Option<String>"),
    json!({"type": "string"}),
    Value::Null
)]
#[case::skip_none_std_path(
    r#"#[serde(skip_serializing_if = "std::option::Option::is_none")] x: Option<u8>"#,
    json!({"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255}),
    Value::Null
)]
// `Some(None)` is still written as `null`.
#[case::skip_none_double_option(
    &format!("{SKIP_NONE} x: Option<Option<String>>"),
    json!({"type": ["string", "null"]}),
    Value::Null
)]
#[case::skip_none_ref(
    &format!("{SKIP_NONE} x: Option<User>"),
    json!({"$ref": "#/components/schemas/User"}),
    Value::Null
)]
#[case::skip_none_value_type(
    &format!("{SKIP_NONE} #[schema(value_type = Option<i64>)] x: Option<String>"),
    json!({"type": "integer", "format": "int64"}),
    Value::Null
)]
// A `value_type` that is no `Option` documents itself.
#[case::skip_none_plain_value_type(
    &format!("{SKIP_NONE} #[schema(value_type = i64)] x: Option<String>"),
    json!({"type": "integer", "format": "int64"}),
    Value::Null
)]
// Another predicate may still let a `None` through as `null`.
#[case::other_predicate(
    r#"#[serde(skip_serializing_if = "is_hidden")] x: Option<String>"#,
    json!({"type": ["string", "null"]}),
    Value::Null
)]
// Not an `Option`: the predicate only makes the key optional.
#[case::skip_none_non_option(
    &format!("{SKIP_NONE} x: String"),
    json!({"type": "string"}),
    Value::Null
)]
fn response_view(#[case] field: &str, #[case] schema: Value, #[case] required: Value) {
    assert_eq!(view(field, false), (schema, required), "{field}");
}

/// A tuple struct's skipped `Option` position is omitted by serde when `None`
/// (the later positions move left), so its response slot documents only the
/// `Some` value: no `null` in `prefixItems[1]`, which holds the position or
/// the `u32` that moves into it.
#[test]
fn tuple_skip_none_position_documents_some_only() {
    let item: syn::ItemStruct =
        syn::parse_str(&format!("struct P(u8, {SKIP_NONE} Option<u16>, u32);")).unwrap();
    let schema = serde_json::to_value(parse_struct_to_schema(
        &item,
        &HashSet::<String>::new(),
        &HashMap::<String, String>::new(),
    ))
    .unwrap();
    let slot = &schema["prefixItems"][1];
    assert!(!slot.to_string().contains("null"), "{slot}");
    // The slot holds the `Some` `u16` and the `u32` that moves into it.
    let formats: Vec<&str> = slot["anyOf"]
        .as_array()
        .unwrap_or_else(|| panic!("{slot}"))
        .iter()
        .filter_map(|branch| branch["format"].as_str())
        .collect();
    assert_eq!(formats, ["uint16", "uint32"], "{slot}");
}

/// The request view reads `null` for any `Option`, predicate or not.
#[rstest]
#[case::plain("x: Option<String>")]
#[case::skip_none(&format!("{SKIP_NONE} x: Option<String>"))]
fn request_view_stays_nullable(#[case] field: &str) {
    assert_eq!(
        view(field, true),
        (json!({"type": ["string", "null"]}), Value::Null),
        "{field}"
    );
}

/// `#[garde(required)]`: a request without the key, or with a `null` in it, is
/// refused, whatever fills the key in, unless that may be a `Some`. The view of
/// a response is the one of the field without the rule.
#[rstest]
#[case::plain("", "Option<String>", json!({"type": "string"}), true)]
#[case::in_parentheses("", "(Option<String>)", json!({"type": "string"}), true)]
#[case::reference("", "Option<User>", json!({"$ref": "#/components/schemas/User"}), true)]
#[case::skip_none(SKIP_NONE, "Option<String>", json!({"type": "string"}), true)]
#[case::default_none("#[serde(default)]", "Option<String>", json!({"type": "string"}), true)]
#[case::form_default("#[form_data(default)]", "Option<String>", json!({"type": "string"}), true)]
#[case::default_function(r#"#[serde(default = "name")]"#, "Option<String>", json!({"type": "string"}), false)]
#[case::rule_of_the_value(
    "#[garde(inner(length(chars, min = 2)))]",
    "Option<String>",
    json!({"type": "string", "minLength": 2}),
    true
)]
#[case::rule_of_the_list(
    "#[garde(inner(length(min = 1), inner(length(chars, max = 9))))]",
    "Option<Vec<String>>",
    json!({"type": "array", "items": {"type": "string", "maxLength": 9}, "minItems": 1}),
    true
)]
#[case::value_type("#[schema(value_type = Option<u8>)]", "Option<String>", json!({
    "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255
}), true)]
#[case::any("#[schema(any)]", "Option<String>", json!({}), true)]
// What the function makes of a `null` is not known, but it is not asked for a
// missing key.
#[case::own_function(
    r#"#[serde(deserialize_with = "trimmed")]"#,
    "Option<String>",
    json!({"type": ["string", "null"]}),
    true
)]
#[case::own_function_and_default(
    r#"#[serde(default, deserialize_with = "trimmed")]"#,
    "Option<String>",
    json!({"type": ["string", "null"]}),
    true
)]
// garde has the rule for an `Option` alone: one a pointer holds has it not.
#[case::no_option("", "Box<Option<String>>", json!({"type": ["string", "null"]}), false)]
fn a_required_option_is_asked_for_in_requests(
    #[case] attrs: &str,
    #[case] ty: &str,
    #[case] schema: Value,
    #[case] asked_for: bool,
) {
    let field = format!("{attrs} x: {ty}");
    let ruled = format!("#[garde(required)] {field}");
    let required = if asked_for { json!(["x"]) } else { Value::Null };
    assert_eq!(view(&ruled, true), (schema, required), "{field}");
    assert_eq!(view(&ruled, false), view(&field, false), "{field}");
}

/// A container default may be a `Some`: the key may be missing, and holds no
/// `null`. Each name of an aliased field is asked for as the field is.
#[test]
fn a_required_option_of_a_container_default_or_with_an_alias() {
    let view = |item: &str| {
        let item = syn::parse_str(item).unwrap();
        let build = || {
            parse_struct_to_schema(
                &item,
                &HashSet::<&str>::new(),
                &HashMap::<&str, &str>::new(),
            )
        };
        serde_json::to_value(with_request_view(build)).unwrap()
    };
    let text = json!({"type": "string"});
    let default = view("#[serde(default)] struct S { #[garde(required)] x: Option<String> }");
    assert_eq!(default["properties"]["x"], text);
    assert_eq!(default["required"], Value::Null);
    let alias = r#"struct S { #[serde(alias = "y")] #[garde(required)] x: Option<String> }"#;
    let alias = view(alias);
    assert_eq!(alias["properties"], json!({"x": text, "y": text}));
    let one_of = json!([{"required": ["x"]}, {"required": ["y"]}]);
    assert_eq!(alias["allOf"][0]["oneOf"], one_of, "{alias}");
}

/// The same for a position of a tuple, a newtype, and the payload of a variant,
/// whose content key serde fills in as it does a field.
#[rstest]
#[case::position("struct S(u8, #[garde(required)] Option<bool>);", "/prefixItems/1")]
#[case::newtype("struct S(#[garde(required)] Option<bool>);", "")]
#[case::transparent(
    "#[serde(transparent)] struct S { #[garde(required)] x: Option<bool> }",
    ""
)]
#[case::payload(
    "enum S { V(#[garde(required)] Option<bool>) }",
    "/oneOf/0/properties/V"
)]
#[case::content(
    r#"#[serde(tag = "t", content = "c")] enum S { V(#[garde(required)] Option<bool>) }"#,
    "/oneOf/0/properties/c"
)]
#[case::field(
    "enum S { V { #[garde(required)] x: Option<bool> } }",
    "/oneOf/0/properties/V/properties/x"
)]
fn a_required_position_is_asked_for_in_requests(#[case] item: &str, #[case] at: &str) {
    let (known, defs) = (HashSet::<&str>::new(), HashMap::<&str, &str>::new());
    let build = |item: &str| {
        let schema = match syn::parse_str(item).unwrap() {
            syn::Item::Struct(item) => parse_struct_to_schema(&item, &known, &defs),
            syn::Item::Enum(item) => {
                crate::parser::schema::parse_enum_to_schema(&item, &known, &defs)
            }
            _ => unreachable!(),
        };
        serde_json::to_value(schema).unwrap()
    };
    let request = with_request_view(|| build(item));
    assert_eq!(
        request.pointer(at),
        Some(&json!({"type": "boolean"})),
        "{request}"
    );
    let response = build(item);
    assert_eq!(response, build(&item.replace("#[garde(required)] ", "")));
    assert_eq!(
        response.pointer(at).unwrap()["type"],
        json!(["boolean", "null"])
    );
    if item.contains("content") {
        assert_eq!(request["oneOf"][0]["required"], json!(["t", "c"]));
    }
}

/// A flattened `Option` is `None` when its keys do not make the member.
#[test]
fn a_required_flattened_option_requires_the_keys_of_its_member() {
    let known = HashSet::from(["User"]);
    let defs = HashMap::from([("User", "struct User { id: u8 }")]);
    let item = "struct S { #[serde(flatten)] #[garde(required)] x: Option<User> }";
    let build = |item: &str| {
        serde_json::to_value(parse_struct_to_schema(
            &syn::parse_str(item).unwrap(),
            &known,
            &defs,
        ))
        .unwrap()
    };
    let member = build("struct S { #[serde(flatten)] x: User }");
    assert_eq!(with_request_view(|| build(item)), member);
    assert_ne!(build(item), member);
}

/// A `$t:ty` fragment (`Type::Group`) around the type.
fn invisible(ty: &str) -> syn::Type {
    syn::Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(syn::parse_str(ty).unwrap()),
    })
}

/// `(property x, required)` of the response view of `item`.
fn response_x(item: &syn::ItemStruct) -> (Value, Value) {
    let schema = serde_json::to_value(parse_struct_to_schema(
        item,
        &HashSet::<String>::new(),
        &HashMap::<String, String>::new(),
    ))
    .unwrap();
    (
        schema["properties"]["x"].clone(),
        schema["required"].clone(),
    )
}

/// Round 44: the `Some` value of a `skip_serializing_if` `Option` is looked
/// through a `(T)` / `$t:ty` wrapper too, as the `Option` itself is: the
/// response view documents `String` (not a nullable one) and no `null` key.
#[rstest]
#[case::parenthesized(syn::parse_str::<syn::Type>("(Option<String>)").unwrap())]
#[case::invisible_group(invisible("Option<String>"))]
fn skip_none_through_a_group_documents_some_only(#[case] ty: syn::Type) {
    let item: syn::ItemStruct = syn::parse_quote! {
        struct S {
            #[serde(skip_serializing_if = "Option::is_none")]
            x: #ty
        }
    };
    assert_eq!(response_x(&item), (json!({"type": "string"}), Value::Null));
}

/// What such a field writes is the list, so an `inner(..)` rule is about the
/// value in the `Option`, not about the items of the list.
#[test]
fn a_rule_of_the_some_value_is_one_of_what_is_written() {
    let item = syn::parse_quote! {
        struct S {
            #[serde(skip_serializing_if = "Option::is_none")]
            #[garde(inner(length(min = 1)))]
            x: Option<Vec<String>>
        }
    };
    let list = json!({"type": "array", "items": {"type": "string"}, "minItems": 1});
    assert_eq!(response_x(&item), (list, Value::Null));
}

/// The same for a `value_type` written as a group around the `Option<..>`.
#[test]
fn skip_none_value_type_through_a_group_documents_the_some_type() {
    let ty = invisible("Option<i64>");
    let item: syn::ItemStruct = syn::parse_quote! {
        struct S {
            #[serde(skip_serializing_if = "Option::is_none")]
            #[schema(value_type = #ty)]
            x: Option<String>
        }
    };
    assert_eq!(
        response_x(&item),
        (json!({"type": "integer", "format": "int64"}), Value::Null)
    );
}
