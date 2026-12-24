//! Unit tests of the `#[serde(flatten)]` member merge (sidecar of `flatten`;
//! `use super::*` semantics).

use rstest::rstest;

use super::*;
use crate::parser::schema::parse_struct_to_schema;

/// `resolve_type` sees through the wrappers serde sees through, and
/// gives up on anything that is not a plain struct / enum definition.
#[rstest]
#[case::paren("(Page)", true)]
#[case::cow_with_lifetime("Cow<'static, Page>", true)]
#[case::bare_box("Box", false)]
#[case::type_alias("Alias", false)]
#[case::tuple("(Page, Page)", false)]
fn resolve_type_peels_wrappers(#[case] ty: &str, #[case] resolved: bool) {
    let known = HashSet::from(["Page".to_string(), "Alias".to_string()]);
    let definitions = HashMap::from([
        ("Page".to_string(), "struct Page { page: u32 }".to_string()),
        ("Alias".to_string(), "type Alias = Page;".to_string()),
    ]);
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    assert_eq!(resolve_type(&ty, &known, &definitions).is_some(), resolved);
}

/// A flattened unit struct reads and writes no keys: it contributes
/// nothing (never an `allOf` member `$ref` to its `null` component).
#[test]
fn flattened_unit_struct_contributes_nothing() {
    let known = HashSet::from(["Marker".to_string()]);
    let definitions = HashMap::from([("Marker".to_string(), "struct Marker;".to_string())]);
    let item: syn::ItemStruct =
        syn::parse_str("struct S { id: u8, #[serde(flatten)] marker: Marker }").unwrap();
    let schema = parse_struct_to_schema(&item, &known, &definitions);
    insta::assert_snapshot!(
        "flatten_unit_struct",
        serde_json::to_string(&schema).unwrap()
    );
}

/// A flattened member serde may leave out of the output
/// (`skip_serializing_if`) requires none of its keys in the response view
/// (an opaque member becomes lenient); one it never writes
/// (`skip_serializing`) adds no keys there at all. The request view still
/// requires them.
#[rstest]
#[case::skip_serializing_if("if", r#"skip_serializing_if = "Meta::is_empty""#, "Meta")]
#[case::skip_serializing("always", "skip_serializing", "Meta")]
#[case::opaque_member("opaque", r#"skip_serializing_if = "Kind::is_none""#, "Kind")]
fn omittable_flattened_member_requires_nothing_on_output(
    #[case] name: &str,
    #[case] skip: &str,
    #[case] member: &str,
) {
    let known = HashSet::from(["Meta".to_string(), "Kind".to_string()]);
    let definitions = HashMap::from([
        ("Meta".to_string(), "struct Meta { by: String }".to_string()),
        (
            "Kind".to_string(),
            "#[serde(untagged)] enum Kind { A { a: u8 } }".to_string(),
        ),
    ]);
    let item: syn::ItemStruct = syn::parse_str(&format!(
        "struct Resp {{ id: u32, #[serde(flatten, {skip})] meta: {member} }}"
    ))
    .unwrap();
    let schema = parse_struct_to_schema(&item, &known, &definitions);
    let request =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    insta::assert_snapshot!(
        format!("flatten_omittable_{name}"),
        format!(
            "response: {}\nrequest: {}",
            serde_json::to_string(&schema).unwrap(),
            serde_json::to_string(&request).unwrap()
        )
    );
}

/// serde writes a flattened externally tagged unit variant as the key
/// `{"A": null}` (`FlatMapSerializer::serialize_unit_variant`), never
/// as the string `"A"`.
#[rstest]
#[case::mixed("mixed", "struct S { id: u8, #[serde(flatten)] kind: Kind }")]
#[case::unit_only("unit_only", "struct S { #[serde(flatten)] mode: Option<Mode> }")]
fn flattened_unit_variants_are_keys(#[case] name: &str, #[case] src: &str) {
    let known = HashSet::from(["Kind".to_string(), "Mode".to_string()]);
    let definitions = HashMap::from([
        (
            "Kind".to_string(),
            "enum Kind { A, #[serde(alias = \"bee\")] B { x: u8 } }".to_string(),
        ),
        (
            "Mode".to_string(),
            "enum Mode { On, #[serde(rename = \"off\")] Off }".to_string(),
        ),
    ]);
    let item: syn::ItemStruct = syn::parse_str(src).unwrap();
    let schema = parse_struct_to_schema(&item, &known, &definitions);
    insta::assert_snapshot!(
        format!("flatten_unit_variants_{name}"),
        serde_json::to_string_pretty(&schema).unwrap()
    );
}

