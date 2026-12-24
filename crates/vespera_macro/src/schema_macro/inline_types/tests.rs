use rstest::rstest;

use super::*;

// ── Test support ─────────────────────────────────────────────────────

/// Render generated item tokens as formatted Rust source so snapshots
/// review like real code instead of a single token-soup line.
fn pretty(tokens: &proc_macro2::TokenStream) -> String {
    let file: syn::File =
        syn::parse2(tokens.clone()).expect("generated tokens must parse as Rust items");
    prettyplease::unparse(&file)
}

/// Compact [`InlineField`] constructor for table-driven cases.
fn field(name: &str, ty: proc_macro2::TokenStream, attrs: Vec<syn::Attribute>) -> InlineField {
    InlineField {
        name: syn::Ident::new(name, proc_macro2::Span::call_site()),
        ty,
        attrs,
    }
}

/// Compact [`InlineRelationType`] constructor for table-driven cases.
fn inline(name: &str, rename_all: &str, fields: Vec<InlineField>) -> InlineRelationType {
    InlineRelationType {
        type_name: syn::Ident::new(name, proc_macro2::Span::call_site()),
        fields,
        rename_all: RenameAll {
            serialize: Some(rename_all.to_string()),
            deserialize: Some(rename_all.to_string()),
        },
        serde_path_error: None,
    }
}

/// Compact [`RelationFieldInfo`] constructor — the original tests
/// repeated this 10-line struct literal a dozen times.
fn rel(
    field_name: &str,
    relation_type: &str,
    schema_path: proc_macro2::TokenStream,
) -> RelationFieldInfo {
    RelationFieldInfo {
        field_name: syn::Ident::new(field_name, proc_macro2::Span::call_site()),
        relation_type: relation_type.to_string(),
        schema_path,
        is_optional: false,
        inline_type_info: None,
        relation_enum: None,
        fk_column: None,
        fk_optional: true,
        fk_to: None,
        via_rel: None,
        adapter: false,
    }
}

/// Sorted field names of a generated inline type — list equality
/// asserts both inclusions and exclusions in one comparison.
fn field_names(inline_type: &InlineRelationType) -> Vec<String> {
    let mut names: Vec<String> = inline_type
        .fields
        .iter()
        .map(|f| f.name.to_string())
        .collect();
    names.sort();
    names
}

const MEMO_MODULE: [&str; 3] = ["crate", "models", "memo"];

fn module_path(segments: &[&str]) -> Vec<String> {
    segments.iter().map(ToString::to_string).collect()
}

/// Run `body` with `CARGO_MANIFEST_DIR` pointing at `dir`, restoring
/// the original value afterwards.
fn with_manifest_dir<T>(dir: &std::path::Path, body: impl FnOnce() -> T) -> T {
    let _env_guard = crate::env_access::test_env::set_var("CARGO_MANIFEST_DIR", dir);
    body()
}

// ── generate_inline_type_definition: snapshot the full output ───────
//
// The generated struct IS the contract — snapshotting the whole
// pretty-printed item locks derives, serde attributes, field types,
// and rename_all in one reviewable artifact, instead of probing a
// handful of `contains` substrings around unverified output.

#[rstest]
#[case::two_plain_fields_camel_case(
        "two_plain_fields_camel_case",
        inline(
            "UserInline",
            "camelCase",
            vec![field("id", quote!(i32), vec![]), field("name", quote!(String), vec![])],
        )
    )]
#[case::field_attr_rename_snake_case(
        "field_attr_rename_snake_case",
        inline(
            "TestType",
            "snake_case",
            vec![field(
                "field",
                quote!(String),
                vec![syn::parse_quote!(#[serde(rename = "renamed")])],
            )],
        )
    )]
#[case::empty_fields("empty_fields", inline("EmptyType", "camelCase", vec![]))]
#[case::multiple_field_attrs_pascal_case(
        "multiple_field_attrs_pascal_case",
        inline(
            "MultiAttrType",
            "PascalCase",
            vec![field(
                "field",
                quote!(String),
                vec![
                    syn::parse_quote!(#[serde(default)]),
                    syn::parse_quote!(#[serde(skip_serializing_if = "Option::is_none")]),
                ],
            )],
        )
    )]
