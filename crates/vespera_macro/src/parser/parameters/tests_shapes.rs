//! Parameter shapes serde / axum read differently than the declared type
//! suggests: generic `Query` / `Path` structs (type arguments substituted),
//! `Path<Vec<(K, V)>>` pairs, `Path<Struct>` fields matched by alias or
//! through `flatten`, and raw-identifier bindings.

use std::collections::{HashMap, HashSet};

use rstest::rstest;

use super::*;

const DEFINITIONS: &[(&str, &str)] = &[
    (
        "Paged",
        "pub struct Paged<T, S = u32> { pub page: S, #[serde(flatten)] pub filter: T, pub item: Option<T> }",
    ),
    ("Filter", "pub struct Filter { pub q: String }"),
    (
        "Ids",
        r#"pub struct Ids { #[serde(alias = "org")] pub org_id: u64, #[serde(flatten)] pub repo: Option<RepoKey>, #[serde(skip)] pub team: String }"#,
    ),
    ("RepoKey", "pub struct RepoKey { pub repo: i32 }"),
    ("Keyed", "pub struct Keyed<K> { pub key: K }"),
    // Round 24: a const parameter ahead of a type parameter. A bare-path const
    // argument (`SIZE`) is syn's type argument, and must not take `T`'s slot.
    (
        "SizedBuf",
        "pub struct SizedBuf<const N: usize, T> { pub data: T }",
    ),
    // `#[serde(transparent)]` reads its ONE field that is neither
    // `PhantomData` nor skipped / defaulted on the deserialize side.
    (
        "PhantomQ",
        "#[serde(transparent)] pub struct PhantomQ<T> { pub _p: PhantomData<T>, pub inner: Filter }",
    ),
    (
        "DefaultQ",
        "#[serde(transparent)] pub struct DefaultQ { #[serde(default)] pub page: u32, pub inner: Filter }",
    ),
    ("WrapQ", "#[serde(transparent)] pub struct WrapQ(Filter);"),
    (
        "FromTuple",
        r#"#[serde(from = "Filter")] pub struct FromTuple(String);"#,
    ),
    ("TwoIds", "pub struct TwoIds { pub a: i64, pub b: u64 }"),
    (
        "PhantomPath",
        "#[serde(transparent)] pub struct PhantomPath<T> { pub _p: std::marker::PhantomData<T>, pub ids: TwoIds }",
    ),
    (
        "TupleIds",
        "pub struct TupleIds(#[doc = \" The org.\"] #[garde(range(max = 9))] u32, #[serde(skip)] String, uuid::Uuid);",
    ),
    ("OneId", "pub struct OneId(u32);"),
    // Round 12: one read position next to a skipped one is still a tuple
    // struct (serde: `deserialize_tuple_struct("SkipId", 1)`), not a newtype.
    ("SkipId", "pub struct SkipId(u32, #[serde(skip)] String);"),
    (
        "Slugged",
        "pub struct Slugged { pub org_id: u64, #[serde(flatten)] pub key: SlugKey }",
    ),
    ("SlugKey", "pub struct SlugKey { pub slug: uuid::Uuid }"),
    // serde reads the own `id` (an integer) before the flattened `Inner`'s
    // (a uuid), so the segment is the integer one, not a string placeholder.
    (
        "Shadowed",
        "pub struct Shadowed { #[serde(flatten)] pub key: Inner, pub id: u32 }",
    ),
    ("Inner", "pub struct Inner { pub id: uuid::Uuid }"),
    (
        "WrapPath",
        "#[serde(transparent)] pub struct WrapPath(TwoIds);",
    ),
    // Round 13: a plain newtype is read as its field (axum's
    // `deserialize_newtype_struct`), unless the field's wire shape is unknown.
    ("NewIds", "pub struct NewIds(TwoIds);"),
    ("Segs", "pub struct Segs(Vec<u32>);"),
    (
        "ValueIds",
        "pub struct ValueIds(#[schema(value_type = TwoIds)] String);",
    ),
    ("AnyIds", "pub struct AnyIds(#[schema(any)] TwoIds);"),
    (
        "CodecIds",
        r#"pub struct CodecIds(#[serde(deserialize_with = "f")] TwoIds);"#,
    ),
    ("SkipNew", "pub struct SkipNew(#[serde(skip)] TwoIds);"),
    ("UnitPath", "pub struct UnitPath;"),
    // Round 98: an array is a tuple of one type; a newtype hop must reach it.
    ("ArrSegs", "pub struct ArrSegs([u32; 2]);"),
    (
        "ArrFrom",
        r#"#[serde(from = "[u32; 2]")] pub struct ArrFrom(String);"#,
    ),
    // Two `#[schema(name)]` renames sharing the ident `Foo` (`a::Foo` = `A`,
    // `b::Foo` = `B`); the bare ident aliases the first.
    (
        "A",
        r#"#[schema(name = "A")] pub struct Foo { pub a_field: i32 }"#,
    ),
    (
        "B",
        r#"#[schema(name = "B")] pub struct Foo { pub b_field: String }"#,
    ),
    (
        "Foo",
        r#"#[schema(name = "A")] pub struct Foo { pub a_field: i32 }"#,
    ),
    (
        "a::Foo",
        r#"#[schema(name = "A")] pub struct Foo { pub a_field: i32 }"#,
    ),
    (
        "b::Foo",
        r#"#[schema(name = "B")] pub struct Foo { pub b_field: String }"#,
    ),
    // The exact module-path keys a declaration in `crate::a` / `crate::b`
    // registers (see `parser::schema::registry_keys`).
    (
        "crate::a::Foo",
        r#"#[schema(name = "A")] pub struct Foo { pub a_field: i32 }"#,
    ),
    (
        "crate::b::Foo",
        r#"#[schema(name = "B")] pub struct Foo { pub b_field: String }"#,
    ),
];

