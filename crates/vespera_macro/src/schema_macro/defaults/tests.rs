use std::collections::HashMap;

use super::*;
use crate::metadata::StructMetadata;
use crate::schema_macro::{SchemaTypeInput, generate_schema_type_code};

fn create_test_struct_metadata(name: &str, definition: &str) -> StructMetadata {
    StructMetadata::new(name.to_string(), definition.to_string())
}

fn to_storage(items: Vec<StructMetadata>) -> HashMap<String, StructMetadata> {
    items.into_iter().map(|s| (s.name.clone(), s)).collect()
}

// ======================================
// validate_literal_default tests
// ======================================

#[test]
fn validate_literal_default_accepts_valid_primitives() {
    let i32_ty: syn::Type = syn::parse_str("i32").unwrap();
    assert!(validate_literal_default("42", &i32_ty).is_ok());
    let u8_ty: syn::Type = syn::parse_str("u8").unwrap();
    assert!(validate_literal_default("255", &u8_ty).is_ok());
    let f64_ty: syn::Type = syn::parse_str("f64").unwrap();
    assert!(validate_literal_default("0.7", &f64_ty).is_ok());
    let bool_ty: syn::Type = syn::parse_str("bool").unwrap();
    assert!(validate_literal_default("true", &bool_ty).is_ok());
    // String FromStr is infallible; Decimal is intentionally left to runtime.
    let string_ty: syn::Type = syn::parse_str("String").unwrap();
    assert!(validate_literal_default("anything at all", &string_ty).is_ok());
    let decimal_ty: syn::Type = syn::parse_str("Decimal").unwrap();
    assert!(validate_literal_default("not-validated-here", &decimal_ty).is_ok());
}

#[test]
fn validate_literal_default_rejects_unparseable_and_out_of_range() {
    let i32_ty: syn::Type = syn::parse_str("i32").unwrap();
    assert!(validate_literal_default("abc", &i32_ty).is_err());
    // Range violation caught against the EXACT type, not a generic integer.
    let u8_ty: syn::Type = syn::parse_str("u8").unwrap();
    assert!(validate_literal_default("300", &u8_ty).is_err());
    let bool_ty: syn::Type = syn::parse_str("bool").unwrap();
    assert!(validate_literal_default("maybe", &bool_ty).is_err());
    let f64_ty: syn::Type = syn::parse_str("f64").unwrap();
    assert!(validate_literal_default("3.14.15", &f64_ty).is_err());
}

// ======================================
// generate_sea_orm_default_attrs tests
// ======================================

#[test]
fn test_sea_orm_default_attrs_valid_literal_keeps_parse_unwrap() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "42")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, _schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "count", &ty, &ty, false, 1, &mut fns);
    assert!(serde.to_string().contains("serde"));
    assert_eq!(fns.len(), 1);
    let body = fns[0].to_string();
    assert!(body.contains("parse"), "valid literal keeps parse: {body}");
    assert!(
        body.contains("unwrap"),
        "valid literal keeps unwrap: {body}"
    );
    assert!(
        !body.contains("compile_error"),
        "valid literal must not emit compile_error: {body}"
    );
}

#[test]
fn test_sea_orm_default_attrs_invalid_literal_emits_compile_error() {
    // `"abc"` cannot parse to i32: the generated default function body must
    // be a compile_error (pointing at the field) instead of a runtime
    // `.parse().unwrap()` that would panic when serde fills a missing field.
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "abc")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, _schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "count", &ty, &ty, false, 1, &mut fns);
    assert!(serde.to_string().contains("serde"));
    assert_eq!(fns.len(), 1);
    let body = fns[0].to_string();
    assert!(
        body.contains("compile_error"),
        "invalid literal must emit compile_error: {body}"
    );
    assert!(
        !body.contains("unwrap"),
        "invalid literal must not emit a runtime parse().unwrap(): {body}"
    );
}

#[test]
fn test_sea_orm_default_attrs_optional_field_skips() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "42")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "count", &ty, &ty, true, 1, &mut fns);
    assert!(serde.is_empty());
    assert!(schema.is_empty());
    assert!(fns.is_empty());
}