/// Only a `{key: null}` object with that one required key is a unit
/// variant's map form.
#[test]
fn null_key_branches_are_single_null_keys() {
    let branch = |value: serde_json::Value| -> SchemaRef {
        serde_json::from_value(value).expect("hand-built branch deserializes")
    };
    let keyed = |key: &str, value: serde_json::Value| {
        branch(serde_json::json!({
            "type": "object", "properties": {key: value}, "required": [key]
        }))
    };
    assert_eq!(
        null_key_branch(&keyed("A", serde_json::json!({"type": "null"}))),
        Some("A")
    );
    let not_null_keys = [
        branch(serde_json::json!({"$ref": "#/components/schemas/Payload"})),
        branch(serde_json::json!({"type": "string", "enum": ["A"]})),
        keyed(
            "A",
            serde_json::json!({"$ref": "#/components/schemas/Payload"}),
        ),
        keyed("A", serde_json::json!({"type": "integer"})),
        branch(serde_json::json!({
            "type": "object",
            "properties": {"A": {"type": "null"}, "B": {"type": "null"}},
            "required": ["A"]
        })),
        branch(serde_json::json!({"type": "object", "properties": {"A": {"type": "null"}}})),
        branch(serde_json::json!({"type": "object", "properties": {}})),
    ];
    for branch in &not_null_keys {
        assert_eq!(null_key_branch(branch), None, "{branch:?}");
    }
}

/// A `$ref` branch (a newtype variant over a component) is kept as is
/// next to the converted unit names.
#[test]
fn flattened_unit_variants_keep_ref_branches() {
    let schema = Schema {
        one_of: Some(vec![
            SchemaRef::Ref(vespera_core::schema::Reference::schema("Payload")),
            SchemaRef::Inline(Box::new(Schema {
                r#enum: Some(vec![serde_json::json!("A")]),
                ..Schema::string()
            })),
        ]),
        ..Schema::default()
    };
    let flattened = flattened_unit_variants(&schema).unwrap();
    assert_eq!(
        serde_json::to_value(&flattened).unwrap()["oneOf"],
        serde_json::json!([
            {"$ref": "#/components/schemas/Payload"},
            {
                "type": "object",
                "properties": {"A": {"type": "null"}},
                "required": ["A"],
                "maxProperties": 1
            }
        ])
    );
}

/// Only a path naming a known definition that serde reads without
/// taking its keys leaves them behind.
#[rstest]
#[case::tuple("(Meta, u8)", false)]
#[case::unknown("Ghost", false)]
#[case::alias("Alias", false)]
#[case::leaving("Meta", true)]
#[case::newtype("Wrapped", true)]
// R69-P2-M1: serde reads an external `serde_json::Value` through
// `deserialize_any`, which leaves every key; a local `Value` (the bare ident)
// is the local struct, which takes its keys.
#[case::external_json_value("serde_json::Value", true)]
#[case::local_value_is_not_it("Value", false)]
fn leaves_keys_needs_a_known_leaving_definition(#[case] ty: &str, #[case] leaves: bool) {
    let definitions = HashMap::from([
        (
            "Audit".to_string(),
            "struct Audit { by: String }".to_string(),
        ),
        (
            "Meta".to_string(),
            "struct Meta { #[serde(flatten)] audit: Audit }".to_string(),
        ),
        ("Wrapped".to_string(), "struct Wrapped(Meta);".to_string()),
        ("Alias".to_string(), "type Alias = Meta;".to_string()),
        ("Value".to_string(), "struct Value { id: u8 }".to_string()),
    ]);
    let ty: syn::Type = syn::parse_str(ty).unwrap();
    assert_eq!(leaves_keys(&ty, &definitions, WRAPPER_DEPTH), leaves);
}

/// A macro-expanded `$ty` arrives as an invisible group.
#[test]
fn resolve_type_peels_invisible_groups() {
    let known = HashSet::from(["Page".to_string()]);
    let definitions =
        HashMap::from([("Page".to_string(), "struct Page { page: u32 }".to_string())]);
    let ty = syn::Type::Group(syn::TypeGroup {
        attrs: Vec::new(),
        group_token: syn::token::Group::default(),
        elem: Box::new(syn::parse_str("Page").unwrap()),
    });
    assert!(resolve_type(&ty, &known, &definitions).is_some());
}

