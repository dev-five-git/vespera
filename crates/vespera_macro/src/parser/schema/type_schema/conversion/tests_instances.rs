//! Component names of recursive generic instantiations (sidecar module;
//! `use super::*` semantics preserved).

use rstest::rstest;

use super::*;
use crate::parser::schema::{
    generic_instances::take_materialized, request_view::with_request_view,
};

fn reference(schema_ref: SchemaRef) -> String {
    match schema_ref {
        SchemaRef::Ref(reference) => reference.ref_path,
        SchemaRef::Inline(schema) => panic!("expected a $ref: {schema:?}"),
    }
}

/// Recursive instantiations over two same-ident types renamed apart
/// (`a::Foo` = `AFoo`, `b::Foo` = `BFoo`) get distinct components.
#[test]
fn recursive_instances_over_scoped_arguments_do_not_collide() {
    take_materialized();
    let known: HashSet<String> = ["Tree", "Foo", "a::Foo", "b::Foo"]
        .into_iter()
        .map(String::from)
        .collect();
    let defs = HashMap::from([
        (
            "Tree".to_string(),
            "struct Tree<T> { value: T, children: Vec<Tree<T>> }".to_string(),
        ),
        (
            "a::Foo".to_string(),
            r#"#[schema(name = "AFoo")] struct Foo { a: u8 }"#.to_string(),
        ),
        (
            "b::Foo".to_string(),
            r#"#[schema(name = "BFoo")] struct Foo { b: u8 }"#.to_string(),
        ),
    ]);
    let reference_of = |src: &str| {
        let ty: Type = syn::parse_str(src).unwrap();
        reference(parse_type_to_schema_ref(&ty, &known, &defs))
    };
    assert_eq!(
        reference_of("Tree<a::Foo>"),
        "#/components/schemas/Tree_AFoo"
    );
    assert_eq!(
        reference_of("Tree<b::Foo>"),
        "#/components/schemas/Tree_BFoo"
    );
    // An unscoped argument keeps its ident.
    assert_eq!(reference_of("Tree<u8>"), "#/components/schemas/Tree_u8");
    let materialized = take_materialized();
    assert_eq!(
        materialized.keys().collect::<Vec<_>>(),
        ["Tree_AFoo", "Tree_BFoo", "Tree_u8"]
    );
}

/// A recursive generic instance whose argument reads differently than it
/// writes (a set: `uniqueItems` on output only) is a separate `.Input`
/// component in the request view.
#[test]
fn recursive_generic_instance_over_a_set_has_an_input_name() {
    take_materialized();
    let known: HashSet<String> = HashSet::from(["Tree".to_string()]);
    let defs = HashMap::from([(
        "Tree".to_string(),
        "struct Tree<T> { v: T, kids: Vec<Tree<T>> }".to_string(),
    )]);
    let ty: Type = syn::parse_str("Tree<HashSet<u8>>").unwrap();
    let response = parse_type_to_schema_ref(&ty, &known, &defs);
    let response_names: Vec<String> = take_materialized().into_keys().collect();
    let request = with_request_view(|| parse_type_to_schema_ref(&ty, &known, &defs));
    let request_names: Vec<String> = take_materialized().into_keys().collect();
    assert_eq!(response_names, ["Tree_HashSet_u8"]);
    assert_eq!(request_names, ["Tree_HashSet_u8.Input"]);
    assert_eq!(reference(response), "#/components/schemas/Tree_HashSet_u8");
    assert_eq!(
        reference(request),
        "#/components/schemas/Tree_HashSet_u8.Input"
    );
}

/// The request view's `Tree<HashSet<Item>>` and the response view's
/// `Tree<HashSet<ItemInput>>` (a real type named `ItemInput`) are different
/// schemas, so they never share a component name.
#[test]
fn request_instance_name_never_collides_with_an_input_named_argument() {
    take_materialized();
    let known: HashSet<String> = ["Tree", "Item", "ItemInput"]
        .into_iter()
        .map(String::from)
        .collect();
    let defs = HashMap::from([
        (
            "Tree".to_string(),
            "struct Tree<T> { v: T, kids: Vec<Tree<T>> }".to_string(),
        ),
        ("Item".to_string(), "struct Item { a: u8 }".to_string()),
        (
            "ItemInput".to_string(),
            "struct ItemInput { b: String }".to_string(),
        ),
    ]);
    let request_ty: Type = syn::parse_str("Tree<HashSet<Item>>").unwrap();
    let response_ty: Type = syn::parse_str("Tree<HashSet<ItemInput>>").unwrap();
    let request = reference(with_request_view(|| {
        parse_type_to_schema_ref(&request_ty, &known, &defs)
    }));
    let response = reference(parse_type_to_schema_ref(&response_ty, &known, &defs));
    assert_ne!(request, response);
    assert_eq!(
        take_materialized().keys().collect::<Vec<_>>(),
        ["Tree_HashSet_Item.Input", "Tree_HashSet_ItemInput"]
    );
}