#[case::complex_field_types(
        "complex_field_types",
        inline(
            "ComplexType",
            "camelCase",
            vec![
                field("id", quote!(i32), vec![]),
                field("tags", quote!(Vec<String>), vec![]),
                field(
                    "metadata",
                    quote!(Option<std::collections::HashMap<String, serde_json::Value>>),
                    vec![],
                ),
            ],
        )
    )]
#[case::doc_attribute(
        "doc_attribute",
        inline(
            "DocType",
            "camelCase",
            vec![field(
                "documented_field",
                quote!(String),
                vec![syn::parse_quote!(#[doc = "This is a documented field"])],
            )],
        )
    )]
fn generate_inline_type_definition_snapshot(
    #[case] snapshot_name: &str,
    #[case] inline_type: InlineRelationType,
) {
    // Explicit snapshot name per case: insta's auto-naming counts
    // duplicate assertions per *function* in execution order, which
    // shuffles across parallel rstest cases.
    insta::assert_snapshot!(
        snapshot_name,
        pretty(&generate_inline_type_definition(&inline_type))
    );
}

#[test]
fn inline_relation_type_struct_holds_constructor_inputs() {
    let inline_type = inline("TestRelation", "SCREAMING_SNAKE_CASE", vec![]);
    assert_eq!(inline_type.type_name.to_string(), "TestRelation");
    assert_eq!(
        inline_type.rename_all.attr().to_string(),
        "# [serde (rename_all = \"SCREAMING_SNAKE_CASE\")]"
    );
    assert!(inline_type.fields.is_empty());
}

// ── generate_inline_relation_type_from_def ──────────────────────────

#[test]
fn from_def_has_many_is_not_circular() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub name: String,
            pub memos: HasMany<memo::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        None,
        model_def,
    );
    assert!(result.is_none(), "HasMany back-references are not circular");
}

#[test]
fn from_def_belongs_to_is_circular_and_strips_the_relation() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub name: String,
            pub memo: BelongsTo<memo::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        None,
        model_def,
    )
    .expect("BelongsTo back-reference is circular");

    assert_eq!(result.type_name.to_string(), "MemoSchema_User");
    assert_eq!(field_names(&result), ["id", "name"]);
}

/// A plain field of the source's own schema leads back to it as a relation
/// does: it makes the inline type necessary and is left out of it.
#[rstest]
#[case::module_known(quote!(crate::models::user::Schema))]
#[case::by_name(quote!(super::user::Schema))]
fn from_def_strips_a_plain_field_of_the_source_schema(
    #[case] schema_path: proc_macro2::TokenStream,
) {
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", schema_path),
        &module_path(&MEMO_MODULE),
        None,
        "pub struct Model { pub id: i32, pub last: Option<Box<super::memo::Schema>> }",
    )
    .expect("the field leads back to the source");
    assert_eq!(field_names(&result), ["id"]);
}

#[test]
fn from_def_no_circular_reference_returns_none() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub name: String
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("TestSchema", proc_macro2::Span::call_site()),
        &mut rel("other", "BelongsTo", quote!(super::other::Schema)),
        &module_path(&["crate", "models", "test"]),
        None,
        model_def,
    );
    assert!(result.is_none(), "no circular fields means no inline type");
}

#[test]
fn from_def_schema_name_override_names_the_inline_type() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub memo: BelongsTo<memo::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("Schema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        Some("MemoSchema"),
        model_def,
    )
    .expect("circular reference present");
    assert_eq!(result.type_name.to_string(), "MemoSchema_User");
}

#[test]
fn from_def_invalid_model_source_returns_none() {
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("TestSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&["crate"]),
        None,
        "invalid rust code",
    );
    assert!(result.is_none());
}