/// Every argument of `func_src` parsed with the route's `path_params`,
/// as pretty JSON.
fn render(func_src: &str, path_params: &[&str]) -> String {
    let func: syn::ItemFn = syn::parse_str(func_src).unwrap();
    let known: HashSet<&str> = DEFINITIONS.iter().map(|(name, _)| *name).collect();
    let definitions: HashMap<&str, &str> = DEFINITIONS.iter().copied().collect();
    let path_params: Vec<String> = path_params.iter().map(|name| (*name).to_string()).collect();
    let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();
    let parameters: Vec<_> = func
        .sig
        .inputs
        .iter()
        .filter_map(|arg| {
            parse_function_parameter(arg, &path_params, &path_param_set, &known, &definitions)
        })
        .flatten()
        .collect();
    format!(
        "{func_src}\n{}",
        serde_json::to_string_pretty(&parameters).unwrap()
    )
}

#[rstest]
// M21: type arguments reach the generic struct's fields (a flattened `T`,
// a `T`-typed field, and a defaulted parameter).
#[case::query_generic_flatten("query_generic_flatten", "fn f(q: Query<Paged<Filter>>) {}", &[])]
#[case::query_generic_explicit_default(
    "query_generic_explicit_default",
    "fn f(q: Query<Paged<Filter, i64>>) {}",
    &[]
)]
#[case::query_generic_lifetime_argument(
    "query_generic_lifetime_argument",
    "fn f(q: Query<Paged<'static, Filter>>) {}",
    &[]
)]
#[case::query_generic_missing_argument("query_generic_missing_argument", "fn f(q: Query<Paged>) {}", &[])]
#[case::path_generic("path_generic", "fn f(p: Path<Keyed<i64>>) {}", &["key"])]
// Round 24: a bare-path const argument does not shift the type arguments.
#[case::query_const_bare_argument(
    "query_const_bare_argument",
    "fn f(q: Query<SizedBuf<SIZE, u32>>) {}",
    &[]
)]
#[case::query_const_literal_argument(
    "query_const_literal_argument",
    "fn f(q: Query<SizedBuf<4, u32>>) {}",
    &[]
)]
// L8: `Path<Vec<(String, V)>>` is one `(name, value)` pair per segment.
#[case::path_pairs("path_pairs", "fn f(p: Path<Vec<(String, u32)>>) {}", &["a", "b"])]
// L9: struct fields matched by alias and through `flatten`; skipped fields
// are never read. A non-string field reached through `flatten` is a string
// (serde buffers it via `deserialize_any`, which axum answers with a string).
#[case::path_alias_flatten("path_alias_flatten", "fn f(p: Path<Ids>) {}", &["org", "repo", "team"])]
// L12: a raw-identifier binding names its segment without `r#`.
#[case::raw_identifier_binding("raw_identifier_binding", "fn f(r#type: Path<u8>) {}", &["type"])]
// M9: a module-qualified extractor type takes the fields of the rename its
// module declares.
#[case::query_scoped_rename("query_scoped_rename", "fn f(q: Query<crate::b::Foo>) {}", &[])]
#[case::path_scoped_rename("path_scoped_rename", "fn f(p: Path<b::Foo>) {}", &["b_field"])]
// Round 7: a transparent struct reads its single deserialized field (never
// a `PhantomData` / `#[serde(default)]` one); tuple structs are followed too.
#[case::query_transparent_phantom(
    "query_transparent_phantom",
    "fn f(q: Query<PhantomQ<i32>>) {}",
    &[]
)]
#[case::query_transparent_default("query_transparent_default", "fn f(q: Query<DefaultQ>) {}", &[])]
#[case::query_transparent_tuple("query_transparent_tuple", "fn f(q: Query<WrapQ>) {}", &[])]
#[case::query_from_tuple("query_from_tuple", "fn f(q: Query<FromTuple>) {}", &[])]
#[case::path_transparent_phantom(
    "path_transparent_phantom",
    "fn f(p: Path<PhantomPath<u8>>) {}",
    &["a", "b"]
)]
#[case::path_transparent_tuple("path_transparent_tuple", "fn f(p: Path<WrapPath>) {}", &["a", "b"])]
// Round 11: a tuple struct is filled positionally, like a tuple.
#[case::path_tuple_struct("path_tuple_struct", "fn f(p: Path<TupleIds>) {}", &["org", "id"])]
#[case::path_tuple_struct_nested(
    "path_tuple_struct_nested",
    "fn f(p: Path<TupleIds>) {}",
    &["id"]
)]
#[case::path_tuple_struct_short(
    "path_tuple_struct_short",
    "fn f(p: Path<TupleIds>) {}",
    &["a", "b", "c"]
)]
#[case::path_newtype_struct("path_newtype_struct", "fn f(p: Path<OneId>) {}", &["id"])]
#[case::path_tuple_struct_one_read("path_tuple_struct_one_read", "fn f(p: Path<SkipId>) {}", &["id"])]
// Round 12: a field reached through `flatten` is buffered as a string; a
// string field keeps its schema.
#[case::path_flatten_string("path_flatten_string", "fn f(p: Path<Slugged>) {}", &["org_id", "slug"])]
#[case::path_own_field_shadows_flatten("path_own_field_shadows_flatten", "fn f(p: Path<Shadowed>) {}", &["id"])]
#[case::raw_identifier_bare("raw_identifier_bare", "fn f(r#type: i32) {}", &["type"])]
// Round 13: a plain newtype with several segments is typed from its field.
#[case::path_newtype_struct_fields("path_newtype_struct_fields", "fn f(p: Path<NewIds>) {}", &["a", "b"])]
#[case::path_newtype_vec("path_newtype_vec", "fn f(p: Path<Segs>) {}", &["a", "b"])]
#[case::path_newtype_value_type("path_newtype_value_type", "fn f(p: Path<ValueIds>) {}", &["a", "b"])]
#[case::path_newtype_any("path_newtype_any", "fn f(p: Path<AnyIds>) {}", &["a", "b"])]
#[case::path_newtype_codec("path_newtype_codec", "fn f(p: Path<CodecIds>) {}", &["a", "b"])]
#[case::path_newtype_skipped("path_newtype_skipped", "fn f(p: Path<SkipNew>) {}", &["a", "b"])]
#[case::path_unit_struct("path_unit_struct", "fn f(p: Path<UnitPath>) {}", &["a", "b"])]
#[case::path_newtype_array("path_newtype_array", "fn f(p: Path<ArrSegs>) {}", &["a", "b"])]
#[case::path_from_array("path_from_array", "fn f(p: Path<ArrFrom>) {}", &["a", "b"])]
fn parameter_shapes(#[case] name: &str, #[case] func_src: &str, #[case] path_params: &[&str]) {
    insta::assert_snapshot!(
        format!("parameter_shapes_{name}"),
        render(func_src, path_params)
    );
}

