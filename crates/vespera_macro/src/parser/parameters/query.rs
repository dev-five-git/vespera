use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use quote::ToTokens;
use syn::Type;
use vespera_core::{
    route::{Parameter, ParameterLocation, ParameterStyle},
    schema::{Schema, SchemaRef, SchemaType, schema_name_of_ref},
};

use super::shared::{
    convert_to_inline_schema, deserialized_instead, deserialized_source, input_rename_all,
    is_defined_struct, is_known_type, is_primitive_or_like, named_struct_fields, newtype_source,
    serde_field_name, struct_definition_keyed,
};
use crate::{
    parser::{
        schema::{
            SerdeSide, apply_field_rules, extract_default, extract_doc_comment,
            extract_field_codec, extract_flatten, extract_serde_skip_flags, parse_struct_to_schema,
            parse_type_to_schema_ref, request_view::component_of_input,
            schema_attrs::extract_schema_constraints, wire_override::field_schema_ref,
        },
        type_groups::{strip_type_groups, unwrap_option},
    },
    schema_macro::type_utils::{is_map_type as utils_is_map_type, is_option_type, option_inner},
};

/// `Query<Struct>` / `axum_extra::extract::OptionalQuery<Struct>` → one
/// parameter per field.
///
/// `OptionalQuery<T>` yields `None` for a request without a query string, so
/// every documented parameter is then optional. (`Option<Query<T>>` does not
/// compile with axum 0.8 — `Query` has no `OptionalFromRequestParts` impl —
/// it is still read as optional, which is harmless.)
///
/// A known named-field struct always answers here, even when none of its
/// fields is documentable (all skipped, only a flattened map, `{}`): it must
/// never fall through to [`parse_query_extractor`]'s single parameter named
/// after the binding, which would be a required parameter nobody sends.
pub(super) fn parse_query_struct_extractor(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    let (query_ty, optional) =
        option_inner(strip_type_groups(ty)).map_or((ty, false), |inner| (inner, true));
    let (inner_ty, optional_query) = query_inner(query_ty)?;
    // A `from = "E"` / `transparent` chain ending in a non-struct (an enum)
    // is documented by [`parse_query_extractor`] instead.
    let inner_ty = &deserialized_source(inner_ty, struct_definitions);
    if utils_is_map_type(inner_ty) {
        return None;
    }
    let mut parameters = if let Some(parameters) =
        parse_query_struct_to_parameters(inner_ty, known_schemas, struct_definitions)
    {
        parameters
    } else {
        named_struct_fields(inner_ty, struct_definitions)?;
        Vec::new()
    };
    if optional || optional_query {
        for parameter in &mut parameters {
            parameter.required = Some(false);
        }
    }
    Some(parameters)
}

/// `T` of a `Query<T>` / `OptionalQuery<T>` type, and whether it is the
/// optional `axum_extra::extract::OptionalQuery`.
fn query_inner(ty: &Type) -> Option<(&Type, bool)> {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    let optional = segment.ident.unraw() == "OptionalQuery";
    if !optional && segment.ident.unraw() != "Query" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first() {
        // serde_urlencoded reads an `Option<T>` through `visit_some`, so
        // `Query<Option<T>>` reads `T`: its fields stay as required as they are.
        Some(syn::GenericArgument::Type(inner_ty)) => {
            let inner_ty = strip_type_groups(inner_ty);
            Some((option_inner(inner_ty).unwrap_or(inner_ty), optional))
        }
        _ => None,
    }
}

/// `Query<T>` for a known `T` that is not a struct (e.g. an internally
/// tagged enum; struct `T`s are handled by [`parse_query_struct_extractor`]
/// first): one parameter named after the binding — with the default `style:
/// form, explode: true` an object schema's properties are the query keys.
/// A tuple struct of several fields cannot be read from a query string's
/// key/value pairs, so it documents nothing. A struct read through `from =
/// "E"` / `transparent` documents its source type when that source is a known
/// non-struct, non-primitive type (e.g. an enum). A plain newtype is read
/// through its field (see [`parse_query_struct_to_parameters`]); a newtype
/// over a non-struct, like a primitive source, documents nothing.
///
/// The parameter is named after the binding, so a non-struct `T` needs a named
/// binding: `_: Query<NonStructEnum>` documents nothing (no name to give it;
/// the `_` pattern is not a compile error).
pub(super) fn parse_query_extractor(
    param_name: &str,
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    let (query_ty, outer_optional) =
        option_inner(strip_type_groups(ty)).map_or((ty, false), |inner| (inner, true));
    let (inner_ty, optional_query) = query_inner(query_ty)?;
    let optional = outer_optional || optional_query;
    let inner_ty = &deserialized_source(inner_ty, struct_definitions);
    if utils_is_map_type(inner_ty)
        || is_primitive_or_like(inner_ty)
        || !is_known_type(inner_ty, known_schemas, struct_definitions)
        || is_defined_struct(inner_ty, struct_definitions)
    {
        return None;
    }

    Some(vec![Parameter {
        name: param_name.to_string(),
        r#in: ParameterLocation::Query,
        description: None,
        required: Some(!optional),
        schema: Some(parse_type_to_schema_ref(
            inner_ty,
            known_schemas,
            struct_definitions,
        )),
        example: None,
        style: None,
        explode: None,
        ..Default::default()
    }])
}

