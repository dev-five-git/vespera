use std::collections::HashMap;

use quote::quote;

use crate::metadata::StructMetadata;
use crate::schema_macro::{
    SchemaInput, SchemaTypeInput, generate_schema_code, generate_schema_type_code,
};

fn create_test_struct_metadata(name: &str, definition: &str) -> StructMetadata {
    StructMetadata::new(name.to_string(), definition.to_string())
}

fn to_storage(items: Vec<StructMetadata>) -> HashMap<String, StructMetadata> {
    items.into_iter().map(|s| (s.name.clone(), s)).collect()
}

/// The derive names (last path segment) on the generated struct `name`.
fn derives_of(tokens: &proc_macro2::TokenStream, name: &str) -> Vec<String> {
    let file: syn::File = syn::parse2(tokens.clone()).unwrap();
    let item = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Struct(item) if item.ident == name => Some(item),
            _ => None,
        })
        .unwrap();
    let mut derives = Vec::new();
    for attr in item
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
    {
        attr.parse_nested_meta(|meta| {
            derives.push(meta.path.segments.last().unwrap().ident.to_string());
            Ok(())
        })
        .unwrap();
    }
    derives
}

/// Whether the generated items hold an `impl From<..> for ..`.
fn has_from_impl(tokens: &proc_macro2::TokenStream) -> bool {
    let file: syn::File = syn::parse2(tokens.clone()).unwrap();
    file.items.iter().any(|item| {
        matches!(item, syn::Item::Impl(item) if item.trait_.as_ref().is_some_and(|(path, _)| path.segments.last().unwrap().ident == "From"))
    })
}

// Tests for field rename processing

#[test]
fn test_generate_schema_type_code_with_rename() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UserDTO from User, rename = [("id", "user_id")]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    assert!(output.contains("user_id"));
    // The From impl should map user_id from source.id
    assert!(has_from_impl(&tokens));
    assert!(derives_of(&tokens, "UserDTO").iter().any(|d| d == "Clone"));
}

#[test]
fn test_generate_schema_type_code_rename_preserves_serde_rename() {
    // Source field already has serde(rename), which should be preserved as the JSON name
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        r#"pub struct User {
                pub id: i32,
                #[serde(rename = "userName")]
                pub name: String
            }"#,
    )]);

    let tokens = quote!(UserDTO from User, rename = [("name", "user_name")]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // The Rust field is renamed to user_name
    assert!(output.contains("user_name"));
    // The JSON name should be preserved as userName (never replaced by the
    // rename-to-source-name attribute)
    assert!(output.contains("rename = \"userName\""), "{output}");
    assert!(!output.contains("rename = \"name\""), "{output}");
}

#[test]
fn test_generate_schema_type_code_rename_invalid_target_errors_not_panics() {
    // Regression: a `rename` target that is not a valid Rust identifier used
    // to panic the proc-macro at `syn::Ident::new`. It must now return a
    // spanned `Err` so the user sees a compile diagnostic, not an aborted
    // expansion.
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UserDTO from User, rename = [("id", "user-id")]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_err(), "invalid rename target must Err, not panic");
    assert!(result.unwrap_err().to_string().contains("user-id"));
}

#[test]
fn test_generate_schema_type_code_add_invalid_ident_errors_not_panics() {
    // Same class of bug as rename: an `add` field name that is not a valid
    // identifier must Err, not panic at `syn::Ident::new`.
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32 }",
    )]);

    let tokens = quote!(UserDTO from User, add = [("bad-field": String)]);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_err(), "invalid add ident must Err, not panic");
    assert!(result.unwrap_err().to_string().contains("bad-field"));
}

#[test]
fn test_schema_type_duplicate_param_rejected() {
    // A repeated parameter must be a spanned parse error, not a silent
    // last-value-wins overwrite.
    let tokens = quote!(UserDTO from User, pick = ["id"], pick = ["name"]);
    let result: syn::Result<SchemaTypeInput> = syn::parse2(tokens);
    assert!(result.is_err(), "duplicate `pick` must be rejected");
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("duplicate parameter")
    );
}

#[test]
fn test_schema_type_duplicate_bare_flag_rejected() {
    let tokens = quote!(UserDTO from User, partial, partial);
    let result: syn::Result<SchemaTypeInput> = syn::parse2(tokens);
    assert!(result.is_err(), "duplicate bare `partial` must be rejected");
}

// Tests for schema derive and name attribute generation

#[test]
fn test_generate_schema_type_code_with_ignore_schema() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UserInternal from User, ignore);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Should NOT contain vespera::Schema derive
    assert!(!output.contains("vespera :: Schema"));
}

#[test]
fn test_generate_schema_type_code_with_custom_name() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UserResponse from User, name = "CustomUserSchema");
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, metadata) = result.unwrap();
    let output = tokens.to_string();
    // Should contain schema(name = "...") attribute
    assert!(output.contains("schema"));
    assert!(output.contains("CustomUserSchema"));
    // Metadata is only built for a type no derive registers (`ignore`).
    assert!(metadata.is_none());
    let tokens = quote!(UserResponse from User, name = "CustomUserSchema", ignore);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let (_, metadata) = generate_schema_type_code(&input, &storage).unwrap();
    assert_eq!(metadata.unwrap().name, "CustomUserSchema");
}