/// The JSON schema of every parameter `func_src` declares, by name.
fn schemas_by_name(
    func_src: &str,
    path_params: &[&str],
    definitions: &HashMap<&str, &str>,
) -> HashMap<String, String> {
    let func: syn::ItemFn = syn::parse_str(func_src).unwrap();
    let known: HashSet<&str> = definitions.keys().copied().collect();
    let path_params: Vec<String> = path_params.iter().map(|name| (*name).to_string()).collect();
    let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();
    func.sig
        .inputs
        .iter()
        .filter_map(|arg| {
            parse_function_parameter(arg, &path_params, &path_param_set, &known, definitions)
        })
        .flatten()
        .map(|param| {
            (
                param.name.clone(),
                serde_json::to_string(&param.schema).unwrap(),
            )
        })
        .collect()
}

/// serde reads through the pointers around the struct of an extractor and around
/// its flattened members: the parameters are those of the types themselves.
#[rstest]
#[case::path("fn f(p: Path<Box<Boxed>>) {}", "fn f(p: Path<Plain>) {}", &["org", "repo"])]
#[case::query("fn f(q: Query<Box<Boxed>>) {}", "fn f(q: Query<Plain>) {}", &[])]
#[case::newtype("fn f(p: Path<Boxes>) {}", "fn f(p: Path<Plain>) {}", &["org", "repo"])]
fn pointers_are_read_through(
    #[case] boxed: &str,
    #[case] plain: &str,
    #[case] path_params: &[&str],
) {
    let definitions = HashMap::from([
        (
            "Boxed",
            "pub struct Boxed { pub org: u64, #[serde(flatten)] pub repo: Box<Repo> }",
        ),
        ("Boxes", "pub struct Boxes(pub Box<Boxed>);"),
        (
            "Plain",
            "pub struct Plain { pub org: u64, #[serde(flatten)] pub repo: Repo }",
        ),
        ("Repo", "pub struct Repo { pub repo: uuid::Uuid }"),
    ]);
    let plain = schemas_by_name(plain, path_params, &definitions);
    assert_eq!(plain.len(), 2);
    assert!(plain["org"].contains("uint64"), "{plain:?}");
    assert!(plain["repo"].contains("uuid"), "{plain:?}");
    assert_eq!(schemas_by_name(boxed, path_params, &definitions), plain);
}