#[test]
fn from_def_skips_every_relation_typed_field() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub name: String,
            pub memo: BelongsTo<memo::Entity>,
            pub posts: HasMany<post::Entity>,
            pub profile: HasOne<profile::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        None,
        model_def,
    )
    .expect("circular reference present");
    assert_eq!(
        field_names(&result),
        ["id", "name"],
        "circular AND non-circular relation fields must all be stripped"
    );
}

#[test]
fn from_def_skips_serde_skip_fields() {
    let model_def = r"pub struct Model {
            pub id: i32,
            #[serde(skip)]
            pub internal_cache: String,
            pub name: String,
            pub memo: BelongsTo<memo::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        None,
        model_def,
    )
    .expect("circular reference present");
    assert_eq!(field_names(&result), ["id", "name"]);
}

#[test]
fn from_def_converts_datetime_types() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub name: String,
            pub created_at: DateTimeWithTimeZone,
            pub memo: BelongsTo<memo::Entity>
        }";
    let result = generate_inline_relation_type_from_def(
        &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
        &mut rel("user", "BelongsTo", quote!(super::user::Schema)),
        &module_path(&MEMO_MODULE),
        None,
        model_def,
    )
    .expect("circular reference present");

    let created_at = result
        .fields
        .iter()
        .find(|f| f.name == "created_at")
        .expect("created_at field should exist");
    insta::assert_snapshot!("from_def_created_at_type", created_at.ty.to_string());
}

// ── generate_inline_relation_type_no_relations_from_def ─────────────

#[test]
fn no_relations_from_def_strips_relations() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub title: String,
            pub user: BelongsTo<user::Entity>,
            pub comments: HasMany<comment::Entity>
        }";
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("UserSchema", proc_macro2::Span::call_site()),
        &rel("memos", "HasMany", quote!(super::memo::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("plain fields remain");

    assert_eq!(result.type_name.to_string(), "UserSchema_Memos");
    assert_eq!(field_names(&result), ["id", "title"]);
}

#[test]
fn no_relations_from_def_skips_serde_skip_fields() {
    let model_def = r"pub struct Model {
            pub id: i32,
            #[serde(skip)]
            pub internal: String,
            pub name: String
        }";
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("TestSchema", proc_macro2::Span::call_site()),
        &rel("items", "HasMany", quote!(super::item::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("plain fields remain");
    assert_eq!(field_names(&result), ["id", "name"]);
}

#[test]
fn no_relations_from_def_schema_name_override_names_the_inline_type() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub title: String
        }";
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("Schema", proc_macro2::Span::call_site()),
        &rel("memos", "HasMany", quote!(super::memo::Schema)),
        &[],
        Some("UserSchema"),
        model_def,
    )
    .expect("plain fields remain");
    assert_eq!(result.type_name.to_string(), "UserSchema_Memos");
}

#[test]
fn no_relations_from_def_converts_datetime_types() {
    let model_def = r"pub struct Model {
            pub id: i32,
            pub title: String,
            pub created_at: DateTimeWithTimeZone,
            pub updated_at: Option<DateTimeWithTimeZone>,
            pub user: BelongsTo<user::Entity>
        }";
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("UserSchema", proc_macro2::Span::call_site()),
        &rel("memos", "HasMany", quote!(super::memo::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("plain fields remain");

    let ty_of = |name: &str| {
        result
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("{name} field should exist"))
            .ty
            .to_string()
    };
    insta::assert_snapshot!(
        "no_relations_datetime_types",
        format!(
            "created_at: {}\nupdated_at: {}",
            ty_of("created_at"),
            ty_of("updated_at"),
        )
    );
}

// ── InlineRelationType::construction ────────────────────────────────