#[test]
fn test_generate_schema_type_code_with_clone_false() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub name: String }",
    )]);

    let tokens = quote!(UserNonClone from User, clone = false);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let derives = derives_of(&tokens, "UserNonClone");
    assert!(!derives.iter().any(|d| d == "Clone"), "{derives:?}");
    assert!(derives.iter().any(|d| d == "Serialize"), "{derives:?}");
}

// Test for SeaORM model detection

#[test]
fn test_generate_schema_type_code_seaorm_model_detection() {
    // Source struct has sea_orm attribute - should be detected as SeaORM model
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "users")]
            pub struct Model { pub id: i32, pub name: String }"#,
    )]);

    let tokens = quote!(UserSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    // Without relations a SeaORM model converts through `From`.
    assert!(has_from_impl(&tokens), "{tokens}");
    assert!(!tokens.to_string().contains("fn from_model"), "{tokens}");

    // The `#[sea_orm(..)]` container attribute is what makes the relation
    // struct a SeaORM model: with it the DTO gets `from_model`, without it
    // (a plain struct of the same shape) it does not.
    let relation_model = |container: &str| {
        let definition = format!(
            "{container} pub struct Model {{ pub id: i32, pub user: BelongsTo<super::user::Entity> }}"
        );
        let storage = to_storage(vec![create_test_struct_metadata("Model", &definition)]);
        let input: SchemaTypeInput = syn::parse2(quote!(MemoSchema from Model)).unwrap();
        generate_schema_type_code(&input, &storage)
            .unwrap()
            .0
            .to_string()
    };
    let seaorm = relation_model("#[sea_orm(table_name = \"memos\")]");
    assert!(seaorm.contains("fn from_model"), "{seaorm}");
    let plain = relation_model("");
    assert!(!plain.contains("fn from_model"), "{plain}");
}

// Test tuple struct handling

#[test]
fn test_generate_schema_type_code_tuple_struct() {
    // Tuple structs have no named fields
    let storage = to_storage(vec![create_test_struct_metadata(
        "Point",
        "pub struct Point(pub i32, pub i32);",
    )]);

    let tokens = quote!(PointDTO from Point);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let err = generate_schema_type_code(&input, &storage)
        .map(|_| ())
        .expect_err("tuple source is rejected");
    assert_eq!(
        err.to_string(),
        "schema_type!: `Point` is a tuple or unit struct; schema_type! derives from structs with named fields"
    );
}

// Test raw identifier fields

#[test]
fn test_generate_schema_type_code_raw_identifier_field() {
    // Field name is a Rust keyword with r# prefix
    let storage = to_storage(vec![create_test_struct_metadata(
        "Config",
        "pub struct Config { pub id: i32, pub r#type: String }",
    )]);

    let tokens = quote!(ConfigDTO from Config);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // R21-B4-L2 (round 21): the raw field itself is emitted, not just the
    // struct name (a dropped or bare `type` field also contained "ConfigDTO").
    assert!(output.contains("ConfigDTO"), "{output}");
    assert!(output.contains("r#type : String"), "{output}");
}

// Test Option field not double-wrapped with partial

#[test]
fn test_generate_schema_type_code_partial_no_double_option() {
    // bio is already Option<String>, partial should NOT wrap it again
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        "pub struct User { pub id: i32, pub bio: Option<String> }",
    )]);

    let tokens = quote!(UpdateUser from User, partial);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // bio should remain Option<String>, not Option<Option<String>>, and the
    // field must still be there (R23-SM4-L2: the negative alone also passes
    // when `bio` is dropped).
    assert!(!output.contains("Option < Option"));
    assert!(output.contains("bio : Option < String >"), "{output}");
}

// Test serde(skip) fields are excluded

#[test]
fn test_generate_schema_code_excludes_serde_skip_fields() {
    let storage = to_storage(vec![create_test_struct_metadata(
        "User",
        r"pub struct User {
                pub id: i32,
                #[serde(skip)]
                pub internal_state: String,
                pub name: String
            }",
    )]);

    let tokens = quote!(User);
    let input: SchemaInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_code(&input, &storage);

    assert!(result.is_ok());
    let output = result.unwrap().to_string();
    // internal_state should be excluded from schema properties; `name` must
    // be there as a field (R23-SM4-L2: a bare `contains("name")` matches
    // almost any output).
    assert!(!output.contains("internal_state"));
    // (The schema is embedded as a JSON string literal, so keys appear escaped.)
    assert!(output.contains(r#"\"name\":"#), "{output}");
}

// Tests for qualified path storage fallback: a qualified source path like
// `crate::models::user::Model` resolves through schema_storage rather than
// via file lookup.

#[test]
fn test_generate_schema_type_code_qualified_path_storage_lookup() {
    // Use a qualified path like crate::models::user::Model
    // The storage contains Model, so it should fallback to storage lookup
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        "pub struct Model { pub id: i32, pub name: String }",
    )]);

    // Note: This qualified path won't find files (no real filesystem),
    // so it falls back to storage lookup by the simple name "Model"
    let tokens = quote!(UserSchema from crate::models::user::Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    // This should succeed by finding Model in storage
    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    assert!(output.contains("UserSchema"));
    // The storage entry's fields are the ones generated (R42-SM4-T1).
    assert!(output.contains("pub id : i32"), "{output}");
    assert!(output.contains("pub name : String"), "{output}");
}