/// A segment below a `flatten` is handed over as a string: an enum of the crate
/// whose values are strings reads it, a number does not (see
/// `query::tests::a_flattened_field_read_from_a_string_keeps_its_schema`).
#[rstest]
#[case::string_enum("Kind", r##"{"$ref":"#/components/schemas/Kind"}"##)]
#[case::optional_enum("Option<Kind>", r##"{"$ref":"#/components/schemas/Kind"}"##)]
#[case::number("u32", r#"{"type":"string"}"#)]
fn a_flattened_segment_is_read_from_a_string(#[case] ty: &str, #[case] expected: &str) {
    let key = format!("pub struct Key {{ pub kind: {ty} }}");
    let definitions = HashMap::from([
        (
            "Placed",
            "pub struct Placed { pub id: u64, #[serde(flatten)] pub key: Key }",
        ),
        ("Key", key.as_str()),
        ("Kind", "pub enum Kind { Draft, Live }"),
    ]);
    let handler = "fn f(p: Path<Placed>) {}";
    let schemas = schemas_by_name(handler, &["id", "kind"], &definitions);
    assert!(schemas["id"].contains("uint64"), "{schemas:?}");
    assert_eq!(schemas["kind"], expected);
}

#[test]
fn generic_container_and_value_type_read_the_instance_arguments() {
    // `from` names the instance's own arguments: `Key<u64>` reads `(u64, String)`.
    let path_defs = HashMap::from([(
        "Key",
        r#"#[serde(from = "(T, String)")] pub struct Key<T> { pub unused: T }"#,
    )]);
    let path = schemas_by_name("fn f(p: Path<Key<u64>>) {}", &["id", "slug"], &path_defs);
    assert!(path["id"].contains("\"integer\""), "{path:?}");
    assert!(path["slug"].contains("\"string\""), "{path:?}");

    // A field's `value_type = T` documents the instance's argument.
    let query_defs = HashMap::from([(
        "Paged",
        "pub struct Paged<T> { #[schema(value_type = T)] pub page: String, pub size: u32 }",
    )]);
    let query = schemas_by_name("fn f(q: Query<Paged<u64>>) {}", &[], &query_defs);
    assert!(query["page"].contains("\"integer\""), "{query:?}");

    // A container `from = "Wire<T>"` on a query struct reads the instance's `Wire`.
    let from_defs = HashMap::from([
        (
            "Filter",
            r#"#[serde(from = "Wire<T>")] pub struct Filter<T> { pub unused: T }"#,
        ),
        ("Wire", "pub struct Wire<T> { pub limit: T }"),
    ]);
    let wired = schemas_by_name("fn f(q: Query<Filter<u32>>) {}", &[], &from_defs);
    assert!(wired["limit"].contains("\"integer\""), "{wired:?}");
}