// The exact construction is the contract: the type's own fields, in
// declaration order (never a relation / `serde(skip)` one), and a field's
// `#[cfg(..)]` kept on its assignment.
#[rstest]
#[case::with_fields(
    "pub struct Model { pub id: i32, pub name: String, pub memos: HasMany<memo::Entity>, }",
    "UserSchema_Kind { id : r . id , name : r . name }"
)]
#[case::skips_serde_skip(
    "pub struct Model { pub id: i32, #[serde(skip)] pub internal: String, }",
    "UserSchema_Kind { id : r . id }"
)]
#[case::raw_field(
    "pub struct Model { pub r#type: i32, }",
    "UserSchema_Kind { r#type : r . r#type }"
)]
#[case::no_field_left(
    "pub struct Model { pub memos: HasMany<memo::Entity>, }",
    "UserSchema_Kind { }"
)]
#[case::keeps_cfg(
    r#"pub struct Model { pub id: i32, #[cfg(feature = "x")] #[doc = "d"] pub extra: i32, }"#,
    "UserSchema_Kind { id : r . id , # [cfg (feature = \"x\")] extra : r . extra }"
)]
// M2 (round 16): the inline type hoists a `cfg_attr(p, cfg(q))`, so the
// assignment is gated alike (it was emitted unconditionally: E0560).
#[case::hoists_cfg_attr_cfg(
    r#"pub struct Model { pub id: i32, #[cfg_attr(feature = "a", cfg(feature = "b"), doc = "d")] pub note: String, }"#,
    "UserSchema_Kind { id : r . id , # [cfg (any (not (feature = \"a\") , feature = \"b\"))] note : r . note }"
)]
fn construction_reads_the_kept_fields(#[case] model_def: &str, #[case] expected: &str) {
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::parse_quote!(UserSchema),
        &rel("kind", "HasMany", quote!(super::memo::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("a named struct has an inline type");
    assert_eq!(result.construction().to_string(), expected);
}

/// The parse that looks for circular fields also decides whether `to` is the
/// target's whole primary key (`fk_to` dropped: `find_by_id`), circular or not.
#[rstest]
#[case::whole_key("#[sea_orm(primary_key)] pub id: i32, pub code: String", "id", None)]
#[case::raw_key("#[sea_orm(primary_key)] pub r#type: i32", "type", None)]
#[case::unique_column(
    "#[sea_orm(primary_key)] pub id: i32, pub code: String",
    "code",
    Some("code")
)]
#[case::half_a_key(
    "#[sea_orm(primary_key)] pub id: i32, #[sea_orm(primary_key)] pub tenant: i32",
    "id",
    Some("id")
)]
#[case::no_declared_key("pub id: i32", "id", Some("id"))]
fn to_naming_the_whole_primary_key_is_dropped(
    #[case] fields: &str,
    #[case] to: &str,
    #[case] expected: Option<&str>,
    #[values("", ", pub memo: BelongsTo<super::memo::Entity>")] back: &str,
) {
    let mut info = rel("user", "BelongsTo", quote!(crate::models::user::Schema));
    info.fk_to = Some(to.to_string());
    let result = generate_inline_relation_type_from_def(
        &syn::parse_quote!(MemoSchema),
        &mut info,
        &module_path(&MEMO_MODULE),
        None,
        &format!("pub struct Model {{ {fields}{back} }}"),
    );
    assert_eq!(result.is_some(), !back.is_empty());
    assert_eq!(info.fk_to.as_deref(), expected);
}

// ── File-lookup variants (CARGO_MANIFEST_DIR + temp project) ────────

#[test]
fn file_lookup_generates_inline_type_for_circular_model() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    std::fs::write(
        models_dir.join("user.rs"),
        r"
    pub struct Model {
        pub id: i32,
        pub name: String,
        pub memo: BelongsTo<memo::Entity>,
    }
    ",
    )
    .unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type(
            &syn::Ident::new("MemoSchema", proc_macro2::Span::call_site()),
            &mut rel("user", "BelongsTo", quote!(crate::models::user::Schema)),
            &module_path(&MEMO_MODULE),
            None,
        )
    })
    .expect("circular reference present");

    assert_eq!(result.type_name.to_string(), "MemoSchema_User");
    assert_eq!(field_names(&result), ["id", "name"]);
}