#[test]
fn test_sea_orm_default_attrs_no_default_and_no_pk() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(unique)])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("String").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "email", &ty, &ty, false, 1, &mut fns);
    assert!(serde.is_empty());
    assert!(schema.is_empty());
    assert!(fns.is_empty());
}

#[test]
fn test_sea_orm_default_attrs_primary_key_generates_defaults() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(primary_key)])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "id", &ty, &ty, false, 1, &mut fns);
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "primary_key should generate serde default: {serde_str}"
    );
    // Exact: `contains('0')` also passed for "10" or "0.0" (R20-L2, round 20).
    assert_eq!(
        schema.to_string(),
        "# [schema (default = \"0\")]",
        "primary_key i32 should have schema default 0"
    );
    assert_eq!(fns.len(), 1, "should generate a default function");
}

#[test]
fn test_sea_orm_default_attrs_sql_function_generates_defaults() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("DateTimeWithTimeZone").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "created_at",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "SQL function default should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("1970-01-01"),
        "DateTimeWithTimeZone should have epoch default: {schema_str}"
    );
    assert_eq!(fns.len(), 1, "should generate a default function");
}

#[test]
fn test_sea_orm_default_attrs_sql_function_uuid() {
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[sea_orm(primary_key, default_value = "gen_random_uuid()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("Uuid").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "id", &ty, &ty, false, 1, &mut fns);
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "UUID SQL default should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("00000000-0000-0000-0000-000000000000"),
        "Uuid should have nil UUID default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

#[test]
fn test_sea_orm_default_attrs_sql_function_unknown_type_skips() {
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[sea_orm(default_value = "SOME_FUNC()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("MyCustomType").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "field", &ty, &ty, false, 1, &mut fns);
    assert!(serde.is_empty(), "unknown type should skip serde default");
    assert!(schema.is_empty(), "unknown type should skip schema default");
    assert!(fns.is_empty());
}

/// A field's own serde default is what serde applies: the SeaORM literal is
/// NOT advertised — only the bare marker, so the DTO's derive documents the
/// serde default (`0` / `seven()`), never `42`.
#[rstest::rstest]
#[case::bare(quote::quote!(#[serde(default)]))]
#[case::function(quote::quote!(#[serde(default = "seven")]))]
fn test_sea_orm_default_attrs_existing_serde_default(#[case] serde_attr: proc_macro2::TokenStream) {
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[sea_orm(default_value = "42")]),
        syn::parse_quote!(#serde_attr),
    ];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "count", &ty, &ty, false, 1, &mut fns);
    assert!(serde.is_empty());
    assert_eq!(schema.to_string(), "# [schema (default)]");
    assert!(fns.is_empty());
}

#[test]
fn test_sea_orm_default_attrs_non_parseable_type() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "Active")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("MyEnum").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "status",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    // No serde default for a non-primitive type, so no schema default either:
    // the OpenAPI document must not promise a value serde never fills (R20-L1,
    // round 20; before the fix the schema attribute was emitted here).
    assert!(serde.is_empty());
    assert!(schema.is_empty(), "no advertised default: {schema}");
    assert!(fns.is_empty());
}

#[test]
fn test_sea_orm_default_attrs_full_generation() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "42")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("i32").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "count", &ty, &ty, false, 1, &mut fns);
    // Both serde and schema attrs should be generated
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "should have serde attr: {serde_str}"
    );
    assert!(
        serde_str.contains("default_4_Test_count"),
        "should reference generated fn: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("schema"),
        "should have schema attr: {schema_str}"
    );
    // Default function should be generated
    assert_eq!(fns.len(), 1, "should generate one default function");
    let fn_str = fns[0].to_string();
    assert!(
        fn_str.contains("default_4_Test_count"),
        "fn name should match: {fn_str}"
    );
}

#[test]
fn test_generate_schema_type_code_with_partial_all() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String, pub bio: Option<String> }",
    )]);

    let tokens = quote!(UpdateUser from User, partial);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    assert!(output.contains("Option < i32 >"));
    assert!(output.contains("Option < String >"));
}