/// A lifetime-only generic (`Borrowed<'a>`) used as `Borrowed<'static>` is
/// its own (renamed) component, never inlined.
#[test]
fn lifetime_only_definition_is_referenced() {
    let known = HashSet::from(["Borrowed".to_string()]);
    let defs = HashMap::from([(
        "Borrowed".to_string(),
        r#"#[schema(name = "BorrowedName")] struct Borrowed<'a> { name: &'a str }"#.to_string(),
    )]);
    let ty: Type = syn::parse_str("Borrowed<'static>").unwrap();
    assert_eq!(
        reference(parse_type_to_schema_ref(&ty, &known, &defs)),
        "#/components/schemas/BorrowedName"
    );
}

/// The generic definition `Tree<T, M = Meta>` built as its own component:
/// its self-reference `Tree<T>` (`Tree<T, Meta>`) is the component `Tree`, not
/// a second component `Tree_T_Meta` with an unresolved `T`.
#[test]
fn self_reference_omitting_a_defaulted_parameter_is_the_component() {
    take_materialized();
    let src = "struct Tree<T, M = Meta> { value: T, kids: Vec<Tree<T>> }";
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known = HashSet::from(["Tree", "Meta"]);
    let defs = HashMap::from([("Tree", src), ("Meta", "struct Meta { x: u8 }")]);
    let schema = crate::parser::schema::parse_struct_to_schema(&item, &known, &defs);
    let kids = schema
        .properties
        .as_ref()
        .and_then(|props| props.get("kids"))
        .expect("kids property");
    let SchemaRef::Inline(kids) = kids else {
        panic!("kids is an inline array: {kids:?}");
    };
    let items = kids.items.clone().expect("array items");
    assert_eq!(reference(items), "#/components/schemas/Tree");
    assert!(
        take_materialized().is_empty(),
        "no second component for the defaulted instance"
    );
}

/// A defaulted parameter whose default is a module-scoped path
/// (`M = crate::meta::Meta`) is named alike at the definition and at the use
/// site, whatever spelling the path has: the self-reference `Tree<T>` is the
/// component `Tree`, and no `Tree_*` component is materialised.
#[rstest]
#[case::crate_anchored("crate::meta::Meta", &["crate::meta::Meta", "meta::Meta"])]
#[case::crate_relative("meta::Meta", &["meta::Meta"])]
#[case::super_path("super::meta::Meta", &["meta::Meta"])]
#[case::self_path("self::meta::Meta", &["meta::Meta"])]
#[case::crate_root("crate::Meta", &["Meta"])]
fn scoped_default_self_reference_is_the_component(
    #[case] default: &str,
    #[case] registered: &[&str],
) {
    take_materialized();
    let src = format!("struct Tree<T, M = {default}> {{ value: T, kids: Vec<Tree<T>> }}");
    let item: syn::ItemStruct = syn::parse_str(&src).unwrap();
    let known: HashSet<String> = registered
        .iter()
        .map(|key| (*key).to_string())
        .chain(["Tree".to_string()])
        .collect();
    let defs: HashMap<String, String> = registered
        .iter()
        .map(|key| ((*key).to_string(), "struct Meta { x: u8 }".to_string()))
        .chain([("Tree".to_string(), src.clone())])
        .collect();
    let schema = crate::parser::schema::parse_struct_to_schema(&item, &known, &defs);
    let kids = schema
        .properties
        .as_ref()
        .and_then(|props| props.get("kids"))
        .expect("kids property");
    let SchemaRef::Inline(kids) = kids else {
        panic!("kids is an inline array: {kids:?}");
    };
    let items = kids.items.clone().expect("array items");
    assert_eq!(reference(items), "#/components/schemas/Tree");
    assert!(
        take_materialized().is_empty(),
        "no component for the defaulted instance of {default}"
    );
}