/// Raw module segments (`r#type`) and a raw parent name are un-raw'd
/// (circular detection and the inline type used to miss them), the kept
/// fields' serde paths are re-rooted at the target module (M14) and their
/// `#[cfg]` is kept (L21).
#[test]
fn raw_paths_reroot_and_cfg() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    std::fs::write(
        models_dir.join("type.rs"),
        r#"
    pub fn fallback() -> String { String::new() }
    pub struct Model {
        pub id: i32,
        #[serde(default = "fallback")]
        #[schema(default = "none")]
        #[sea_orm(column_type = "Text")]
        #[cfg(feature = "x")]
        #[cfg_attr(feature = "y", serde(rename = "tag", default = "fallback"), schema(min_length = 1))]
        pub label: String,
        pub memo: BelongsTo<super::memo::Entity>,
    }
    "#,
    )
    .unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type(
            &syn::Ident::new_raw("Memo", proc_macro2::Span::call_site()),
            &mut rel("kind", "BelongsTo", quote!(crate::models::r#type::Schema)),
            &module_path(&MEMO_MODULE),
            None,
        )
    })
    .expect("circular reference through the raw module path");

    assert_eq!(result.type_name.to_string(), "Memo_Kind");
    assert_eq!(field_names(&result), ["id", "label"]);
    let label = &result.fields[1].attrs;
    let rendered = quote!(#(#label)*).to_string();
    assert_eq!(
        rendered,
        "# [serde (default = \"crate::models::r#type::fallback\")] # [schema (default = \"none\")] # [cfg (feature = \"x\")] \
         # [cfg_attr (feature = \"y\" , serde (rename = \"tag\" , default = \"crate::models::r#type::fallback\"))] \
         # [cfg_attr (feature = \"y\" , schema (min_length = 1))]",
        "the `cfg_attr` serde / schema items (L5) used to be dropped"
    );
}

/// SM35-3-M1: a `schema(value_type = T)` naming a type local to the source
/// model is re-rooted at that module, so the inline type (emitted at the
/// call site) resolves it. So is `Self`, which is the model there and not the
/// inline type.
#[rstest]
#[case::value_type(
    "#[schema(value_type = Wire, nullable)] pub code: Wire",
    "# [schema (value_type = crate :: models :: r#type :: Wire , nullable)] \
     crate :: models :: r#type :: Wire"
)]
#[case::own_name(
    "#[serde(default = \"Self::none\")] pub code: Option<Box<Self>>",
    "# [serde (default = \"crate::models::r#type::Model::none\")] \
     Option < Box < crate :: models :: r#type :: Model > >"
)]
fn names_of_the_model_reroot_in_the_inline_type(#[case] field: &str, #[case] expected: &str) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    std::fs::write(
        models_dir.join("type.rs"),
        format!(
            "pub struct Wire;\npub struct Model {{ pub id: i32, {field}, pub memo: BelongsTo<super::memo::Entity> }}\n"
        ),
    )
    .unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type(
            &syn::Ident::new_raw("Memo", proc_macro2::Span::call_site()),
            &mut rel("kind", "BelongsTo", quote!(crate::models::r#type::Schema)),
            &module_path(&MEMO_MODULE),
            None,
        )
    })
    .expect("circular reference through the raw module path");

    let code = result
        .fields
        .iter()
        .find(|field| field.name == "code")
        .expect("the `code` field is carried");
    let (attrs, ty) = (&code.attrs, &code.ty);
    assert_eq!(quote!(#(#attrs)* #ty).to_string(), expected);
}

#[test]
fn file_lookup_no_relations_strips_relations() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    std::fs::write(
        models_dir.join("memo.rs"),
        r"
    pub struct Model {
        pub id: i32,
        pub title: String,
        pub user: BelongsTo<user::Entity>,
        pub comments: HasMany<comment::Entity>,
    }
    ",
    )
    .unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type_no_relations(
            &syn::Ident::new("UserSchema", proc_macro2::Span::call_site()),
            &rel("memos", "HasMany", quote!(crate::models::memo::Schema)),
            &module_path(&["crate", "models", "user"]),
            None,
        )
    })
    .expect("plain fields remain");

    assert_eq!(result.type_name.to_string(), "UserSchema_Memos");
    assert_eq!(field_names(&result), ["id", "title"]);
}