#[test]
fn test_generate_schema_type_code_with_partial_fields() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String, pub email: String }",
    )]);

    let tokens = quote!(UpdateUser from User, partial = ["name"]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    assert!(
        output.contains("UpdateUser"),
        "should contain generated struct name: {output}"
    );
    // Only the listed `name` is wrapped; `id` and `email` keep their types.
    assert!(
        output.contains("name : Option < String >"),
        "partial field is optional: {output}"
    );
    assert!(
        output.contains("id : i32") && !output.contains("id : Option"),
        "unlisted id keeps its type: {output}"
    );
    assert!(
        output.contains("email : String") && !output.contains("email : Option"),
        "unlisted email keeps its type: {output}"
    );
}

// ============================================================
// Coverage: omit_default in generate_schema_type_code (line 180)
// ============================================================

#[test]
fn test_generate_schema_type_code_with_omit_default() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "items")]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i32,
                pub name: String,
                #[sea_orm(default_value = "NOW()")]
                pub created_at: DateTimeWithTimeZone,
            }"#,
    )]);

    let tokens = quote!(CreateItemRequest from Model, omit_default);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    // The DTO's field list, read from the parsed items (a substring probe
    // would miss a field emitted under different spacing).
    let file: syn::File = syn::parse2(tokens).unwrap();
    let fields: Vec<String> = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Struct(item) => Some(item),
            _ => None,
        })
        .expect("the DTO struct")
        .fields
        .iter()
        .filter_map(|field| field.ident.as_ref().map(ToString::to_string))
        .collect();
    // id (primary_key) and created_at (default_value) are omitted; name stays.
    assert_eq!(fields, ["name"]);
}

// ============================================================
// Coverage: sql_function_default_for_type branches (lines 580-615)
// ============================================================

#[test]
fn test_sea_orm_default_attrs_sql_function_non_path_type() {
    // Non-Path type (reference) triggers early return None in sql_function_default_for_type
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("&str").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "field", &ty, &ty, false, 1, &mut fns);
    assert!(serde.is_empty(), "non-Path type should skip serde default");
    assert!(
        schema.is_empty(),
        "non-Path type should skip schema default"
    );
    assert!(fns.is_empty());
}

#[test]
fn test_sea_orm_default_attrs_sql_function_datetime() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("DateTime").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "created_at",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "DateTime should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("\"1970-01-01T00:00:00\""),
        "SeaORM DateTime (naive) should have a naive epoch default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

#[test]
fn test_sea_orm_default_attrs_sql_function_naive_datetime() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("NaiveDateTime").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "created_at",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "NaiveDateTime should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("1970-01-01T00:00:00"),
        "NaiveDateTime should have epoch default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

#[test]
fn test_sea_orm_default_attrs_sql_function_naive_date() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("NaiveDate").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "date_field",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "NaiveDate should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("1970-01-01"),
        "NaiveDate should have date default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

#[test]
fn test_sea_orm_default_attrs_sql_function_naive_time() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("NaiveTime").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "time_field",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "NaiveTime should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("00:00:00"),
        "NaiveTime should have time default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

#[test]
fn test_sea_orm_default_attrs_sql_function_time_type() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("Time").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "time_field",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    let serde_str = serde.to_string();
    assert!(
        serde_str.contains("serde"),
        "Time should generate serde default: {serde_str}"
    );
    let schema_str = schema.to_string();
    assert!(
        schema_str.contains("00:00:00"),
        "Time should have time default: {schema_str}"
    );
    assert_eq!(fns.len(), 1);
}

// --- Coverage: is_parseable_type empty segments ---

#[test]
fn test_is_parseable_type_empty_segments() {
    // Synthetically construct a Type::Path with empty segments (impossible through parsing)
    let ty = syn::Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        },
    });
    assert!(!is_parseable_type(&ty, &[]));
}

#[test]
fn test_generate_schema_type_code_partial_nonexistent_field() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UpdateUser from User, partial = ["nonexistent"]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("does not exist"));
    assert!(err.contains("nonexistent"));
}