/// Polymorphic recursion (`Nested<T>` holds `Nested<Vec<T>>` twice) never
/// repeats an instance, so no `$ref` cuts it, and its expansion doubles with
/// every level. The schema stays bounded: the instance cap
/// (`MAX_INSTANCES_PER_ROOT`) is what bounds the size (the size bound below
/// fails when it is removed), while the depth guard ends each branch of the
/// walk first, so the innermost level is the depth-limit description and not
/// the cap's `{}`.
#[test]
fn polymorphic_recursion_is_capped_per_top_level_instance() {
    take_materialized();
    let known: HashSet<String> = HashSet::from(["Nested".to_string()]);
    let defs = HashMap::from([(
        "Nested".to_string(),
        "struct Nested<T> { a: Vec<Nested<Vec<T>>>, b: Vec<Nested<Vec<T>>> }".to_string(),
    )]);
    let ty: Type = syn::parse_str("Nested<u8>").unwrap();
    let schema = serde_json::to_string(&parse_type_to_schema_ref(&ty, &known, &defs)).unwrap();
    // Each expanded level is `{properties: {a: {items: <next level>}}, ..}`;
    // the innermost level carries only the depth-limit description (no type,
    // no properties): an any-value schema reached by the depth guard.
    let mut level: serde_json::Value = serde_json::from_str(&schema).unwrap();
    let mut depth = 0;
    while let Some(items) = level.pointer("/properties/a/items") {
        level = items.clone();
        depth += 1;
    }
    assert!(depth > 1, "the instances expand before the cap: {depth}");
    assert_eq!(
        level.as_object().map(serde_json::Map::len),
        Some(1),
        "{level}"
    );
    assert!(
        level["description"]
            .as_str()
            .is_some_and(|text| text.contains("recursion depth limit")),
        "{level}"
    );
    assert!(
        schema.len() < 2_000_000,
        "the expansion is bounded: {} bytes",
        schema.len()
    );
}

/// `serde_json::Map` (any path through a `serde_json` segment) is a JSON
/// object whose members are the value type: any JSON value for `Value` (or no
/// value type written, or the value written through parentheses), not an
/// unknown named type.
#[test]
fn serde_json_map_is_an_object_of_any_members() {
    take_materialized();
    let known: HashSet<String> = HashSet::new();
    let defs: HashMap<String, String> = HashMap::new();
    for src in [
        "serde_json::Map<String, serde_json::Value>",
        "serde_json::Map<String, (serde_json::Value)>",
        "::serde_json::Map",
    ] {
        let ty: Type = syn::parse_str(src).unwrap();
        let schema = serde_json::to_value(parse_type_to_schema_ref(&ty, &known, &defs)).unwrap();
        assert_eq!(
            schema,
            serde_json::json!({"type": "object", "additionalProperties": true}),
            "{src}"
        );
    }
    assert!(take_materialized().is_empty(), "no component for a builtin");
}

/// A `serde_json::Map<String, V>` with a concrete `V` documents `V`'s schema as
/// its members (`u8` is a `uint8` integer), through any spelling of the path.
#[test]
fn serde_json_map_documents_its_value_type() {
    take_materialized();
    let known: HashSet<String> = HashSet::new();
    let defs: HashMap<String, String> = HashMap::new();
    for src in [
        "vespera::serde_json::Map<String, u8>",
        "serde_json::map::Map<String, u8>",
        "serde_json::Map<String, (u8)>",
        // A lifetime argument before the key and value is skipped, not read as the value.
        "serde_json::Map<'static, String, u8>",
    ] {
        let ty: Type = syn::parse_str(src).unwrap();
        let schema = serde_json::to_value(parse_type_to_schema_ref(&ty, &known, &defs)).unwrap();
        assert_eq!(schema["type"], "object", "{src}: {schema}");
        assert_eq!(
            schema["additionalProperties"]["type"], "integer",
            "{src}: {schema}"
        );
        assert_eq!(
            schema["additionalProperties"]["format"], "uint8",
            "{src}: {schema}"
        );
    }
    // A value that is no path (an array) is its own schema too.
    let ty: Type = syn::parse_str("serde_json::Map<String, [u8; 2]>").unwrap();
    let schema = serde_json::to_value(parse_type_to_schema_ref(&ty, &known, &defs)).unwrap();
    assert_eq!(schema["additionalProperties"]["type"], "array", "{schema}");
    assert!(take_materialized().is_empty(), "no component for a builtin");
}