/// An `Option` extractor is read as its `Some` payload (axum's `visit_some`),
/// whatever the payload's shape, and every segment stays required.
#[test]
fn option_path_extractor_is_unwrapped_before_the_shape_is_read() {
    let names = vec!["org_id".to_string(), "repo_id".to_string()];
    let defs = HashMap::from([(
        "Ids",
        "pub struct Ids { pub org_id: u64, pub repo_id: u64 }",
    )]);
    let ids: syn::Type = syn::parse_quote!(Option<Ids>);
    let documented = path_extractor_parameters(&ids, &names, &HashSet::new(), &defs);
    assert_eq!(documented.len(), 2);
    for param in &documented {
        assert_eq!(param.required, Some(true), "{}", param.name);
        let json = serde_json::to_string(&param.schema).unwrap();
        assert!(json.contains("\"integer\""), "{}: {json}", param.name);
    }

    let tuple: syn::Type = syn::parse_quote!(Option<(u64, String)>);
    let typed = path_extractor_parameters(&tuple, &names, &HashSet::new(), &HashMap::new());
    assert_eq!(typed.len(), 2);
    assert_eq!(typed[0].required, Some(true));
    assert!(
        serde_json::to_string(&typed[0].schema)
            .unwrap()
            .contains("\"integer\"")
    );
    assert!(
        serde_json::to_string(&typed[1].schema)
            .unwrap()
            .contains("\"string\"")
    );

    let single: syn::Type = syn::parse_quote!(Option<u64>);
    let one = path_extractor_parameters(&single, &names[..1], &HashSet::new(), &HashMap::new());
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].required, Some(true));
    let json = serde_json::to_string(&one[0].schema).unwrap();
    assert!(
        json.contains("\"integer\"") && !json.contains("null"),
        "{json}"
    );
}