// Test for qualified path not found error

#[test]
fn test_generate_schema_type_code_qualified_path_not_found() {
    // Empty storage - qualified path should fail
    let storage: HashMap<String, StructMetadata> = HashMap::new();

    let tokens = quote!(UserSchema from crate::models::user::NonExistent);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    // Should fail with "not found" error
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("not found"));
}

// Tests for HasMany excluded by default

#[test]
fn test_generate_schema_type_code_has_many_excluded_by_default() {
    // SeaORM model with HasMany relation - should be excluded by default
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "users")]
            pub struct Model {
                pub id: i32,
                pub name: String,
                pub memos: HasMany<super::memo::Entity>
            }"#,
    )]);

    let tokens = quote!(UserSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // HasMany field should NOT appear in output (excluded by default)
    assert!(!output.contains("memos"));
    // But regular fields should appear
    assert!(output.contains("name"));
}

// Test for relation conversion failure skip

#[test]
fn test_generate_schema_type_code_relation_conversion_failure() {
    // Model with relation type but missing generic args - conversion should fail
    // The field should be skipped
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "users")]
            pub struct Model {
                pub id: i32,
                pub name: String,
                pub broken: HasMany
            }"#,
    )]);

    let tokens = quote!(UserSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    // Should succeed but skip the broken field
    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Broken field should be skipped
    assert!(!output.contains("broken"));
    // Regular fields should appear
    assert!(output.contains("name"));
}

// Coverage test for BelongsTo relation type conversion

#[test]
fn test_generate_schema_type_code_belongs_to_relation() {
    // SeaORM model with BelongsTo relation - should be included
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "memos")]
            pub struct Model {
                pub id: i32,
                pub user_id: i32,
                #[sea_orm(belongs_to = "super::user::Entity", from = "user_id")]
                pub user: BelongsTo<super::user::Entity>
            }"#,
    )]);

    let tokens = quote!(MemoSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // BelongsTo becomes the target's schema (boxed; required with the
    // non-null `user_id`); `user_id` alone must not satisfy the check
    // (`contains("user")` did).
    assert!(
        output.contains("pub user : Box < user :: Schema >"),
        "{output}"
    );
}

// Coverage test for HasOne relation type

#[test]
fn test_generate_schema_type_code_has_one_relation() {
    // SeaORM model with HasOne relation - should be included
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "users")]
            pub struct Model {
                pub id: i32,
                pub name: String,
                pub profile: HasOne<super::profile::Entity>
            }"#,
    )]);

    let tokens = quote!(UserSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // HasOne should be included as a field (R23-SM4-L2: a bare `contains`
    // also matches the name inside a path or a comment).
    assert!(output.contains("profile :"), "{output}");
}

// Test for relation fields push into relation_fields

#[test]
fn test_generate_schema_type_code_seaorm_model_with_relation_generates_from_model() {
    // When a SeaORM model has FK relations (HasOne/BelongsTo),
    // it should generate from_model impl instead of From impl
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "memos")]
            pub struct Model {
                pub id: i32,
                pub title: String,
                pub user: BelongsTo<super::user::Entity>
            }"#,
    )]);

    let tokens = quote!(MemoSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Should have relation field
    assert!(output.contains("pub user :"), "{output}");
    // No regular From impl: relation fields need the async from_model.
    assert!(!has_from_impl(&tokens), "{output}");
    assert!(output.contains("pub async fn from_model"), "{output}");
}

// Test for from_model generation with relations
// Note: This requires is_source_seaorm_model && has_relation_fields
// The from_model generation happens but needs file lookup for full path

#[test]
fn test_generate_schema_type_code_from_model_generation() {
    // SeaORM model with relation should trigger from_model generation
    let storage = to_storage(vec![create_test_struct_metadata(
        "Model",
        r#"#[sea_orm(table_name = "memos")]
            pub struct Model {
                pub id: i32,
                pub user: BelongsTo<super::user::Entity>
            }"#,
    )]);

    let tokens = quote!(MemoSchema from Model);
    let input: SchemaTypeInput = syn::parse2(tokens).unwrap();
    let result = generate_schema_type_code(&input, &storage);

    assert!(result.is_ok());
    let (tokens, _metadata) = result.unwrap();
    let output = tokens.to_string();
    // Has relation field
    assert!(output.contains("pub user :"), "{output}");
    // Relations disable the automatic From impl; `from_model` replaces it.
    assert!(!has_from_impl(&tokens), "{output}");
    assert!(output.contains("pub async fn from_model"), "{output}");
}