/// One `in: query` parameter per deserialized field of a `Query<Struct>`.
///
/// Mirrors serde's input-side view of the struct: `#[serde(skip)]` /
/// `skip_deserializing` fields are never read from the query string, and
/// `#[serde(flatten)]` fields of a known struct contribute that struct's
/// fields (all optional when the flattened field is an `Option`). A flattened
/// non-struct (e.g. a `HashMap` catch-all) has no fixed names and is left out.
/// (serde buffers flattened values as strings, so with `serde_urlencoded`
/// only string-typed flattened fields deserialize from a query string: a
/// flattened non-string field is documented as a plain string, without the
/// `style` / `explode` of an array.)
///
/// Array fields (`Vec<T>`, sets) are documented as `style: form, explode:
/// true` — repeated keys (`?tag=a&tag=b`). Note that axum's own `Query` uses
/// `serde_urlencoded`, which cannot deserialize repeated keys into a `Vec`;
/// use `axum_extra::extract::Query` for that wire shape.
pub(super) fn parse_query_struct_to_parameters(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    let mut parameters = Vec::new();
    let mut visiting = Vec::new();
    let mut budget = MAX_FLATTEN_NODES;
    collect_query_struct_parameters(
        ty,
        false,
        known_schemas,
        struct_definitions,
        &mut visiting,
        &mut parameters,
        &mut budget,
    );
    (!parameters.is_empty()).then_some(parameters)
}

/// Flatten nesting bound of [`collect_query_struct_parameters`]: a generic
/// struct whose flattened instances grow without repeating stops here.
const MAX_FLATTEN_DEPTH: usize = 32;

/// Total struct nodes one `Query<T>` walk may visit. Each flattened field
/// recurses into its own branch, so several growing flatten fields multiply
/// (two fields of depth 32 visit 2^33 instances) before the depth bound helps.
const MAX_FLATTEN_NODES: usize = 4096;