/// R62-MR4-L1: a `crate` / `self` / `super` rooted `serde_json` segment is this
/// crate's own module, so `Map` / `Value` through it is the user's type (a
/// `$ref` to the known schema), never the JSON object / any-value schema.
#[test]
fn crate_rooted_serde_json_names_a_user_type() {
    take_materialized();
    let known: HashSet<String> = HashSet::from(["Map".to_string(), "Value".to_string()]);
    let defs: HashMap<String, String> = HashMap::new();
    for src in [
        "crate::serde_json::Map<String, u8>",
        "self::serde_json::Map",
        "super::serde_json::Value",
        "crate::serde_json::Value",
    ] {
        let ty: Type = syn::parse_str(src).unwrap();
        let schema_ref = parse_type_to_schema_ref(&ty, &known, &defs);
        assert!(matches!(schema_ref, SchemaRef::Ref(_)), "{src}");
    }
}

/// A use site that omits a defaulted parameter (`Page<User>` for `Page<T, M =
/// Meta>`) is the instance that spells it (`Page<User, Meta>`): one component,
/// named with the default filled in (`Page_User_Meta`), never a second one.
#[test]
fn omitted_defaulted_argument_names_the_spelled_component() {
    take_materialized();
    let src = "struct Page<T, M = Meta> { value: T, meta: M, kids: Vec<Page<T>> }";
    let known: HashSet<String> = ["Page", "Meta", "User"]
        .into_iter()
        .map(String::from)
        .collect();
    let defs = HashMap::from([
        ("Page".to_string(), src.to_string()),
        ("Meta".to_string(), "struct Meta { x: u8 }".to_string()),
        ("User".to_string(), "struct User { id: u8 }".to_string()),
    ]);
    let reference_of = |src: &str| {
        let ty: Type = syn::parse_str(src).unwrap();
        reference(parse_type_to_schema_ref(&ty, &known, &defs))
    };
    assert_eq!(
        reference_of("Page<User>"),
        "#/components/schemas/Page_User_Meta"
    );
    assert_eq!(
        reference_of("Page<User, Meta>"),
        "#/components/schemas/Page_User_Meta"
    );
    assert_eq!(
        take_materialized().keys().collect::<Vec<_>>(),
        ["Page_User_Meta"]
    );
}

/// A raw identifier names its component by the unraw'd ident: the raw
/// definition `r#Tree<T>` refers back to the component `Tree` from its own
/// body, not to a second component `r#Tree_T` with an unresolved `T`.
#[test]
fn raw_identifier_self_reference_is_the_component() {
    take_materialized();
    let src = "struct r#Tree<T> { value: T, kids: Vec<r#Tree<T>> }";
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let known = HashSet::from(["Tree"]);
    let defs = HashMap::from([("Tree", src)]);
    let schema = crate::parser::schema::parse_struct_to_schema(&item, &known, &defs);
    let kids = schema
        .properties
        .as_ref()
        .and_then(|props| props.get("kids"))
        .expect("kids property");
    let SchemaRef::Inline(kids) = kids else {
        panic!("kids is an inline array: {kids:?}");
    };
    let items = kids.items.clone().expect("array items");
    assert_eq!(reference(items), "#/components/schemas/Tree");
    assert!(
        take_materialized().is_empty(),
        "the raw self-reference is the component, not a second one"
    );
}

/// A raw type argument spells its unraw'd ident: `Tree<r#Foo>` is the
/// instance `Tree_Foo`, the same component `Tree<Foo>` names.
#[test]
fn raw_identifier_argument_spells_its_unraw_ident() {
    take_materialized();
    let known: HashSet<String> = ["Tree", "Foo"].into_iter().map(String::from).collect();
    let defs = HashMap::from([
        (
            "Tree".to_string(),
            "struct Tree<T> { value: T, kids: Vec<Tree<T>> }".to_string(),
        ),
        ("Foo".to_string(), "struct Foo { a: u8 }".to_string()),
    ]);
    let ty: Type = syn::parse_str("Tree<r#Foo>").unwrap();
    assert_eq!(
        reference(parse_type_to_schema_ref(&ty, &known, &defs)),
        "#/components/schemas/Tree_Foo"
    );
    assert_eq!(take_materialized().keys().collect::<Vec<_>>(), ["Tree_Foo"]);
}