#[test]
fn test_generate_schema_type_code_partial_from_impl_wraps_some() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UpdateUser from User, partial);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    assert!(output.contains("Some (source . id)"));
    assert!(output.contains("Some (source . name)"));
}

#[test]
fn test_generate_schema_type_code_preserves_struct_doc() {
    let input = SchemaTypeInput {
        new_type: syn::Ident::new("NewUser", proc_macro2::Span::call_site()),
        source_type: syn::parse_str("User").unwrap(),
        omit: None,
        pick: None,
        rename: None,
        relation_adapters: Vec::new(),
        add: None,
        derive_clone: true,
        partial: None,
        schema_name: None,
        ignore_schema: false,
        rename_all: None,
        multipart: false,
        omit_default: false,
        spans: crate::schema_macro::input::ParamSpans::default(),
    };
    let struct_def = StructMetadata {
        name: "User".to_string(),
        definition: r"
                /// User struct documentation
                pub struct User {
                    /// The user ID
                    pub id: i32,
                    /// The user name
                    pub name: String,
                }
            "
        .to_string(),
        include_in_openapi: true,
        explicit_schema_name: false,
        field_defaults: std::collections::BTreeMap::new(),
        source_identity: None,
        rust_ident: None,
        rule_fns: Vec::new(),
    };
    let storage = to_storage(vec![struct_def]);
    let result = generate_schema_type_code(&input, &storage);
    assert!(result.is_ok());
    let (tokens, _) = result.unwrap();
    let tokens_str = tokens.to_string();
    assert!(
        tokens_str.contains("User struct documentation"),
        "{tokens_str}"
    );
}

// Tests for serde attribute filtering from source struct

#[test]
fn test_generate_schema_type_code_inherits_source_rename_all() {
    // Source struct has serde(rename_all = "snake_case")
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        r#"#[serde(rename_all = "snake_case")]
            pub struct User { pub id: i32, pub user_name: String }"#,
    )]);

    let tokens = quote!(UserResponse from User);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Should use snake_case from source
    assert!(output.contains("rename_all"));
    assert!(output.contains("snake_case"));
}

#[test]
fn test_generate_schema_type_code_override_rename_all() {
    // Source has snake_case, but we override with camelCase
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        r#"#[serde(rename_all = "snake_case")]
            pub struct User { pub id: i32, pub user_name: String }"#,
    )]);

    let tokens = quote!(UserResponse from User, rename_all = "camelCase");
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Should use camelCase (our override)
    assert!(output.contains("camelCase"));
}

#[test]
fn validate_literal_default_accepts_non_path_and_empty_path_types() {
    let reference: syn::Type = syn::parse_str("&str").unwrap();
    assert!(validate_literal_default("anything", &reference).is_ok());

    let empty = syn::Type::Path(syn::TypePath {
        attrs: Vec::new(),
        qself: None,
        path: syn::Path {
            leading_colon: None,
            segments: syn::punctuated::Punctuated::new(),
        },
    });
    assert!(validate_literal_default("anything", &empty).is_ok());
}

/// Every primitive the literal check knows parses against its EXACT type:
/// an in-range literal passes, a non-numeric one is rejected.
#[rstest::rstest]
#[case::i8("i8")]
#[case::i16("i16")]
#[case::i32("i32")]
#[case::i64("i64")]
#[case::i128("i128")]
#[case::isize("isize")]
#[case::u8("u8")]
#[case::u16("u16")]
#[case::u32("u32")]
#[case::u64("u64")]
#[case::u128("u128")]
#[case::usize("usize")]
#[case::f32("f32")]
#[case::f64("f64")]
fn validate_literal_default_checks_every_numeric_type(#[case] type_name: &str) {
    let ty: syn::Type = syn::parse_str(type_name).unwrap();
    assert!(validate_literal_default("7", &ty).is_ok(), "{type_name}");
    let err = validate_literal_default("seven", &ty).unwrap_err();
    assert!(err.contains(&format!("`{type_name}`")), "{err}");
}