/// Every DTO of a source asks the same of a relation's target: the model is
/// parsed for the first of them, and for an inline type, until a file it was
/// read from changes. Finding it in a new text of its file is a parse more (its
/// definition is printed off that text, once).
#[test]
fn a_related_model_is_parsed_once_per_source() {
    use crate::schema_macro::file_cache::{bump_epoch, struct_parse_count};

    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    let write = |relation: &str| {
        let model = format!(
            "pub struct Model {{ #[sea_orm(primary_key)] pub id: i32, pub name: String, {relation} }}"
        );
        std::fs::write(models_dir.join("user.rs"), model).unwrap();
    };
    let ask = || {
        bump_epoch();
        let mut info = rel("user", "BelongsTo", quote!(crate::models::user::Schema));
        info.fk_to = Some("id".to_string());
        let before = struct_parse_count();
        let inline = generate_inline_relation_type(
            &syn::Ident::new("Dto", proc_macro2::Span::call_site()),
            &mut info,
            &module_path(&MEMO_MODULE),
            None,
        );
        assert_eq!(info.fk_to, None, "`to` names the whole primary key");
        let parses = struct_parse_count() - before;
        (inline.map(|inline| field_names(&inline).join(" ")), parses)
    };
    write("");
    with_manifest_dir(temp_dir.path(), || {
        assert_eq!(ask(), (None, 2));
        assert_eq!(ask(), (None, 0));
        write("pub memo: HasOne<super::memo::Entity>");
        let inline = Some("id name".to_string());
        assert_eq!(ask(), (inline.clone(), 2));
        assert_eq!(ask(), (inline, 1));
    });
}

#[test]
fn file_lookup_missing_model_file_returns_none() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp_dir.path().join("src")).unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type(
            &syn::Ident::new("TestSchema", proc_macro2::Span::call_site()),
            &mut rel(
                "user",
                "BelongsTo",
                quote!(crate::models::nonexistent::Schema),
            ),
            &module_path(&["crate"]),
            None,
        )
    });
    assert!(result.is_none());
}

#[test]
fn file_lookup_no_relations_missing_model_file_returns_none() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp_dir.path().join("src")).unwrap();

    let result = with_manifest_dir(temp_dir.path(), || {
        generate_inline_relation_type_no_relations(
            &syn::Ident::new("TestSchema", proc_macro2::Span::call_site()),
            &rel(
                "items",
                "HasMany",
                quote!(crate::models::nonexistent::Schema),
            ),
            &[],
            None,
        )
    });
    assert!(result.is_none());
}

#[test]
fn no_relations_uses_source_module_when_schema_path_has_no_module() {
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::parse_quote!(Parent),
        &rel("items", "HasMany", quote!(Schema)),
        &module_path(&["crate", "models", "source"]),
        None,
        "pub struct Model { pub state: LocalState }",
    )
    .expect("no-relations mode always generates an inline type for valid named structs");

    assert_eq!(
        result.fields[0].ty.to_string(),
        "crate :: models :: source :: LocalState"
    );
}