/// An `allOf` that does not start with an inline object (a described
/// `$ref`) has no mergeable keys; an inline non-`$ref` member after the
/// object stays an opaque member.
#[test]
fn decompose_all_of_members() {
    let known = HashSet::<String>::new();
    let definitions = HashMap::<String, String>::new();
    let reference = SchemaRef::Ref(vespera_core::schema::Reference::schema("Page"));
    let described_ref = Schema {
        all_of: Some(vec![reference]),
        ..Schema::default()
    };
    assert!(decompose(&described_ref, &known, &definitions, &[]).is_none());

    let member = SchemaRef::Inline(Box::new(Schema::string()));
    let object_then_inline = Schema {
        all_of: Some(vec![
            SchemaRef::Inline(Box::new(Schema::object())),
            member.clone(),
        ]),
        ..Schema::default()
    };
    let parts = decompose(&object_then_inline, &known, &definitions, &[]).unwrap();
    assert_eq!(parts.opaque.len(), 1);
    assert!(matches!(
        &parts.opaque[0],
        SchemaRef::Inline(schema) if schema.schema_type == Some(SchemaType::String)
    ));
}

/// A flattened tuple is no path to an externally tagged enum (serde's
/// flatten needs a struct or a map; the request view just does not treat it
/// as one).
#[test]
fn flat_enum_is_none_for_a_non_path_type() {
    let ty: syn::Type = syn::parse_str("(u8, u8)").unwrap();
    assert!(flat_enum(&ty, &HashMap::<String, String>::new(), WRAPPER_DEPTH).is_none());
}

/// Request view of a `deny_unknown_fields` struct flattening an enum: the
/// closed object lists the enum's keys and rejects any other key (serde takes
/// one variant key and rejects the rest).
#[test]
fn deny_request_view_lists_the_variant_keys_and_closes() {
    let known = HashSet::from(["DataOnly".to_string()]);
    let definitions = HashMap::from([(
        "DataOnly".to_string(),
        "enum DataOnly { Text(String), Bytes(String) }".to_string(),
    )]);
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] data: DataOnly }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    // The object (first `allOf` member) is closed and lists the variant keys.
    let object = &json["allOf"][0];
    assert_eq!(
        object["additionalProperties"],
        serde_json::json!(false),
        "{json}"
    );
    assert_eq!(object["properties"]["id"]["type"], "integer", "{json}");
    assert_eq!(object["properties"]["Text"]["type"], "string", "{json}");
    assert_eq!(object["properties"]["Bytes"]["type"], "string", "{json}");
    assert!(object["properties"].get("junk").is_none(), "{json}");
    // Exactly one variant key may be present: the branches are `oneOf`.
    assert!(json["allOf"][1]["oneOf"].is_array(), "{json}");
}

/// A struct that flattens an enum, flattened into a `deny_unknown_fields`
/// struct: it has its own flattened member, so serde reads it through
/// `deserialize_map` and consumes NONE of its keys (`Text` is an unknown field
/// to the outer struct, `id2` too). Its variant keys are therefore not listed
/// (R49-P3-M1); the closed object rejects them, and so does serde.
#[test]
fn deny_request_view_rejects_a_nested_enums_keys() {
    let known = HashSet::from(["Nested".to_string(), "DataOnly".to_string()]);
    let definitions = HashMap::from([
        (
            "DataOnly".to_string(),
            "enum DataOnly { Text(String), Bytes(String) }".to_string(),
        ),
        (
            "Nested".to_string(),
            "struct Nested { id2: u8, #[serde(flatten)] data: DataOnly }".to_string(),
        ),
    ]);
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] n: Nested }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    let object = &json["allOf"][0];
    assert_eq!(
        object["additionalProperties"],
        serde_json::json!(false),
        "{json}"
    );
    assert!(object["properties"].get("Text").is_none(), "{json}");
    assert!(object["properties"].get("Bytes").is_none(), "{json}");
    assert_eq!(
        object["properties"]["id2"]["not"],
        serde_json::json!({}),
        "{json}"
    );
}