/// The SQL-function fallback for scalar types: `Default::default()` plus the
/// value the OpenAPI default advertises.
#[rstest::rstest]
#[case::bool("bool", "false")]
#[case::string("String", "")]
#[case::int("i64", "0")]
#[case::uuid("Uuid", "00000000-0000-0000-0000-000000000000")]
fn sql_function_default_for_scalar_types(#[case] type_name: &str, #[case] expected: &str) {
    let ty: syn::Type = syn::parse_str(type_name).unwrap();
    let (expr, default) = sql_function_default_for_type(&ty).unwrap();
    assert_eq!(
        expr.to_string(),
        quote::quote!(Default::default()).to_string()
    );
    assert_eq!(default.as_deref(), Some(expected));
}

/// `NOW()` defaults must produce a value of the generated field's type: the
/// UTC / local aliases are not `DateTime<FixedOffset>`, SeaORM's bare
/// `DateTime` / `Date` are the naive types. A `Local` value carries the
/// server's offset, so it documents no OpenAPI default (`schema` = `-`).
#[rstest::rstest]
#[case::with_time_zone("DateTimeWithTimeZone", "fixed_offset", "1970-01-01T00:00:00+00:00")]
#[case::chrono_fixed("DateTime<FixedOffset>", "fixed_offset", "1970-01-01T00:00:00+00:00")]
#[case::utc_alias("DateTimeUtc", "UNIX_EPOCH }", "1970-01-01T00:00:00Z")]
#[case::chrono_utc("DateTime<Utc>", "UNIX_EPOCH }", "1970-01-01T00:00:00Z")]
#[case::local_alias("DateTimeLocal", "with_timezone", "-")]
#[case::chrono_local("DateTime<Local>", "with_timezone", "-")]
#[case::naive_alias("DateTime", "NaiveDateTime :: UNIX_EPOCH", "1970-01-01T00:00:00")]
#[case::date_alias("Date", "NaiveDate :: default", "1970-01-01")]
#[case::unknown_zone("DateTime<Tz>", "", "")]
fn now_default_matches_field_type(#[case] ty: &str, #[case] expr: &str, #[case] schema: &str) {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[sea_orm(default_value = "NOW()")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    let mut fns = Vec::new();
    let (_, schema_attr) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "at", &ty, &ty, false, 1, &mut fns);
    if schema.is_empty() {
        assert!(fns.is_empty() && schema_attr.is_empty());
        return;
    }
    if schema == "-" {
        // Only the bare marker the DTO's `#[derive(Schema)]` accepts.
        assert_eq!(schema_attr.to_string(), "# [schema (default)]");
    } else {
        assert!(
            schema_attr.to_string().contains(&format!("\"{schema}\"")),
            "{schema_attr}"
        );
    }
    let body = fns[0].to_string();
    assert!(body.contains(expr), "{body}");
}

