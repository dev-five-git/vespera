//! Type to JSON Schema conversion for OpenAPI generation.

mod conversion;
pub mod generic_instances;
pub mod nullable;

pub(in crate::parser) use conversion::is_external_crate_root;
pub(in crate::parser::schema) use conversion::{
    Bound, documented_path, halfway_to_a_bound, limited_answers, may_assign, note_limited_answer,
    one_level_deeper, resolve_definition, stopped_schema,
};
pub use conversion::{LIMITS, Limits, merge_stopped, take_stopped};
pub use conversion::{attribute_types, rewrite_attribute_types, with_default_arguments};
pub(in crate::parser) use conversion::{const_argument_exprs, substitute_const_type};
pub use conversion::{
    is_builtin_openapi_type, is_chrono_time_delta_path, is_primitive_type, is_std_duration_path,
    parse_type_to_schema_ref,
};
pub(super) use conversion::{is_external_crate_path, is_external_json_value, scoped_component};

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use rstest::rstest;
    use syn::Type;
    use vespera_core::schema::AdditionalProperties;
    use vespera_core::schema::SchemaRef;
    use vespera_core::schema::SchemaType;

    use super::conversion::{MAX_SCHEMA_RECURSION_DEPTH, SCHEMA_RECURSION_DEPTH};
    use super::*;

    fn empty_known() -> HashSet<String> {
        HashSet::new()
    }

    /// The components SeaORM relation tests point at.
    fn relation_known() -> HashSet<String> {
        HashSet::from(["User".to_string(), "Comment".to_string()])
    }

    /// A relation `$ref` names a KNOWN component: `{Module}` or
    /// `{Module}Schema` (`snake_case` modules PascalCased); without one the
    /// relation documents any value instead of a dangling `$ref`.
    #[rstest::rstest]
    #[case::plain("BelongsTo<super::user::Entity>", &["User", "UserSchema"][..], r##"{"anyOf":[{"$ref":"#/components/schemas/User"},{"type":"null"}]}"##)]
    #[case::schema_suffix("BelongsTo<super::user::Entity>", &["UserSchema"][..], r##"{"anyOf":[{"$ref":"#/components/schemas/UserSchema"},{"type":"null"}]}"##)]
    #[case::snake_module("HasOne<super::user_profile::Entity>", &["UserProfileSchema"][..], r##"{"anyOf":[{"$ref":"#/components/schemas/UserProfileSchema"},{"type":"null"}]}"##)]
    #[case::capitalized_module("HasOne<super::user_profile::Entity>", &["User_profile"][..], r##"{"anyOf":[{"$ref":"#/components/schemas/User_profile"},{"type":"null"}]}"##)]
    #[case::unknown("BelongsTo<super::user::Entity>", &[][..], "{}")]
    #[case::has_many_unknown("HasMany<super::user::Entity>", &[][..], r#"{"type":["array","null"],"items":{}}"#)]
    fn relation_refs_resolve_known_components(
        #[case] ty: &str,
        #[case] known: &[&str],
        #[case] expected: &str,
    ) {
        let ty: Type = syn::parse_str(ty).unwrap();
        let known: HashSet<String> = known.iter().map(|name| (*name).to_string()).collect();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());
        assert_eq!(serde_json::to_string(&schema_ref).unwrap(), expected);
    }

    fn empty_struct_definitions() -> HashMap<String, String> {
        HashMap::new()
    }

    #[rstest]
    #[case("HashMap<String, i32>", Some(SchemaType::Object), true)]
    #[case("Option<String>", Some(SchemaType::String), false)] // nullable check
    fn test_parse_type_to_schema_ref_cases(
        #[case] ty_src: &str,
        #[case] expected_type: Option<SchemaType>,
        #[case] expect_additional_props: bool,
    ) {
        let ty: syn::Type = syn::parse_str(ty_src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, expected_type);
            if expect_additional_props {
                assert!(schema.additional_properties.is_some());
            }
            if ty_src.starts_with("Option") {
                assert_eq!(schema.nullable, Some(true));
            }
        } else {
            panic!("Expected inline schema for {ty_src}");
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_option_ref_nullable() {
        let mut known = HashSet::new();
        known.insert("User".to_string());

        let ty: syn::Type = syn::parse_str("Option<User>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());

        match schema_ref {
            SchemaRef::Inline(schema) => {
                assert_eq!(
                    schema.ref_path,
                    Some("#/components/schemas/User".to_string())
                );
                assert_eq!(schema.nullable, Some(true));
                assert_eq!(schema.schema_type, None);
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for Option<User>"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_empty_path_and_reference() {
        // Empty path segments returns object
        let ty = Type::Path(syn::TypePath {
            attrs: Vec::new(),
            qself: None,
            path: syn::Path {
                leading_colon: None,
                segments: syn::punctuated::Punctuated::new(),
            },
        });
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        assert!(matches!(schema_ref, SchemaRef::Inline(_)));

        // Reference type delegates to inner
        let ty: Type = syn::parse_str("&i32").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::Integer));
        } else {
            panic!("Expected inline integer schema");
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_known_schema_ref_and_unknown_custom() {
        let mut known_schemas = HashSet::new();
        known_schemas.insert("Known".to_string());

        let ty: Type = syn::parse_str("Known").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &empty_struct_definitions());
        assert!(matches!(schema_ref, SchemaRef::Ref(_)));

        let ty: Type = syn::parse_str("UnknownType").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &empty_struct_definitions());
        assert!(matches!(schema_ref, SchemaRef::Inline(_)));
    }

    #[test]
    fn test_parse_type_to_schema_ref_generic_substitution() {
        // Ensure generic struct Wrapper<T> { value: T } is substituted to concrete type
        let mut known_schemas = HashSet::new();
        known_schemas.insert("Wrapper".to_string());

        let mut struct_definitions = HashMap::new();
        struct_definitions.insert(
            "Wrapper".to_string(),
            "struct Wrapper<T> { value: T }".to_string(),
        );

        let ty: syn::Type = syn::parse_str("Wrapper<String>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &struct_definitions);

        if let SchemaRef::Inline(schema) = schema_ref {
            let props = schema.properties.as_ref().unwrap();
            let value = props.get("value").unwrap();
            if let SchemaRef::Inline(inner) = value {
                assert_eq!(inner.schema_type, Some(SchemaType::String));
            } else {
                panic!("Expected inline schema for value");
            }
        } else {
            panic!("Expected inline schema for generic substitution");
        }
    }

    #[rstest]
    #[case("&i32")]
    #[case("std::string::String")]
    fn test_is_primitive_type_non_path_variants(#[case] ty_src: &str) {
        let ty: Type = syn::parse_str(ty_src).unwrap();
        assert!(!is_primitive_type(&ty));
    }

    #[rstest]
    #[case(
        "HashMap<String, Value>",
        true,
        None,
        Some("#/components/schemas/Value")
    )]
    #[case("Result<String, i32>", false, Some(SchemaType::Object), None)]
    #[case("(i32, bool)", false, Some(SchemaType::Array), None)]
    fn test_parse_type_to_schema_ref_additional_cases(
        #[case] ty_src: &str,
        #[case] expect_additional_props: bool,
        #[case] expected_type: Option<SchemaType>,
        #[case] expected_ref: Option<&str>,
    ) {
        let mut known_schemas = HashSet::new();
        known_schemas.insert("Value".to_string());

        let ty: Type = syn::parse_str(ty_src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &empty_struct_definitions());
        match expected_ref {
            Some(expected) => {
                let SchemaRef::Inline(schema) = schema_ref else {
                    panic!("Expected inline schema for {ty_src}");
                };
                let additional = schema
                    .additional_properties
                    .as_ref()
                    .expect("additional_properties missing");
                let AdditionalProperties::Schema(SchemaRef::Ref(reference)) = additional else {
                    panic!("expected a schema-ref additionalProperties for {ty_src}");
                };
                assert_eq!(reference.ref_path, expected);
            }
            None => match schema_ref {
                SchemaRef::Inline(schema) => {
                    if expect_additional_props {
                        assert!(schema.additional_properties.is_some());
                    } else {
                        assert_eq!(schema.schema_type, expected_type);
                    }
                }
                SchemaRef::Ref(reference) => {
                    panic!("expected an inline schema for {ty_src}, got $ref {reference:?}");
                }
            },
        }
    }

    /// A qualified path to a known schema is a `$ref` to it, not the
    /// unconstrained `{}` a foreign `Value` would be.
    #[test]
    fn qualified_known_schema_is_a_ref_to_it() {
        let known: HashSet<String> = HashSet::from(["Value".to_string()]);
        let ty: Type = syn::parse_str("crate::Value").unwrap();
        match parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions()) {
            SchemaRef::Ref(reference) => {
                assert_eq!(reference.ref_path, "#/components/schemas/Value");
            }
            SchemaRef::Inline(schema) => panic!("expected a $ref, got inline {schema:?}"),
        }
    }

    // Test Vec without inner type (edge case)
    #[test]
    fn test_parse_type_to_schema_ref_vec_without_args() {
        let ty: Type = syn::parse_str("Vec").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        // Vec without angle brackets should return object schema
        assert!(matches!(schema_ref, SchemaRef::Inline(_)));
    }

    #[rstest]
    #[case("Box<'a>")]
    #[case("Vec<'a>")]
    fn non_type_generic_argument_falls_back_to_any(#[case] ty_source: &str) {
        let ty: Type = syn::parse_str(ty_source).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        let SchemaRef::Inline(schema) = schema_ref else {
            panic!("expected inline any-value schema for {ty_source}");
        };
        assert_eq!(schema.schema_type, None);
    }

    // Test parse_type_to_schema_ref with unknown custom type (not in known_schemas)
    #[test]
    fn test_parse_type_to_schema_ref_unknown_custom_type() {
        // MyUnknownType is not in known_schemas: inline any-value schema
        let ty: Type = syn::parse_str("MyUnknownType").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, None);
        } else {
            panic!("Expected inline schema for unknown type");
        }
    }

    // Test parse_type_to_schema_ref with qualified path to unknown type
    #[test]
    fn test_parse_type_to_schema_ref_qualified_unknown_type() {
        // crate::models::UnknownStruct is not in known_schemas
        let ty: Type = syn::parse_str("crate::models::UnknownStruct").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, None);
        } else {
            panic!("Expected inline schema for unknown qualified type");
        }
    }

    // Test BTreeMap type
    #[test]
    fn test_parse_type_to_schema_ref_btreemap() {
        let ty: Type = syn::parse_str("BTreeMap<String, i32>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::Object));
            assert!(schema.additional_properties.is_some());
        } else {
            panic!("Expected inline schema for BTreeMap");
        }
    }

    // Coverage tests for Box<T> type handling
    #[test]
    fn test_parse_type_to_schema_ref_box_type() {
        let ty: Type = syn::parse_str("Box<String>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        // Box<T> should be transparent - returns T's schema
        match schema_ref {
            SchemaRef::Inline(schema) => {
                assert_eq!(schema.schema_type, Some(SchemaType::String));
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for Box<String>"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_box_with_known_type() {
        let mut known = HashSet::new();
        known.insert("User".to_string());
        let ty: Type = syn::parse_str("Box<User>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());
        // Box<User> should return User's schema ref
        match schema_ref {
            SchemaRef::Ref(reference) => {
                assert_eq!(reference.ref_path, "#/components/schemas/User");
            }
            SchemaRef::Inline(_) => panic!("Expected ref for Box<User>"),
        }
    }

    // Coverage tests for HasOne<Entity> handling
    #[test]
    fn test_parse_type_to_schema_ref_has_one_entity() {
        // HasOne<super::user::Entity> should produce nullable ref to UserSchema
        let ty: Type = syn::parse_str("HasOne<super::user::Entity>").unwrap();
        let schema_ref =
            parse_type_to_schema_ref(&ty, &relation_known(), &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Inline(schema) => {
                // Should have ref_path to UserSchema and be nullable
                assert_eq!(
                    schema.ref_path,
                    Some("#/components/schemas/User".to_string())
                );
                assert_eq!(schema.nullable, Some(true));
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for HasOne"),
        }
    }

    /// `BelongsTo` (and SeaORM 2.0's `BelongsTo<Option<Entity>>`) is the
    /// same nullable `$ref` as `HasOne`.
    #[rstest::rstest]
    #[case::has_one_option("HasOne<Option<super::user::Entity>>")]
    #[case::belongs_to("BelongsTo<super::user::Entity>")]
    #[case::belongs_to_option("BelongsTo<Option<super::user::Entity>>")]
    fn single_relations_are_nullable_refs(#[case] ty: &str) {
        let ty: Type = syn::parse_str(ty).unwrap();
        let SchemaRef::Inline(schema) =
            parse_type_to_schema_ref(&ty, &relation_known(), &empty_struct_definitions())
        else {
            panic!("expected an inline nullable reference");
        };
        assert_eq!(
            schema.ref_path.as_deref(),
            Some("#/components/schemas/User")
        );
        assert_eq!(schema.nullable, Some(true));
    }

    #[test]
    fn test_parse_type_to_schema_ref_has_one_fallback() {
        // HasOne<i32> should fallback to generic object (no Entity)
        let ty: Type = syn::parse_str("HasOne<i32>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Inline(schema) => {
                // Fallback: generic object
                assert_eq!(schema.schema_type, Some(SchemaType::Object));
                assert!(schema.ref_path.is_none());
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for HasOne fallback"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_has_one_non_entity_path() {
        // HasOne<crate::models::User> - path doesn't end with Entity
        let ty: Type = syn::parse_str("HasOne<crate::models::User>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Inline(schema) => {
                // Fallback: generic object since not "Entity", nullable (an
                // unloaded relation serializes as `null`).
                assert_eq!(schema.schema_type, Some(SchemaType::Object));
                assert_eq!(schema.nullable, Some(true));
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema"),
        }
    }

    // Coverage tests for HasMany<Entity> handling
    #[test]
    fn test_parse_type_to_schema_ref_has_many_entity() {
        // HasMany<super::comment::Entity> should produce array of refs
        let ty: Type = syn::parse_str("HasMany<super::comment::Entity>").unwrap();
        let schema_ref =
            parse_type_to_schema_ref(&ty, &relation_known(), &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Inline(schema) => {
                // Should be array type
                assert_eq!(schema.schema_type, Some(SchemaType::Array));
                // Items should be ref to CommentSchema
                if let Some(SchemaRef::Ref(items_ref)) = schema.items.as_ref() {
                    assert_eq!(items_ref.ref_path, "#/components/schemas/Comment");
                } else {
                    panic!("Expected items to be a $ref");
                }
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for HasMany"),
        }
    }

    /// sea-orm serializes `HasMany::Unloaded` as `null`, so every form is a
    /// nullable array.
    #[rstest::rstest]
    #[case::entity("has_many_entity", "HasMany<super::comment::Entity>")]
    #[case::fallback("has_many_fallback", "HasMany<String>")]
    #[case::no_type_argument("has_many_lifetime_only", "HasMany<'a>")]
    fn has_many_is_nullable(#[case] name: &str, #[case] src: &str) {
        let ty: Type = syn::parse_str(src).unwrap();
        let schema_ref =
            parse_type_to_schema_ref(&ty, &relation_known(), &empty_struct_definitions());
        insta::assert_snapshot!(
            format!("has_many_nullable_{name}"),
            serde_json::to_string_pretty(&schema_ref).unwrap()
        );
    }

    /// serde writes `Result<T, E>` externally tagged: `{"Ok": T}` / `{"Err": E}`;
    /// without both type arguments it is any value.
    #[rstest::rstest]
    #[case::both("result_both", "Result<String, i32>")]
    #[case::one_argument("result_one_argument", "Result<String>")]
    #[case::lifetime_argument("result_lifetime_argument", "Result<'static, String>")]
    fn result_is_externally_tagged(#[case] name: &str, #[case] src: &str) {
        let ty: Type = syn::parse_str(src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        insta::assert_snapshot!(
            format!("result_schema_{name}"),
            serde_json::to_string_pretty(&schema_ref).unwrap()
        );
    }

    #[test]
    fn test_parse_type_to_schema_ref_has_many_fallback() {
        // HasMany<String> should fallback to array of objects
        let ty: Type = syn::parse_str("HasMany<String>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Inline(schema) => {
                assert_eq!(schema.schema_type, Some(SchemaType::Array));
                // Items should be inline object
                if let Some(SchemaRef::Inline(items)) = schema.items.as_ref() {
                    assert_eq!(items.schema_type, Some(SchemaType::Object));
                } else {
                    panic!("Expected inline items for HasMany fallback");
                }
            }
            SchemaRef::Ref(_) => panic!("Expected inline schema for HasMany fallback"),
        }
    }

    // Coverage tests for Schema path resolution
    #[test]
    fn test_parse_type_to_schema_ref_module_schema_path_pascal() {
        // crate::models::user::Schema should resolve to UserSchema if in known_schemas
        let mut known = HashSet::new();
        known.insert("UserSchema".to_string());
        let ty: Type = syn::parse_str("crate::models::user::Schema").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Ref(reference) => {
                assert_eq!(reference.ref_path, "#/components/schemas/UserSchema");
            }
            SchemaRef::Inline(_) => panic!("Expected $ref for module::Schema"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_module_schema_path_lower() {
        // crate::models::user::Schema should resolve to userSchema if PascalCase not found
        let mut known = HashSet::new();
        known.insert("userSchema".to_string());
        let ty: Type = syn::parse_str("crate::models::user::Schema").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Ref(reference) => {
                assert_eq!(reference.ref_path, "#/components/schemas/userSchema");
            }
            SchemaRef::Inline(_) => panic!("Expected $ref for module::Schema with lowercase"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_module_schema_path_fallback() {
        // crate::models::user::Schema with no known schemas should use Schema as-is
        let ty: Type = syn::parse_str("crate::models::user::Schema").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        // Falls through to unknown type handling
        match schema_ref {
            SchemaRef::Inline(schema) => {
                // Unknown custom type defaults to any value
                assert_eq!(schema.schema_type, None);
            }
            SchemaRef::Ref(_) => panic!("Expected inline for unknown Schema type"),
        }
    }

    #[test]
    fn test_parse_type_to_schema_ref_bare_known_schema_is_a_ref() {
        // A bare `Schema` (one segment) takes the generic known-schema path; the
        // `module::Schema` branch is covered by `..._module_schema_path_pascal`.
        let ty: Type = syn::parse_str("Schema").unwrap();

        let mut known = HashSet::new();
        known.insert("Schema".to_string());

        let schema_ref = parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions());
        match schema_ref {
            SchemaRef::Ref(reference) => {
                assert_eq!(reference.ref_path, "#/components/schemas/Schema");
            }
            SchemaRef::Inline(_) => panic!("Expected $ref for Schema type"),
        }
    }

    // Tests for date/time types from chrono crate
    // (offset-less types carry no `date-time` / `time` format: RFC 3339
    // requires the offset; bare `DateTime` is sea-orm's naive alias)
    #[rstest]
    #[case("DateTime", None)]
    #[case("DateTime<Utc>", Some("date-time"))]
    #[case("NaiveDateTime", None)]
    #[case("DateTimeWithTimeZone", Some("date-time"))]
    #[case("DateTimeUtc", Some("date-time"))]
    #[case("DateTimeLocal", Some("date-time"))]
    #[case("NaiveDate", Some("date"))]
    #[case("NaiveTime", None)]
    fn test_parse_type_to_schema_ref_chrono_date_time_types(
        #[case] ty_name: &str,
        #[case] expected_format: Option<&str>,
    ) {
        let ty: Type = syn::parse_str(ty_name).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(
                schema.schema_type,
                Some(SchemaType::String),
                "Type {ty_name} should be string schema"
            );
            assert_eq!(
                schema.format.as_deref(),
                expected_format,
                "Type {ty_name} format"
            );
        } else {
            panic!("Expected inline schema for {ty_name}");
        }
    }

    // Tests for date/time types from time crate
    #[rstest]
    #[case("OffsetDateTime", None)]
    #[case("PrimitiveDateTime", None)]
    #[case("Date", Some("date"))]
    #[case("Time", None)]
    fn test_parse_type_to_schema_ref_time_crate_types(
        #[case] ty_name: &str,
        #[case] expected_format: Option<&str>,
    ) {
        let ty: Type = syn::parse_str(ty_name).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(
                schema.schema_type,
                Some(SchemaType::String),
                "Type {ty_name} should be string schema"
            );
            assert_eq!(
                schema.format.as_deref(),
                expected_format,
                "Type {ty_name} format"
            );
        } else {
            panic!("Expected inline schema for {ty_name}");
        }
    }

    /// `Duration` spellings and `serde_json::Value` map to their serde wire
    /// shapes (std `{secs, nanos}`, any-value `{}` when ambiguous).
    #[rstest]
    #[case::bare_duration("bare_duration", "Duration")]
    #[case::std_duration("std_duration", "std::time::Duration")]
    #[case::core_duration("core_duration", "core::time::Duration")]
    #[case::option_duration("option_duration", "Option<Duration>")]
    #[case::time_crate_duration("time_crate_duration", "time::Duration")]
    #[case::chrono_duration("chrono_duration", "chrono::Duration")]
    #[case::other_three_segment_duration("other_three_segment_duration", "a::b::Duration")]
    #[case::std_other_duration("std_other_duration", "std::other::Duration")]
    #[case::json_value("json_value", "serde_json::Value")]
    #[case::bare_value("bare_value", "Value")]
    #[case::option_value("option_value", "Option<serde_json::Value>")]
    #[case::reexported_value("reexported_value", "vespera::serde_json::Value")]
    #[case::other_value("other_value", "other::Value")]
    #[case::sea_orm_bare_json("sea_orm_bare_json", "Json")]
    #[case::sea_orm_prelude_json("sea_orm_prelude_json", "sea_orm::prelude::Json")]
    #[case::sea_orm_option_json("sea_orm_option_json", "Option<Json>")]
    #[case::sea_orm_json_value("sea_orm_json_value", "JsonValue")]
    #[case::sea_orm_qualified_json_value("sea_orm_qualified_json_value", "sea_orm::JsonValue")]
    #[case::axum_json_wrapper("axum_json_wrapper", "Json<User>")]
    #[case::generic_value("generic_value", "serde_json::Value<T>")]
    fn duration_and_json_value_shapes(#[case] name: &str, #[case] ty_src: &str) {
        let ty: Type = syn::parse_str(ty_src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        insta::assert_snapshot!(
            format!("wire_shape_{name}"),
            format!(
                "{ty_src} => {}",
                serde_json::to_string(&schema_ref).unwrap()
            )
        );
    }

    /// A user schema named like a JSON value keeps its `$ref`, also through
    /// a path, unless the path names `serde_json` / `sea_orm`.
    #[rstest]
    #[case::value("Value", "Value", true)]
    #[case::json_value("JsonValue", "JsonValue", true)]
    #[case::qualified_json("Json", "crate::models::Json", true)]
    #[case::qualified_json_value("JsonValue", "models::JsonValue", true)]
    #[case::sea_orm_json("Json", "sea_orm::prelude::Json", false)]
    #[case::serde_json_value("Value", "serde_json::Value", false)]
    // R62-MR4-L1: a `crate` / `self` root is this crate's own module, so a
    // user `Value` / `Map` named through it keeps its `$ref` too.
    #[case::crate_rooted_serde_json_value("Value", "crate::serde_json::Value", true)]
    #[case::crate_rooted_serde_json_map("Map", "crate::serde_json::Map", true)]
    #[case::self_rooted_serde_json_map("Map", "self::serde_json::Map", true)]
    // R79-P4-L1: the same crate-rooted guard covers SeaORM's aliases.
    #[case::crate_rooted_sea_orm_json("Json", "crate::sea_orm::Json", true)]
    fn known_value_schema_keeps_its_ref(
        #[case] name: &str,
        #[case] ty: &str,
        #[case] is_ref: bool,
    ) {
        let known: HashSet<String> = HashSet::from([name.to_string()]);
        let ty: Type = syn::parse_str(ty).unwrap();
        assert_eq!(
            matches!(
                parse_type_to_schema_ref(&ty, &known, &empty_struct_definitions()),
                SchemaRef::Ref(_)
            ),
            is_ref
        );
    }

    // Test for qualified chrono types (e.g., chrono::DateTime<Utc>)
    #[test]
    fn test_parse_type_to_schema_ref_qualified_chrono_types() {
        // Test with module-qualified paths
        let qualified_types = vec![
            ("chrono::DateTime<chrono::Utc>", "date-time"),
            ("chrono::NaiveDate", "date"),
        ];

        for (ty_str, expected_format) in qualified_types {
            let ty: Type = syn::parse_str(ty_str).unwrap();
            let schema_ref =
                parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

            if let SchemaRef::Inline(schema) = schema_ref {
                assert_eq!(
                    schema.schema_type,
                    Some(SchemaType::String),
                    "Type {ty_str} should be string schema"
                );
                assert_eq!(
                    schema.format,
                    Some(expected_format.to_string()),
                    "Type {ty_str} should have format {expected_format}"
                );
            } else {
                panic!("Expected inline schema for {ty_str}");
            }
        }
    }

    // Test for Option<date/time type> (ensures nullable is preserved)
    #[rstest]
    #[case("Option<DateTime<Utc>>", "date-time")]
    #[case("Option<NaiveDate>", "date")]
    fn test_parse_type_to_schema_ref_optional_date_time_types(
        #[case] ty_str: &str,
        #[case] expected_format: &str,
    ) {
        let ty: Type = syn::parse_str(ty_str).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::String));
            assert_eq!(schema.format, Some(expected_format.to_string()));
            assert_eq!(schema.nullable, Some(true), "{ty_str} should be nullable");
        } else {
            panic!("Expected inline schema for {ty_str}");
        }
    }

    // Test for Vec<date/time type> (array of date/time values)
    #[test]
    fn test_parse_type_to_schema_ref_vec_date_time_types() {
        let ty: Type = syn::parse_str("Vec<DateTime<Utc>>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::Array));
            if let Some(SchemaRef::Inline(items)) = schema.items.as_ref() {
                assert_eq!(items.schema_type, Some(SchemaType::String));
                assert_eq!(items.format, Some("date-time".to_string()));
            } else {
                panic!("Expected inline items schema");
            }
        } else {
            panic!("Expected inline schema for Vec<DateTime<Utc>>");
        }
    }

    // Test for Box<date/time type> (should be transparent)
    #[test]
    fn test_parse_type_to_schema_ref_box_date_time_types() {
        let ty: Type = syn::parse_str("Box<NaiveDate>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());

        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::String));
            assert_eq!(schema.format, Some("date".to_string()));
        } else {
            panic!("Expected inline schema for Box<NaiveDate>");
        }
    }

    // Test generic struct with date/time type parameter (lines 289, 302)
    #[test]
    fn test_parse_type_to_schema_ref_generic_with_date_time_parameter() {
        let mut known_schemas = HashSet::new();
        known_schemas.insert("Event".to_string());

        let mut struct_definitions = HashMap::new();
        // Generic struct with a date/time type parameter
        struct_definitions.insert(
            "Event".to_string(),
            "struct Event<T> { timestamp: T, name: String }".to_string(),
        );

        // Concrete instantiation with DateTime
        let ty: Type = syn::parse_str("Event<DateTime<Utc>>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &struct_definitions);

        if let SchemaRef::Inline(schema) = schema_ref {
            let props = schema.properties.as_ref().unwrap();

            // Check timestamp field is DateTime with correct format
            let timestamp_schema = props.get("timestamp").unwrap();
            if let SchemaRef::Inline(ts) = timestamp_schema {
                assert_eq!(ts.schema_type, Some(SchemaType::String));
                assert_eq!(ts.format, Some("date-time".to_string()));
            } else {
                panic!("Expected inline schema for timestamp field");
            }

            // Check name field is String
            let name_schema = props.get("name").unwrap();
            if let SchemaRef::Inline(n) = name_schema {
                assert_eq!(n.schema_type, Some(SchemaType::String));
            } else {
                panic!("Expected inline schema for name field");
            }
        } else {
            panic!("Expected inline schema for generic Event<DateTime>");
        }
    }

    // Test multiple generic parameters with date/time types
    #[test]
    fn test_parse_type_to_schema_ref_generic_multiple_date_time_params() {
        let mut known_schemas = HashSet::new();
        known_schemas.insert("TimeRange".to_string());

        let mut struct_definitions = HashMap::new();
        struct_definitions.insert(
            "TimeRange".to_string(),
            "struct TimeRange<T, U> { start: T, end: U }".to_string(),
        );

        let ty: Type = syn::parse_str("TimeRange<DateTime<Utc>, NaiveDate>").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known_schemas, &struct_definitions);

        if let SchemaRef::Inline(schema) = schema_ref {
            let props = schema.properties.as_ref().unwrap();

            // Check start field is DateTime
            let start = props.get("start").unwrap();
            if let SchemaRef::Inline(s) = start {
                assert_eq!(s.format, Some("date-time".to_string()));
            } else {
                panic!("Expected inline for start");
            }

            // Check end field is NaiveDate
            let end = props.get("end").unwrap();
            if let SchemaRef::Inline(e) = end {
                assert_eq!(e.format, Some("date".to_string()));
            } else {
                panic!("Expected inline for end");
            }
        } else {
            panic!("Expected inline schema for TimeRange");
        }
    }

    #[rstest]
    #[case("i8")]
    #[case("i16")]
    #[case("i32")]
    #[case("i64")]
    #[case("u8")]
    #[case("u16")]
    #[case("u32")]
    #[case("u64")]
    #[case("f32")]
    #[case("f64")]
    #[case("bool")]
    #[case("String")]
    #[case("str")]
    fn test_is_primitive_type_positive(#[case] ty_src: &str) {
        let ty: Type = syn::parse_str(ty_src).unwrap();
        assert!(is_primitive_type(&ty), "{ty_src} should be primitive");
    }

    #[rstest]
    #[case("Vec")]
    #[case("Option")]
    #[case("HashMap")]
    #[case("MyStruct")]
    fn test_is_primitive_type_negative_single_segment(#[case] ty_src: &str) {
        let ty: Type = syn::parse_str(ty_src).unwrap();
        assert!(!is_primitive_type(&ty), "{ty_src} should NOT be primitive");
    }

    #[test]
    fn test_is_primitive_type_tuple_type() {
        let ty: Type = syn::parse_str("(i32, bool)").unwrap();
        assert!(!is_primitive_type(&ty));
    }

    // ========== Coverage: FieldData / NamedTempFile binary format ==========

    #[test]
    fn test_parse_type_field_data_binary_format() {
        let ty: Type = syn::parse_str("FieldData").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::String));
            assert_eq!(schema.format, Some("binary".to_string()));
        } else {
            panic!("Expected inline schema for FieldData");
        }
    }

    #[test]
    fn test_parse_type_named_temp_file_binary_format() {
        let ty: Type = syn::parse_str("NamedTempFile").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::String));
            assert_eq!(schema.format, Some("binary".to_string()));
        } else {
            panic!("Expected inline schema for NamedTempFile");
        }
    }

    // ========== Coverage: StatusCode → integer ==========

    #[test]
    fn test_parse_type_status_code_integer() {
        let ty: Type = syn::parse_str("StatusCode").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::Integer));
        } else {
            panic!("Expected inline schema for StatusCode");
        }
    }

    #[test]
    fn test_parse_type_qualified_status_code_integer() {
        // axum::http::StatusCode should also map to integer (last segment matching)
        let ty: Type = syn::parse_str("axum::http::StatusCode").unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(schema.schema_type, Some(SchemaType::Integer));
        } else {
            panic!("Expected inline schema for axum::http::StatusCode");
        }
    }

    // ========== Coverage: non-generic wrapper types without angle brackets ==========

    #[rstest]
    #[case("Option")]
    #[case("Result")]
    #[case("Path")]
    #[case("Query")]
    #[case("Header")]
    fn test_parse_type_non_generic_wrappers_return_any(#[case] ty_src: &str) {
        let ty: Type = syn::parse_str(ty_src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        if let SchemaRef::Inline(schema) = schema_ref {
            assert_eq!(
                schema.schema_type, None,
                "{ty_src} without generics carries no payload type: any value"
            );
        } else {
            panic!("Expected inline schema for {ty_src}");
        }
    }

    // ========== Coverage: recursion depth limit ==========

    #[test]
    fn test_recursion_depth_limit_returns_any_value() {
        SCHEMA_RECURSION_DEPTH.with(|depth| {
            let previous = depth.get();
            depth.set(MAX_SCHEMA_RECURSION_DEPTH);
            let ty: Type = syn::parse_str("String").unwrap();
            let schema_ref =
                parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
            // Any value (`{}` plus the description), never `{type: object}`:
            // the leaf may be a string or a number.
            if let SchemaRef::Inline(schema) = &schema_ref {
                let value = serde_json::to_value(&**schema).unwrap();
                assert_eq!(value.as_object().unwrap().len(), 1, "{value}");
                assert!(value["description"].is_string(), "{value}");
            } else {
                panic!("Expected inline schema at max recursion depth");
            }
            // Restore
            depth.set(previous);
        });
    }

    #[test]
    fn test_recursion_depth_resets_after_call() {
        SCHEMA_RECURSION_DEPTH.with(|depth| {
            assert_eq!(depth.get(), 0, "Depth should start at 0");
        });
        let ty: Type = syn::parse_str("Vec<Option<String>>").unwrap();
        let _ = parse_type_to_schema_ref(&ty, &empty_known(), &empty_struct_definitions());
        SCHEMA_RECURSION_DEPTH.with(|depth| {
            assert_eq!(depth.get(), 0, "Depth should reset to 0 after call");
        });
    }
}