/// The same struct without `deny_unknown_fields` keeps the object open: serde
/// ignores the variant keys it does not take.
#[test]
fn open_request_view_keeps_the_object_open_for_variant_keys() {
    let known = HashSet::from(["DataOnly".to_string()]);
    let definitions = HashMap::from([(
        "DataOnly".to_string(),
        "enum DataOnly { Text(String), Bytes(String) }".to_string(),
    )]);
    let item: syn::ItemStruct =
        syn::parse_str("struct Req { id: i32, #[serde(flatten)] data: DataOnly }").unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    let object = &json["allOf"][0];
    assert!(object.get("additionalProperties").is_none(), "{json}");
    assert!(object["properties"].get("Text").is_none(), "{json}");
}

/// R48-P3-M1: an OPTIONAL flattened enum under the outer `deny_unknown_fields`
/// takes exactly one variant key (serde leaves a second one to the outer
/// struct, which rejects it), so its request view is a `oneOf` over the keys
/// plus the no-key object, never a lenient `anyOf` with `{}`. Payloads stay
/// lenient (a failing payload makes the `Option` `None`).
#[test]
fn deny_optional_enum_takes_exactly_one_key() {
    let known = HashSet::from(["DataOnly".to_string()]);
    let definitions = HashMap::from([(
        "DataOnly".to_string(),
        "enum DataOnly { Text(String), Bytes(String) }".to_string(),
    )]);
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] data: Option<DataOnly> }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    assert_eq!(
        json["allOf"][0]["additionalProperties"],
        serde_json::json!(false),
        "{json}"
    );
    let exclusive = &json["allOf"][1];
    assert!(exclusive.get("anyOf").is_none(), "{json}");
    let branches = exclusive["oneOf"]
        .as_array()
        .expect("a oneOf over the keys");
    assert_eq!(branches.len(), 3, "{json}");
    assert_eq!(
        branches[0]["required"],
        serde_json::json!(["Text"]),
        "{json}"
    );
    assert_eq!(
        branches[1]["required"],
        serde_json::json!(["Bytes"]),
        "{json}"
    );
    assert_eq!(
        branches[0]["properties"]["Text"]["anyOf"][1],
        serde_json::json!({}),
        "{json}"
    );
    assert_eq!(
        branches[2]["not"]["anyOf"].as_array().map(Vec::len),
        Some(2),
        "{json}"
    );
}

/// The same for `Option<S>` where `S` flattens the enum: `S` reads its members
/// through `deserialize_map` and consumes none of their keys, so under the
/// outer `deny_unknown_fields` every key it leaves is rejected (R49-P3-M1):
/// the enum's keys are not listed and no `oneOf` over them is emitted.
#[test]
fn deny_optional_struct_over_an_enum_rejects_its_keys() {
    let known = HashSet::from(["Nested".to_string(), "DataOnly".to_string()]);
    let definitions = HashMap::from([
        (
            "DataOnly".to_string(),
            "enum DataOnly { Text(String), Bytes(String) }".to_string(),
        ),
        (
            "Nested".to_string(),
            "struct Nested { id2: u8, #[serde(flatten)] data: DataOnly }".to_string(),
        ),
    ]);
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] n: Option<Nested> }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    // Nothing left to merge: the closed object is the whole schema.
    let object = &json;
    assert_eq!(
        object["additionalProperties"],
        serde_json::json!(false),
        "{json}"
    );
    assert_eq!(
        object["properties"]["id2"]["not"],
        serde_json::json!({}),
        "{json}"
    );
    assert!(object["properties"].get("Text").is_none(), "{json}");
    assert!(object["properties"].get("Bytes").is_none(), "{json}");
    assert!(!json.to_string().contains("oneOf"), "{json}");
}