fn collect_query_struct_parameters(
    ty: &Type,
    force_optional: bool,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    visiting: &mut Vec<String>,
    parameters: &mut Vec<Parameter>,
    budget: &mut usize,
) {
    // A (boxed) struct that flattens itself would recurse forever. Keyed by
    // the resolved definition (`b::Foo` / `a::Foo`), not the bare ident: two
    // same-named structs of one flatten chain are different structs. And by
    // the instance (`Wrap<Filter>` vs `Wrap<Wrap<Filter>>`): a generic wrapper
    // that flattens another instance of itself is not a cycle. Instances that
    // keep growing (`S<T>` flattening `S<Vec<T>>`) stop at the depth bound.
    let Some((struct_key, struct_item)) = struct_definition_keyed(ty, struct_definitions) else {
        return;
    };
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let instance_key = format!("{struct_key} {}", ty.to_token_stream());
    if visiting.contains(&instance_key) || visiting.len() >= MAX_FLATTEN_DEPTH {
        return;
    }
    visiting.push(instance_key);
    // Container `#[serde(from = "X")]` / `try_from` (or `#[schema(value_type =
    // X)]`), `#[serde(transparent)]` (named or tuple struct), or a plain
    // newtype (`struct W(Filter);`, which serde reads through
    // `deserialize_newtype_struct`, handing the query string to its field):
    // serde reads `X` / the field's type from the query string, never this
    // struct's own fields. Any other tuple / unit struct has no named keys.
    let source = deserialized_instead(&struct_item).or_else(|| newtype_source(&struct_item));
    if let Some(source) = &source {
        collect_query_struct_parameters(
            source,
            force_optional,
            known_schemas,
            struct_definitions,
            visiting,
            parameters,
            budget,
        );
    }
    if source.is_some() || !matches!(struct_item.fields, syn::Fields::Named(_)) {
        visiting.pop();
        return;
    }
    let rename_all = input_rename_all(&struct_item.attrs);
    // Container `#[serde(default)]` fills every missing field from
    // `Default`, so no field of this struct is required in the query string.
    let container_default = extract_default(&struct_item.attrs).is_some();

    for field in &struct_item.fields {
        let skip_flags = extract_serde_skip_flags(&field.attrs);
        if skip_flags.skip || skip_flags.skip_deserializing {
            continue;
        }
        // A `$t:ty` fragment or `(T)` field is the same type: look through it.
        let field_ty = strip_type_groups(&field.ty);
        let is_optional = is_option_type(field_ty);

        if extract_flatten(&field.attrs) {
            let flattened_ty = unwrap_option(field_ty);
            let first_flattened = parameters.len();
            collect_query_struct_parameters(
                flattened_ty,
                force_optional || is_optional,
                known_schemas,
                struct_definitions,
                visiting,
                parameters,
                budget,
            );
            string_flattened_parameters(&mut parameters[first_flattened..]);
            continue;
        }

        // #[serde(default)] fields are optional in request inputs even
        // when the Rust type is non-Option (B4: request optional).
        let has_default = extract_default(&field.attrs).is_some();
        // serde fills an absent `Option` field with `None` only when it reads
        // the field itself: a custom `deserialize_with` / `with` makes the key
        // mandatory (`missing_field`) unless the field has a `default`.
        let absent_is_none = is_optional && !extract_field_codec(&field.attrs).deserialize;
        let mut field_schema = field_schema_ref(
            field,
            &extract_schema_constraints(&field.attrs),
            SerdeSide::Deserialize,
            known_schemas,
            struct_definitions,
        );

        if let SchemaRef::Ref(ref_ref) = &field_schema
            && let Some(type_name) = schema_name_of_ref(&ref_ref.ref_path)
            // A request-view `$ref` names the `Input` component.
            && let type_name = component_of_input(&type_name).unwrap_or(type_name)
            && let Some(struct_def) = struct_definitions.get(type_name.as_str())
            && let Ok(nested_struct_item) = syn::parse_str::<syn::ItemStruct>(struct_def)
        {
            let nested_schema =
                parse_struct_to_schema(&nested_struct_item, known_schemas, struct_definitions);
            field_schema = SchemaRef::Inline(Box::new(nested_schema));
        }
        // `#[schema(..)]` / `#[garde(..)]` rules a `Validated<Query<T>>` enforces.
        apply_field_rules(
            &mut field_schema,
            field,
            &extract_schema_constraints(&field.attrs),
        );

        let is_array = matches!(
            &field_schema,
            SchemaRef::Inline(schema) if schema.schema_type == Some(SchemaType::Array)
        );
        parameters.push(Parameter {
            name: serde_field_name(field, rename_all.as_deref()),
            r#in: ParameterLocation::Query,
            // The field's doc comment documents the parameter.
            description: extract_doc_comment(&field.attrs),
            required: Some(!(force_optional || absent_is_none || has_default || container_default)),
            schema: Some(convert_to_inline_schema(field_schema, is_optional)),
            example: None,
            style: is_array.then_some(ParameterStyle::Form),
            explode: is_array.then_some(true),
            ..Default::default()
        });
    }
    visiting.pop();
}