/// A source field that already carries `#[serde(default)]` keeps it (no
/// generated fn) and gets only the bare schema marker: serde fills the field
/// from ITS default, so no epoch / SeaORM value is advertised, and a `Local`
/// `NOW()` field still compiles under the DTO's `#[derive(Schema)]`.
#[rstest::rstest]
#[case::local("DateTimeLocal", "# [schema (default)]")]
#[case::utc("DateTimeUtc", "# [schema (default)]")]
#[case::with_time_zone("DateTimeWithTimeZone", "# [schema (default)]")]
#[case::unknown_type("MyCustomType", "# [schema (default)]")]
fn now_default_with_existing_serde_default(#[case] ty: &str, #[case] expected: &str) {
    let attrs: Vec<syn::Attribute> = vec![
        syn::parse_quote!(#[sea_orm(default_value = "NOW()")]),
        syn::parse_quote!(#[serde(default)]),
    ];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    let mut fns = Vec::new();
    let (serde_attr, schema_attr) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "at", &ty, &ty, false, 1, &mut fns);
    assert!(fns.is_empty() && serde_attr.is_empty());
    assert_eq!(schema_attr.to_string(), expected);
}

/// `primary_key, auto_increment = false` is a client-supplied key: no
/// implicit default.
#[rstest::rstest]
#[case::auto_increment_default(quote::quote!(#[sea_orm(primary_key)]), true)]
#[case::auto_increment_true(quote::quote!(#[sea_orm(primary_key, auto_increment = true)]), true)]
#[case::auto_increment_false(quote::quote!(#[sea_orm(primary_key, auto_increment = false)]), false)]
fn primary_key_default_respects_auto_increment(
    #[case] attr: proc_macro2::TokenStream,
    #[case] has_default: bool,
) {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#attr)];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_quote!(i32);
    let mut fns = Vec::new();
    let (serde_attr, _) =
        generate_sea_orm_default_attrs(&attrs, &struct_name, "id", &ty, &ty, false, 1, &mut fns);
    assert_eq!(!serde_attr.is_empty(), has_default);
}

/// SeaORM's derive makes a `String` / `Uuid` key and every column of a
/// composite key `auto_increment = false`: no implicit default (and
/// `omit_default` keeps them), where every key used to get `""` / `0`.
#[rstest::rstest]
#[case::integer("#[sea_orm(primary_key)] pub id: i32,", "pub id :", true)]
#[case::natural_string(
    "#[sea_orm(primary_key)] pub username: String,",
    "pub username :",
    false
)]
#[case::composite(
    "#[sea_orm(primary_key)] pub a_id: i32, #[sea_orm(primary_key)] pub b_id: i32,",
    "pub a_id :",
    false
)]
fn natural_and_composite_keys_have_no_implicit_default(
    #[case] keys: &str,
    #[case] key_field: &str,
    #[case] defaulted: bool,
) {
    let definition = format!("pub struct Model {{ {keys} pub name: String }}");
    let storage = to_storage(vec![create_test_struct_metadata("Model", &definition)]);
    let generate = |tokens: proc_macro2::TokenStream| {
        let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
        let (tokens, _) = generate_schema_type_code(&input, &storage).unwrap();
        tokens.to_string()
    };
    let output = generate(quote!(Dto from Model));
    assert_eq!(output.contains("serde (default ="), defaulted, "{output}");
    let output = generate(quote!(Dto from Model, omit_default));
    assert_eq!(output.contains(key_field), !defaulted, "{output}");
}

/// A `cfg_attr`-gated `serde(default)` / `schema(default ..)` gates the
/// SeaORM-derived default instead of doubling it (serde `default` twice
/// with the cfg on) or dropping its documented value (with the cfg off).
#[rstest::rstest]
#[case::cfg_serde_default(
    "#[sea_orm(default_value = 5)] #[cfg_attr(feature = \"x\", serde(default))] pub n: i32",
    &[
        "# [cfg_attr (not (any (feature = \"x\")) , serde (default = \"default_3_Dto_n\"))]",
        "# [cfg_attr (not (any (feature = \"x\")) , schema (default = \"5\"))]",
        "# [cfg_attr (any (feature = \"x\") , schema (default))]",
    ]
)]
#[case::cfg_schema_default(
    "#[sea_orm(default_value = 5)] #[cfg_attr(feature = \"x\", schema(default = 7))] pub n: i32",
    &[
        "# [serde (default = \"default_3_Dto_n\")]",
        "# [cfg_attr (not (any (feature = \"x\")) , schema (default = \"5\"))]",
    ]
)]
#[case::both(
    "#[sea_orm(default_value = 5)] #[cfg_attr(a, serde(default))] #[cfg_attr(b, schema(default = 7))] pub n: i32",
    &[
        "# [cfg_attr (not (any (a)) , serde (default = \"default_3_Dto_n\"))]",
        "# [cfg_attr (not (any (b)) , cfg_attr (not (any (a)) , schema (default = \"5\")))]",
        "# [cfg_attr (not (any (b)) , cfg_attr (any (a) , schema (default)))]",
    ]
)]
fn cfg_gated_overrides_gate_the_sea_orm_default(#[case] field: &str, #[case] expected: &[&str]) {
    let definition = format!("pub struct Model {{ {field} }}");
    let storage = to_storage(vec![create_test_struct_metadata("Model", &definition)]);
    let input: SchemaTypeInput = syn::parse2(quote!(Dto from Model)).unwrap();
    let output = generate_schema_type_code(&input, &storage)
        .unwrap()
        .0
        .to_string();
    for piece in expected {
        assert!(output.contains(piece), "{piece} in {output}");
    }
    assert!(!output.contains("# [schema (default = \"5\")]"), "{output}");
}