/// R49-P3-M1 (the pending finding's shape): an OPTIONAL enum nested in a
/// REQUIRED flattened struct under the outer `deny_unknown_fields`. serde
/// consumes none of the keys, so the closed object lists none of them; the
/// nested enum's lenient branch cannot reopen the object, which is closed.
#[test]
fn deny_required_struct_over_an_optional_enum_rejects_its_keys() {
    let known = HashSet::from(["Nested".to_string(), "DataOnly".to_string()]);
    let definitions = HashMap::from([
        (
            "DataOnly".to_string(),
            "enum DataOnly { Text(String), Bytes(String) }".to_string(),
        ),
        (
            "Nested".to_string(),
            "struct Nested { #[serde(flatten)] opt: Option<DataOnly> }".to_string(),
        ),
    ]);
    let item: syn::ItemStruct = syn::parse_str(
        "#[serde(deny_unknown_fields)] struct Req { id: i32, #[serde(flatten)] n: Nested }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    let object = &json["allOf"][0];
    assert_eq!(
        object["additionalProperties"],
        serde_json::json!(false),
        "{json}"
    );
    assert!(object["properties"].get("Text").is_none(), "{json}");
    assert!(object["properties"].get("Bytes").is_none(), "{json}");
    assert_eq!(object["properties"]["id"]["format"], "int32", "{json}");
}

/// A newtype that reaches itself (`struct S(Box<S>)`, an uninhabited type) or
/// a pair that does (`A(Box<B>)`, `B(Box<A>)`) is an opaque flattened member:
/// the walk stops at the repeated `$ref` instead of recursing until the macro
/// overflows its stack.
///
/// The newtypes carry a doc comment so that they are documented components:
/// the root is then `allOf: [$ref]` (the cycle guard in `flatten_part`'s
/// `referenced_parts` is what stops the walk), not a bare `$ref` that
/// `decompose` rejects before it looks at the cycle.
#[rstest]
#[case::self_reference("S", &[("S", "/// Self-wrapper.\nstruct S(Box<S>);")])]
#[case::mutual_pair(
    "A",
    &[
        ("A", "/// Wraps B.\nstruct A(Box<B>);"),
        ("B", "/// Wraps A.\nstruct B(Box<A>);"),
    ]
)]
fn cyclic_wrapper_member_is_opaque(#[case] root: &str, #[case] defs: &[(&str, &str)]) {
    let known: HashSet<String> = defs.iter().map(|(name, _)| name.to_string()).collect();
    let definitions: HashMap<String, String> = defs
        .iter()
        .map(|(name, src)| (name.to_string(), src.to_string()))
        .collect();
    let schema = resolve_name(root, &known, &definitions).unwrap();
    assert!(decompose(&schema, &known, &definitions, &[]).is_none());
}

/// A parent that flattens a cyclic wrapper under `deny_unknown_fields` (the
/// request view closes over the member's keys) still terminates.
#[test]
fn cyclic_wrapper_member_terminates_under_deny() {
    let known = HashSet::from(["S".to_string()]);
    let definitions = HashMap::from([(
        "S".to_string(),
        "/// Self-wrapper.\nstruct S(Box<S>);".to_string(),
    )]);
    let item = syn::parse_str::<syn::ItemStruct>(
        "#[serde(deny_unknown_fields)] struct P { id: u8, #[serde(flatten)] s: S }",
    )
    .unwrap();
    let schema =
        request_view::with_request_view(|| parse_struct_to_schema(&item, &known, &definitions));
    let json = serde_json::to_value(&schema).unwrap();
    assert!(json.to_string().contains("\"id\""), "{json}");
}

/// A chain of distinct structs, each flattening the next, is bounded: the
/// recursion limit and the resolution budget stop it, so a chain four times the
/// limit neither overflows the stack nor takes unbounded time (each level
/// re-resolves the one below it, which is exponential without the budget). The
/// output stays finite, and the far end (past the limit) never reaches it.
#[test]
fn flatten_chain_past_the_recursion_limit_stops() {
    // Four times the recursion limit (`MAX_SCHEMA_RECURSION_DEPTH`, 32).
    let links = 128;
    let mut known = HashSet::new();
    let mut definitions = HashMap::new();
    for i in 0..links {
        let next = i + 1;
        known.insert(format!("Link{i}"));
        definitions.insert(
            format!("Link{i}"),
            format!("struct Link{i} {{ v{i}: u8, #[serde(flatten)] next: Link{next} }}"),
        );
    }
    known.insert(format!("Link{links}"));
    definitions.insert(
        format!("Link{links}"),
        format!("struct Link{links} {{ end: u8 }}"),
    );
    let root: syn::ItemStruct =
        syn::parse_str("struct Root { #[serde(flatten)] next: Link0 }").unwrap();
    let json = request_view::with_request_view(|| {
        serde_json::to_string(&parse_struct_to_schema(&root, &known, &definitions)).unwrap()
    });
    // The root refers to the first link; the far end, past the limit, is
    // never resolved into the output.
    assert!(json.contains("#/components/schemas/Link0"), "{json}");
    assert!(!json.contains("\"end\""), "{json}");
}