/// serde hands a flattened struct's values over as strings (see
/// [`parse_query_struct_to_parameters`]): every parameter that came from a
/// flattened field and is not a string is documented as one.
fn string_flattened_parameters(parameters: &mut [Parameter]) {
    for parameter in parameters {
        let is_string = matches!(
            &parameter.schema,
            Some(SchemaRef::Inline(schema)) if schema.schema_type == Some(SchemaType::String)
        );
        if !is_string {
            parameter.schema = Some(SchemaRef::Inline(Box::new(Schema::string())));
            parameter.style = None;
            parameter.explode = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use syn::Type;
    use vespera_core::{
        route::ParameterLocation,
        schema::{SchemaRef, SchemaType},
    };

    use super::*;
    use crate::parser::parameters::parse_function_parameter;

    /// `(name, required, style, explode)` of every query parameter.
    type ParamShape = (String, Option<bool>, Option<ParameterStyle>, Option<bool>);

    fn query_shapes(ty: &str, defs: &[(&'static str, &'static str)]) -> Vec<ParamShape> {
        let struct_definitions: HashMap<&str, &str> = defs.iter().copied().collect();
        let ty: Type = syn::parse_str(ty).unwrap();
        parse_query_struct_to_parameters(&ty, &HashSet::new(), &struct_definitions)
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.name, p.required, p.style, p.explode))
            .collect()
    }

    fn shape(name: &str, required: bool) -> ParamShape {
        (name.to_string(), Some(required), None, None)
    }

    fn array_shape(name: &str, required: bool) -> ParamShape {
        (
            name.to_string(),
            Some(required),
            Some(ParameterStyle::Form),
            Some(true),
        )
    }

    #[rstest::rstest]
    #[case::skips_non_deserialized_fields(
        "Q",
        vec![(
            "Q",
            r"pub struct Q {
                #[serde(skip)] pub internal: String,
                #[serde(skip_deserializing)] pub computed: i32,
                #[serde(skip_serializing)] pub input_only: i32,
                pub q: String,
            }",
        )],
        vec![shape("input_only", true), shape("q", true)]
    )]
    #[case::flatten_expands_known_struct(
        "Q",
        vec![
            ("Q", r"pub struct Q { pub q: String, #[serde(flatten)] pub page: Page }"),
            ("Page", r#"#[serde(rename_all = "camelCase")] pub struct Page { pub page_size: u32, pub cursor: Option<String> }"#),
        ],
        vec![shape("q", true), shape("pageSize", true), shape("cursor", false)]
    )]
    #[case::flatten_option_makes_fields_optional(
        "Q",
        vec![
            ("Q", r"pub struct Q { #[serde(flatten)] pub page: Option<Page> }"),
            ("Page", r"pub struct Page { pub page: u32 }"),
        ],
        vec![shape("page", false)]
    )]
    #[case::flatten_unknown_type_is_left_out(
        "Q",
        vec![(
            "Q",
            r"pub struct Q { pub q: String, #[serde(flatten)] pub rest: HashMap<String, String> }",
        )],
        vec![shape("q", true)]
    )]
    #[case::self_flatten_terminates(
        "Q",
        vec![("Q", r"pub struct Q { pub q: String, #[serde(flatten)] pub again: Q }")],
        vec![shape("q", true)]
    )]
    // serde_urlencoded forwards `deserialize_newtype_struct` to the field.
    #[case::newtype_struct_reads_its_field(
        "Q",
        vec![
            ("Q", r"pub struct Q(pub Filter);"),
            ("Filter", r"pub struct Filter { pub q: String, pub page: Option<u32> }"),
        ],
        vec![shape("q", true), shape("page", false)]
    )]
    // `Wrap<Wrap<Filter>>` flattens another instance of `Wrap`: not a cycle.
    // Intermediate state only: this collector returns the two `tag` entries
    // (one per `Wrap` instance) and the operation layer
    // (`operation.rs` `deduplicate_parameters`) collapses them to one `(name,
    // in)` pair before the spec is written. The duplicate is expected here.
    #[case::generic_wrapper_of_its_own_instance(
        "Wrap<Wrap<Filter>>",
        vec![
            ("Wrap", r"pub struct Wrap<T> { #[serde(flatten)] pub inner: T, pub tag: String }"),
            ("Filter", r"pub struct Filter { pub q: String }"),
        ],
        vec![shape("q", true), shape("tag", true), shape("tag", true)]
    )]
    #[case::array_fields_use_form_explode(
        "Q",
        vec![(
            "Q",
            r"pub struct Q { pub tags: Vec<String>, pub ids: Option<HashSet<u32>>, pub one: u32 }",
        )],
        vec![array_shape("tags", true), array_shape("ids", false), shape("one", true)]
    )]
    #[case::container_default_makes_fields_optional(
        "Q",
        vec![("Q", r"#[serde(default)] pub struct Q { pub page: u32, pub q: String }")],
        vec![shape("page", false), shape("q", false)]
    )]
    #[case::deserialize_side_names(
        "Q",
        vec![(
            "Q",
            r#"#[serde(rename_all(serialize = "camelCase", deserialize = "kebab-case"))]
            pub struct Q {
                pub page_size: u32,
                #[serde(rename(serialize = "out", deserialize = "in"))] pub x: u8,
            }"#,
        )],
        vec![shape("page-size", true), shape("in", true)]
    )]
    fn query_struct_shapes(
        #[case] ty: &str,
        #[case] defs: Vec<(&'static str, &'static str)>,
        #[case] expected: Vec<ParamShape>,
    ) {
        assert_eq!(query_shapes(ty, &defs), expected);
    }

    /// Two same-named structs in one flatten chain are different structs: the
    /// recursion guard keys them by their resolved definition, so the inner
    /// `crate::a::Foo` is read too (not skipped as a recursion of `b::Foo`).
    #[test]
    fn same_ident_structs_in_one_flatten_chain_are_both_read() {
        let defs = [
            ("a::Foo", "pub struct Foo { pub a_field: i32 }"),
            ("crate::a::Foo", "pub struct Foo { pub a_field: i32 }"),
            (
                "b::Foo",
                "pub struct Foo { #[serde(flatten)] pub inner: crate::a::Foo, pub b_field: i32 }",
            ),
            ("Q", "pub struct Q { #[serde(flatten)] pub page: b::Foo }"),
        ];
        assert_eq!(
            query_shapes("Q", &defs),
            vec![shape("a_field", true), shape("b_field", true)]
        );
    }

    /// `G<T>` flattening `G<Vec<T>>` is a new instance every level, never a
    /// repeat: it stops at the depth bound instead of expanding forever.
    #[test]
    fn growing_generic_flatten_stops_at_depth_bound() {
        let defs = [(
            "G",
            "pub struct G<T> { pub own: T, #[serde(flatten)] pub next: G<Vec<T>> }",
        )];
        let params = query_shapes("G<u8>", &defs);
        assert_ne!(params.len(), 0);
        assert!(params.len() <= MAX_FLATTEN_DEPTH);
        assert!(params.iter().all(|param| param.0 == "own"));
    }

    /// Two growing flatten fields branch at every level: without the node
    /// budget the walk visits 2^depth instances. It must stop and return.
    #[test]
    fn two_growing_flatten_fields_stay_within_the_node_budget() {
        let defs = [(
            "G",
            "pub struct G<T> { pub own: T, #[serde(flatten)] pub a: G<Vec<T>>, #[serde(flatten)] pub b: G<Vec<T>> }",
        )];
        let params = query_shapes("G<u8>", &defs);
        assert_ne!(params.len(), 0);
        assert!(params.len() <= MAX_FLATTEN_NODES);
        assert!(params.iter().all(|param| param.0 == "own"));
    }

    /// A plain newtype over an enum documents nothing at the top level
    /// (its field is not a struct), while the bare enum is documented.
    #[test]
    fn newtype_over_a_non_struct_documents_nothing() {
        let struct_definitions: HashMap<&str, &str> =
            HashMap::from([("Id", "pub struct Id(pub Status);")]);
        let known_schemas: HashSet<&str> = HashSet::from(["Status"]);
        let newtype: Type = syn::parse_str("Query<Id>").unwrap();
        assert!(
            parse_query_extractor("id", &newtype, &known_schemas, &struct_definitions).is_none()
        );
        let bare: Type = syn::parse_str("Query<Status>").unwrap();
        let params = parse_query_extractor("status", &bare, &known_schemas, &struct_definitions)
            .expect("the enum is documented");
        assert_eq!(params[0].name, "status");
    }

    #[test]
    fn parse_query_struct_to_parameters_cases() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();

        struct_definitions.insert(
            "QueryParams",
            r#"#[serde(rename_all = "camelCase")]
            pub struct QueryParams {
                pub page: i32,
                #[serde(rename = "per_page")]
                pub limit: Option<i32>,
                pub search: String,
            }"#,
        );

        let ty: Type = syn::parse_str("QueryParams").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query params should parse");
        assert_eq!(params.len(), 3);
        assert_eq!(params[0].name, "page");
        assert_eq!(params[0].r#in, ParameterLocation::Query);
        assert_eq!(params[1].name, "per_page");
        assert_eq!(params[1].r#in, ParameterLocation::Query);
        assert_eq!(params[2].name, "search");
        assert_eq!(params[2].r#in, ParameterLocation::Query);

        struct_definitions.insert("NestedQuery", r"pub struct NestedQuery { pub user: User }");
        struct_definitions.insert("User", r"pub struct User { pub id: i32 }");
        known_schemas.insert("User");

        let ty: Type = syn::parse_str("NestedQuery").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_some()
        );
        let ty: Type = syn::parse_str("i32").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none()
        );
        let ty: Type = syn::parse_str("UnknownStruct").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none()
        );

        struct_definitions.insert("TupleQuery", r"pub struct TupleQuery(i32);");
        let ty: Type = syn::parse_str("TupleQuery").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none()
        );

        struct_definitions.insert("EmptyQuery", r"pub struct EmptyQuery {}");
        let ty: Type = syn::parse_str("EmptyQuery").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none()
        );

        struct_definitions.insert("BrokenQuery", "pub struct BrokenQuery {");
        let ty: Type = syn::parse_str("BrokenQuery").unwrap();
        assert!(
            parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions).is_none()
        );

        struct_definitions.insert(
            "OptionalQuery",
            r"pub struct OptionalQuery { pub required: i32, pub optional: Option<String> }",
        );
        let ty: Type = syn::parse_str("OptionalQuery").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("optional query should parse");
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].required, Some(true));
        assert_eq!(params[1].required, Some(false));
    }

    #[test]
    fn query_single_non_struct_known_type() {
        let mut known_schemas = HashSet::new();
        known_schemas.insert("CustomId");
        let func: syn::ItemFn = syn::parse_str("fn test(id: Query<CustomId>) {}").unwrap();
        let path_params: Vec<String> = vec![];
        let path_param_set: HashSet<&str> = HashSet::new();

        for arg in &func.sig.inputs {
            let result = parse_function_parameter(
                arg,
                &path_params,
                &path_param_set,
                &known_schemas,
                &HashMap::<&str, &str>::new(),
            );
            assert!(result.is_some(), "Expected single Query parameter");
            let params = result.unwrap();
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].r#in, ParameterLocation::Query);
        }
    }

    #[test]
    fn parse_query_struct_empty_path_segments() {
        use syn::punctuated::Punctuated;

        let ty = Type::Path(syn::TypePath {
            attrs: Vec::new(),
            qself: None,
            path: syn::Path {
                leading_colon: None,
                segments: Punctuated::new(),
            },
        });
        assert!(
            parse_query_struct_to_parameters(
                &ty,
                &HashSet::<&str>::new(),
                &HashMap::<&str, &str>::new()
            )
            .is_none()
        );
    }

    #[test]
    fn schema_ref_to_inline_conversion_optional() {
        let mut struct_definitions = HashMap::new();
        struct_definitions.insert(
            "QueryWithOptional",
            r"pub struct QueryWithOptional { pub count: Option<i32> }",
        );

        let ty: Type = syn::parse_str("QueryWithOptional").unwrap();
        let params =
            parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
                .expect("query should parse");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].required, Some(false));
        match &params[0].schema {
            Some(SchemaRef::Inline(schema)) => assert_eq!(schema.nullable, Some(true)),
            _ => panic!("Expected inline schema with nullable"),
        }
    }

    #[test]
    fn schema_ref_preserved_for_required_field() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();
        struct_definitions.insert(
            "QueryWithRef",
            r"pub struct QueryWithRef { pub item: RefType }",
        );
        known_schemas.insert("RefType");

        let ty: Type = syn::parse_str("QueryWithRef").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query should parse");
        match &params[0].schema {
            Some(SchemaRef::Ref(r)) => assert_eq!(r.ref_path, "#/components/schemas/RefType"),
            _ => panic!("Expected $ref schema for required known type"),
        }
    }

    #[test]
    fn schema_ref_converted_to_inline_with_struct_def() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();
        struct_definitions.insert(
            "QueryWithNested",
            r"pub struct QueryWithNested { pub nested: NestedType }",
        );
        known_schemas.insert("NestedType");
        struct_definitions.insert("NestedType", r"pub struct NestedType { pub value: i32 }");

        let ty: Type = syn::parse_str("QueryWithNested").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query should parse");
        assert!(matches!(params[0].schema, Some(SchemaRef::Inline(_))));
    }

    #[test]
    fn schema_ref_is_preserved_when_nested_definition_is_invalid() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();
        struct_definitions.insert(
            "QueryWithBrokenNested",
            r"pub struct QueryWithBrokenNested { pub nested: BrokenNested }",
        );
        known_schemas.insert("BrokenNested");
        struct_definitions.insert("BrokenNested", "pub struct BrokenNested {");

        let ty: Type = syn::parse_str("QueryWithBrokenNested").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query should parse");
        assert!(matches!(params[0].schema, Some(SchemaRef::Ref(_))));
    }

    #[test]
    fn query_struct_with_enum_field_produces_ref() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();
        struct_definitions.insert(
            "FilterParams",
            r"pub struct FilterParams { pub status: Status, pub page: i32 }",
        );
        known_schemas.insert("Status");
        struct_definitions.insert("Status", r"pub enum Status { Active, Inactive, Pending }");

        let ty: Type = syn::parse_str("FilterParams").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query should parse");
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].name, "status");
        assert_eq!(params[0].r#in, ParameterLocation::Query);
        assert_eq!(params[0].required, Some(true));
        match &params[0].schema {
            Some(SchemaRef::Ref(r)) => assert_eq!(r.ref_path, "#/components/schemas/Status"),
            _ => panic!(
                "Expected $ref for enum query parameter, got: {:?}",
                params[0].schema
            ),
        }
        assert_eq!(params[1].name, "page");
        match &params[1].schema {
            Some(SchemaRef::Inline(s)) => assert_eq!(s.schema_type, Some(SchemaType::Integer)),
            _ => panic!("Expected inline integer schema"),
        }
    }

    #[test]
    fn query_struct_serde_default_field_is_optional() {
        // B4: #[serde(default)] makes a non-Option query field optional in
        // request inputs (it can be omitted; the server fills the default).
        let mut struct_definitions = HashMap::new();
        struct_definitions.insert(
            "Paged",
            r"pub struct Paged {
                #[serde(default)]
                pub page: i32,
                pub q: String,
            }",
        );
        let ty: Type = syn::parse_str("Paged").unwrap();
        let params =
            parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
                .expect("query should parse");
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].name, "page");
        assert_eq!(params[0].required, Some(false)); // default → optional
        assert_eq!(params[1].name, "q");
        assert_eq!(params[1].required, Some(true));
    }

    #[test]
    fn query_struct_with_optional_enum_field() {
        let mut struct_definitions = HashMap::new();
        let mut known_schemas = HashSet::new();
        struct_definitions.insert(
            "FilterParams",
            r"pub struct FilterParams { pub status: Option<Status> }",
        );
        known_schemas.insert("Status");
        struct_definitions.insert("Status", r"pub enum Status { Active, Inactive }");

        let ty: Type = syn::parse_str("FilterParams").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &known_schemas, &struct_definitions)
            .expect("query should parse");
        assert_eq!(params[0].required, Some(false));
        match &params[0].schema {
            Some(SchemaRef::Inline(s)) => {
                assert_eq!(s.ref_path, Some("#/components/schemas/Status".to_string()));
                assert_eq!(s.nullable, Some(true));
            }
            _ => panic!("Expected inline schema with ref_path and nullable for Option<Enum>"),
        }
    }

    #[test]
    fn query_extractor_rejects_missing_or_non_type_generic_and_non_path_struct() {
        let bare: Type = syn::parse_quote!(Query);
        assert!(parse_query_extractor("q", &bare, &HashSet::new(), &HashMap::new()).is_none());
        let lifetime: Type = syn::parse_quote!(Query<'static>);
        assert!(parse_query_extractor("q", &lifetime, &HashSet::new(), &HashMap::new()).is_none());
        let tuple: Type = syn::parse_quote!((String,));
        assert!(
            parse_query_struct_to_parameters(&tuple, &HashSet::new(), &HashMap::new()).is_none()
        );
    }

    /// `Query<Struct>` needs no binding name: destructured and `_` patterns
    /// document the fields too. `Option<Query<T>>` (not an axum 0.8 extractor:
    /// `Query` has no `OptionalFromRequestParts` impl, but it is still read as
    /// optional) makes every parameter optional. Field doc comments become
    /// parameter descriptions.
    #[rstest::rstest]
    #[case::destructured(
        "fn h(Query(Pagination { page, per_page }): Query<Pagination>) {}",
        true
    )]
    #[case::wildcard("fn h(_: Query<Pagination>) {}", true)]
    #[case::inner_wildcard("fn h(Query(_): Query<Pagination>) {}", true)]
    #[case::optional("fn h(q: Option<Query<Pagination>>) {}", false)]
    fn query_struct_patterns(#[case] src: &str, #[case] required: bool) {
        let struct_definitions: HashMap<&str, &str> = HashMap::from([(
            "Pagination",
            "pub struct Pagination {
 /// Page number
 pub page: u32, pub per_page: u32 }",
        )]);
        let func: syn::ItemFn = syn::parse_str(src).unwrap();
        let arg = func.sig.inputs.first().unwrap();
        let params = parse_function_parameter(
            arg,
            &[],
            &HashSet::new(),
            &HashSet::new(),
            &struct_definitions,
        )
        .expect("query parameters");
        let shapes: Vec<(&str, Option<bool>, Option<&str>)> = params
            .iter()
            .map(|p| (p.name.as_str(), p.required, p.description.as_deref()))
            .collect();
        assert_eq!(
            shapes,
            vec![
                ("page", Some(required), Some("Page number")),
                ("per_page", Some(required), None),
            ]
        );
    }

    #[rstest::rstest]
    #[case::optional_map("fn h(q: Option<Query<HashMap<String, String>>>) {}")]
    #[case::wildcard_scalar("fn h(_: Query<String>) {}")]
    fn query_without_struct_fields_yields_nothing(#[case] src: &str) {
        let func: syn::ItemFn = syn::parse_str(src).unwrap();
        let arg = func.sig.inputs.first().unwrap();
        assert!(
            parse_function_parameter(arg, &[], &HashSet::new(), &HashSet::new(), &HashMap::new())
                .is_none()
        );
    }

    /// `#[schema(..)]` and `#[garde(..)]` rules a `Validated<Query<T>>`
    /// enforces are documented on each query parameter's schema.
    #[test]
    fn query_struct_parameters_document_validation_rules() {
        let struct_definitions: HashMap<&str, &str> = std::iter::once((
            "Search",
            r"pub struct Search {
                #[schema(min_length = 2)] pub q: String,
                #[garde(range(min = 1, max = 100))] pub limit: Option<u32>,
            }",
        ))
        .collect();
        let ty: Type = syn::parse_str("Search").unwrap();
        let params = parse_query_struct_to_parameters(&ty, &HashSet::new(), &struct_definitions)
            .expect("query parameters");
        insta::assert_snapshot!(
            "query_struct_parameters_validation_rules",
            serde_json::to_string_pretty(&params).unwrap()
        );
    }

    #[test]
    fn query_struct_fields_honour_value_type_and_custom_deserializers() {
        let struct_definitions = HashMap::from([(
            "Window",
            r#"pub struct Window {
                #[serde(deserialize_with = "parse_unix")]
                #[schema(value_type = i64)]
                pub since: DateTime<Utc>,
                #[serde(deserialize_with = "parse_csv")]
                pub tags: Vec<String>,
            }"#,
        )]);
        let ty: Type = syn::parse_str("Window").unwrap();
        let params =
            parse_query_struct_to_parameters(&ty, &HashSet::<&str>::new(), &struct_definitions)
                .expect("query should parse");
        let schemas: Vec<String> = params
            .iter()
            .map(|p| serde_json::to_string(&p.schema).unwrap())
            .collect();
        insta::assert_snapshot!("query_wire_override_fields", schemas.join("\n"));
    }

    /// A flattened `u32` / `Vec<u32>` cannot be read back from a query string
    /// (serde's flatten buffers `"10"` as a string), so it is documented as a
    /// string, with no array style; a flattened `String` keeps its own schema.
    #[test]
    fn flattened_non_string_fields_are_documented_as_strings() {
        let ty: Type = syn::parse_str("Q").unwrap();
        let struct_definitions: HashMap<&str, &str> = HashMap::from([
            ("Q", "pub struct Q { #[serde(flatten)] pub page: Page }"),
            (
                "Page",
                "pub struct Page { pub page_size: u32, pub tags: Vec<u32>, pub name: String }",
            ),
        ]);
        let parameters =
            parse_query_struct_to_parameters(&ty, &HashSet::new(), &struct_definitions).unwrap();
        let parameter = |name: &str| {
            parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap_or_else(|| panic!("no `{name}` parameter"))
        };
        let string = serde_json::json!({ "type": "string" });
        assert_eq!(
            serde_json::to_value(&parameter("page_size").schema).unwrap(),
            string
        );
        assert_eq!(
            serde_json::to_value(&parameter("tags").schema).unwrap(),
            string
        );
        assert_eq!(parameter("tags").style, None);
        assert_eq!(parameter("tags").explode, None);
        assert_eq!(
            serde_json::to_value(&parameter("name").schema).unwrap(),
            string
        );
    }
}