#[rstest]
#[case::dashes_and_dots(Some("memo-detail.v2"), "items", "memo_u2d_detail_u2e_v2_Items")]
#[case::dots_and_dashes(Some("memo.detail-v2"), "items", "memo_u2e_detail_u2d_v2_Items")]
// A leading digit is escaped (not prefixed with `_`), so `2024 Memo` and a
// literal `_2024 Memo` cannot share a name.
#[case::leading_digit(Some("2024 Memo"), "items", "_u32_024_u20_Memo_Items")]
#[case::dash_name(Some("memo-detail"), "items", "memo_u2d_detail_Items")]
// `_u2d_` spelled out is escaped, so it no longer equals the `-` escape.
#[case::escape_lookalike(Some("memo_u2d_detail"), "items", "memo_u5f_u2d_detail_Items")]
#[case::leading_underscore(Some("_hidden"), "items", "_u5f_hidden_Items")]
// L4 (round 14): non-ASCII identifier characters are kept (every Hangul
// name used to become `__`, so two such names collided: E0428).
#[case::hangul(Some("메모"), "items", "메모_Items")]
#[case::hangul_other(Some("회원"), "items", "회원_Items")]
#[case::non_ident_symbol(Some("a€"), "items", "a_u20ac__Items")]
#[case::raw_field(None, "r#type", "Parent_Type")]
fn inline_type_name_is_a_valid_ident(
    #[case] schema_name: Option<&str>,
    #[case] field: &str,
    #[case] expected: &str,
) {
    let mut info = rel("placeholder", "HasMany", quote!(Schema));
    info.field_name = syn::parse_str(field).unwrap();
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::parse_quote!(Parent),
        &info,
        &module_path(&["crate", "models", "source"]),
        schema_name,
        "pub struct Model { pub state: i32 }",
    )
    .unwrap();
    assert_eq!(result.type_name.to_string(), expected);
}