/// A `serde_json::Map` holds any value, so the response of a struct that
/// flattens one may have any key, whatever `deny_unknown_fields` or a typed map
/// beside it says. The request view still refuses what serde refuses: a key no
/// field reads, or a value the typed map cannot hold.
#[test]
fn a_flattened_map_of_any_values_keeps_the_response_open() {
    use crate::parser::schema::struct_schema::tests_serde_fidelity::accepts;
    type Any = serde_json::Map<String, serde_json::Value>;
    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Denied {
        id: u8,
        #[serde(flatten)]
        rest: Any,
    }
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Counted {
        id: u8,
        #[serde(flatten)]
        counts: HashMap<String, u8>,
        #[serde(flatten)]
        rest: Any,
    }
    let body = serde_json::json!({"id": 1, "note": "text"});
    let (id, rest) = (1, Any::from_iter([("note".to_string(), "text".into())]));
    let denied = serde_json::to_value(Denied {
        id,
        rest: rest.clone(),
    })
    .unwrap();
    let counts = HashMap::new();
    let counted = serde_json::to_value(Counted { id, counts, rest }).unwrap();
    assert_eq!((&denied, &counted), (&body, &body));
    assert!(serde_json::from_value::<Denied>(body.clone()).is_err());
    assert!(serde_json::from_value::<Counted>(body.clone()).is_err());

    let any = "serde_json::Map<String, serde_json::Value>";
    for (src, read) in [
        (
            format!(
                "#[serde(deny_unknown_fields)] struct S {{ id: u8, #[serde(flatten)] rest: {any} }}"
            ),
            false,
        ),
        (
            format!(
                "#[serde(deny_unknown_fields)] struct S {{ id: u8, #[serde(flatten)] rest: Option<{any}> }}"
            ),
            false,
        ),
        (
            format!(
                "struct S {{ id: u8, #[serde(flatten)] counts: HashMap<String, u8>, #[serde(flatten)] rest: {any} }}"
            ),
            false,
        ),
        (
            format!("struct S {{ id: u8, #[serde(flatten)] rest: {any} }}"),
            true,
        ),
    ] {
        let item: syn::ItemStruct = syn::parse_str(&src).unwrap();
        let takes = || {
            let known = HashSet::<String>::new();
            let schema = parse_struct_to_schema(&item, &known, &HashMap::<String, String>::new());
            accepts(
                &serde_json::to_value(schema).unwrap(),
                &body,
                &HashMap::new(),
            )
        };
        assert!(takes(), "response of {src}");
        assert_eq!(
            request_view::with_request_view(takes),
            read,
            "request of {src}"
        );
    }
}

/// The resolution budget is per conversion, not per thread: a generic wrapper
/// with a flattened member (`Page<T> { #[serde(flatten)] meta: Meta, .. }`)
/// used by thousands of handlers on one thread documents its member every
/// time. The count used to start over only for a flatten resolved outside any
/// type conversion, so the 1025th instance on a thread lost its member.
#[rstest]
#[case::plain("struct Page<T> { #[serde(flatten)] meta: Meta, items: Vec<T> }")]
#[case::deny_unknown_fields(
    "#[serde(deny_unknown_fields)] struct Page<T> { #[serde(flatten)] meta: Meta, items: Vec<T> }"
)]
fn the_resolution_budget_starts_over_with_each_conversion(#[case] page: &str) {
    let known = HashSet::from(["Page".to_string(), "Meta".to_string()]);
    let definitions = HashMap::from([
        ("Page".to_string(), page.to_string()),
        ("Meta".to_string(), "struct Meta { total: u32 }".to_string()),
    ]);
    let ty: syn::Type = syn::parse_str("Page<u8>").unwrap();
    let convert = || {
        request_view::with_request_view(|| {
            serde_json::to_string(&parse_type_to_schema_ref(&ty, &known, &definitions))
        })
    };
    let first = convert().unwrap();
    // Twice the budget of one conversion (`MAX_DEFINITION_RESOLUTIONS`).
    for _ in 0..2_100 {
        assert_eq!(convert().unwrap(), first);
    }
}