/// Without a `Schema` derive the metadata reads no `cfg_attr`, so the SeaORM
/// schema default is dropped (advertising it would be wrong where the gated
/// serde default applies); only the serde default is gated.
#[test]
fn cfg_serde_default_without_schema_derive_gates_serde_only() {
    let attrs: Vec<syn::Attribute> = vec![syn::parse_quote!(#[cfg_attr(a, serde(default))])];
    let carried =
        crate::schema_macro::field_attrs::carried_field_attrs(&attrs, false, (&[], &[]), false);
    let (serde, schema) = gate_sea_orm_defaults(
        (
            quote!(#[serde(default = "f")]),
            quote!(#[schema(default = "5")]),
        ),
        &carried,
        false,
    );
    assert_eq!(
        serde.to_string(),
        "# [cfg_attr (not (any (a)) , serde (default = \"f\"))]"
    );
    assert!(schema.is_empty(), "{schema}");
}

/// L1 (round 14): a `usize` / `isize` literal outside the 16-bit range gets
/// a `const` assertion at the TARGET's pointer width (the host check passes
/// `"5000000000"` on a 64-bit host, which a `wasm32` build would then panic
/// on); in-range literals and other types are emitted unchanged.
#[rstest::rstest]
#[case::usize_large(
    "usize",
    "5000000000",
    Some("5000000000u128 <= :: core :: primitive :: usize :: MAX as u128")
)]
#[case::isize_large(
    "isize",
    "3000000000",
    Some(
        "3000000000i128 >= :: core :: primitive :: isize :: MIN as i128 && 3000000000i128 <= :: core :: primitive :: isize :: MAX as i128"
    )
)]
#[case::isize_negative(
    "isize",
    "-40000",
    Some(
        "- 40000i128 >= :: core :: primitive :: isize :: MIN as i128 && - 40000i128 <= :: core :: primitive :: isize :: MAX as i128"
    )
)]
#[case::usize_small("usize", "65535", None)]
#[case::isize_small("isize", "-32768", None)]
#[case::u64_large("u64", "5000000000", None)]
#[case::not_a_path("[usize; 1]", "5000000000", None)]
fn pointer_sized_defaults_are_checked_at_the_target_width(
    #[case] type_name: &str,
    #[case] value: &str,
    #[case] check: Option<&str>,
) {
    let ty: syn::Type = syn::parse_str(type_name).unwrap();
    let guard = pointer_width_guard(value, &ty).to_string();
    match check {
        Some(check) => {
            assert!(
                guard.starts_with("const _ : () = :: core :: assert !"),
                "{guard}"
            );
            assert!(guard.contains(check), "{guard}");
            assert!(guard.contains("out of range for the target's"), "{guard}");
        }
        None => assert!(guard.is_empty(), "{guard}"),
    }
}

/// R20-SM3-02 (round 20): a text default with an unspaced parenthesis is a
/// literal, so the schema default and the serde default carry the text (it
/// used to be classified as a SQL call: the schema default became `""`).
#[test]
fn unspaced_parenthesised_text_default_is_a_literal() {
    let attrs: Vec<syn::Attribute> =
        vec![syn::parse_quote!(#[sea_orm(default_value = "Draft(WIP)")])];
    let struct_name = syn::Ident::new("Test", proc_macro2::Span::call_site());
    let ty: syn::Type = syn::parse_str("String").unwrap();
    let mut fns = Vec::new();
    let (serde, schema) = generate_sea_orm_default_attrs(
        &attrs,
        &struct_name,
        "status",
        &ty,
        &ty,
        false,
        1,
        &mut fns,
    );
    assert_eq!(schema.to_string(), "# [schema (default = \"Draft(WIP)\")]");
    assert!(
        serde.to_string().contains("default_4_Test_status"),
        "{serde}"
    );
    assert_eq!(fns.len(), 1);
}