/// L15 (round 13): a split `rename_all(serialize = .., deserialize = ..)`
/// on the target model keeps both sides; the inline type used to emit the
/// serialize side for both, so it deserialized camelCase keys.
#[test]
fn split_rename_all_keeps_both_sides() {
    let model_def = r#"#[serde(rename_all(serialize = "camelCase", deserialize = "snake_case"))]
        pub struct Model {
            pub id: i32,
            pub user_name: String,
        }"#;
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("UserSchema", proc_macro2::Span::call_site()),
        &rel("memos", "HasMany", quote!(super::memo::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("plain fields remain");
    assert_eq!(
        result.rename_all.attr().to_string(),
        "# [serde (rename_all (serialize = \"camelCase\" , deserialize = \"snake_case\"))]"
    );
}

/// serde's `camelCase` panics on a name like `이름`: the inline type writes the key out.
#[test]
fn a_name_serde_cannot_put_into_camel_case_is_written_out() {
    let model_def = "#[serde(rename_all = \"camelCase\")]
        pub struct Model { pub id: i32, pub 이름: String }";
    let result = generate_inline_relation_type_no_relations_from_def(
        &syn::Ident::new("UserSchema", proc_macro2::Span::call_site()),
        &rel("memos", "HasMany", quote!(super::memo::Schema)),
        &[],
        None,
        model_def,
    )
    .expect("plain fields remain");
    let attrs = result.fields.iter().map(|field| {
        let attrs = &field.attrs;
        quote!(#(#attrs)*).to_string()
    });
    let pinned = "# [serde (rename (serialize = \"이름\" , deserialize = \"이름\"))]";
    assert_eq!(attrs.collect::<Vec<_>>(), ["", pinned]);
}

/// The two colliding relation fields (`user_1` / `user1`) and the inline
/// types they generate, both named `MemoSchema_User1`.
fn colliding_relation_pair() -> (
    InlineRelationType,
    RelationFieldInfo,
    InlineRelationType,
    RelationFieldInfo,
) {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let models_dir = temp_dir.path().join("src").join("models");
    std::fs::create_dir_all(&models_dir).unwrap();
    std::fs::write(
        models_dir.join("user.rs"),
        r"
    pub struct Model {
        pub id: i32,
        pub memo: BelongsTo<memo::Entity>,
    }
    ",
    )
    .unwrap();
    let module = module_path(&MEMO_MODULE);
    let parent = syn::Ident::new("MemoSchema", proc_macro2::Span::call_site());
    let (mut first_rel, mut second_rel) = (
        rel("user_1", "BelongsTo", quote!(crate::models::user::Schema)),
        rel("user1", "BelongsTo", quote!(crate::models::user::Schema)),
    );
    let (first, second) = with_manifest_dir(temp_dir.path(), || {
        (
            generate_inline_relation_type(&parent, &mut first_rel, &module, None)
                .expect("circular reference present"),
            generate_inline_relation_type(&parent, &mut second_rel, &module, None)
                .expect("circular reference present"),
        )
    });
    assert_eq!(first.type_name, "MemoSchema_User1");
    assert_eq!(second.type_name, "MemoSchema_User1");
    (first, first_rel, second, second_rel)
}

/// R84-SM3-L1: `user_1` and `user1` both name `MemoSchema_User1`. The second
/// relation field is refused when ungated (the message names both fields).
#[test]
fn colliding_circular_inline_names_are_refused() {
    let (first, first_rel, second, second_rel) = colliding_relation_pair();
    let mut claims = InlineTypeClaims::default();
    claims
        .claim(&first, &first_rel, &TokenStream::new())
        .expect("first claim of the name is accepted");
    let err = claims
        .claim(&second, &second_rel, &TokenStream::new())
        .expect_err("the second field with the same inline name is refused");
    let message = err.to_string();
    assert!(message.contains("`user_1` and `user1`"), "{message}");
    assert!(message.contains("MemoSchema_User1"), "{message}");
}

/// R85-SM3-L1: only a complementary `cfg` pair (`P` and `not(P)`) can never be
/// active together, so it is the one pair let through, in either order.
#[rstest]
#[case::complementary(quote!(#[cfg(feature = "a")]), quote!(#[cfg(not(feature = "a"))]))]
#[case::complementary_reversed(quote!(#[cfg(not(feature = "a"))]), quote!(#[cfg(feature = "a")]))]
#[case::complementary_compound(quote!(#[cfg(all(unix, feature = "a"))]), quote!(#[cfg(not(all(unix, feature = "a")))]))]
fn complementary_gated_twins_are_accepted(
    #[case] first_cfg: TokenStream,
    #[case] second_cfg: TokenStream,
) {
    let (first, first_rel, second, second_rel) = colliding_relation_pair();
    let mut claims = InlineTypeClaims::default();
    claims
        .claim(&first, &first_rel, &first_cfg)
        .expect("first gated claim");
    claims
        .claim(&second, &second_rel, &second_cfg)
        .expect("complementary gated twin is accepted");
}

/// R85-SM3-L1: every other pair may be active together (an ungated field, two
/// different gates, a stacked pair, the same gate twice) and is refused.
#[rstest]
#[case::ungated_then_gated(quote!(), quote!(#[cfg(feature = "x")]))]
#[case::gated_then_ungated(quote!(#[cfg(feature = "x")]), quote!())]
#[case::two_different_gates(quote!(#[cfg(feature = "a")]), quote!(#[cfg(feature = "b")]))]
#[case::same_gate(quote!(#[cfg(feature = "a")]), quote!(#[cfg(feature = "a")]))]
#[case::negated_different_gate(quote!(#[cfg(not(feature = "a"))]), quote!(#[cfg(feature = "b")]))]
#[case::both_negated(quote!(#[cfg(not(feature = "a"))]), quote!(#[cfg(not(feature = "a"))]))]
#[case::stacked_gates(quote!(#[cfg(feature = "a")] #[cfg(feature = "b")]), quote!(#[cfg(not(feature = "a"))]))]
#[case::not_a_cfg_attribute(quote!(#[doc = "x"]), quote!(#[cfg(not(feature = "a"))]))]
fn colliding_relation_fields_not_provably_exclusive_are_refused(
    #[case] first_cfg: TokenStream,
    #[case] second_cfg: TokenStream,
) {
    let (first, first_rel, second, second_rel) = colliding_relation_pair();
    let mut claims = InlineTypeClaims::default();
    claims
        .claim(&first, &first_rel, &first_cfg)
        .expect("first claim of the name is accepted");
    let err = claims
        .claim(&second, &second_rel, &second_cfg)
        .expect_err("a second claim that is not provably exclusive is refused");
    assert!(err.to_string().contains("MemoSchema_User1"), "{err}");
}
