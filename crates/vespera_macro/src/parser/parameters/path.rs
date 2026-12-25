use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use syn::Type;
use vespera_core::{
    route::{Parameter, ParameterLocation},
    schema::{Schema, SchemaRef, SchemaType},
};

use super::shared::{
    MAX_CONVERSION_DEPTH, deserialized_instead, input_rename_all, is_read_from_a_string,
    named_struct_fields, newtype_source, serde_field_name, struct_definition,
};
use crate::parser::type_groups::{strip_type_groups, unwrap_option};
use crate::{
    parser::{
        response::Shadows,
        schema::{
            SerdeKeys, SerdeSide, apply_field_rules, definition_key, extract_doc_comment,
            extract_serde_skip_flags, flattened_member, parse_type_to_schema_ref, peel,
            schema_attrs::extract_schema_constraints, wire_override::field_schema_ref,
        },
    },
    schema_macro::type_utils::{is_map_type as utils_is_map_type, last_path_segment},
    vespera_impl::json,
};

/// A required `in: path` parameter.
pub(in crate::parser) fn path_parameter(name: &str, schema: SchemaRef) -> Parameter {
    Parameter {
        name: name.to_string(),
        r#in: ParameterLocation::Path,
        description: None,
        required: Some(true),
        schema: Some(schema),
        example: None,
        style: None,
        explode: None,
        ..Default::default()
    }
}

/// Inline `{type: string}` — the schema of a path segment whose Rust type is
/// unknown (no extractor, a missing tuple position, or a struct field that
/// does not exist).
pub(in crate::parser) fn string_path_schema() -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema::string()))
}

/// One `in: path` parameter per `{name}` of the route path, typed from the
/// handler's `Path<T>` extractor:
///
/// - `Path<(A, B)>`: positional — the n-th tuple element types the n-th
///   segment (missing positions fall back to `string`); a longer tuple is
///   aligned from the end (its leading elements belong to a nest prefix).
/// - `Path<Struct>` (a known named-field struct): each segment is typed by the
///   struct field with the same serde name (`rename` / `rename_all`
///   respected); unmatched segments fall back to `string`.
/// - `Path<HashMap<String, V>>` / `Path<Vec<T>>` / `Path<[T; N]>`: every
///   segment is a `V` / `T` / `T` (serde reads `[T; N]` as a tuple, but all
///   its elements share one type).
/// - a struct with container `#[serde(from = "X")]` / `try_from`: typed from `X`.
/// - a newtype struct `struct Ids(X);` with several segments: typed from `X`.
/// - any other `Path<T>`: `T` types the segment when the route has exactly
///   one; with several segments a scalar cannot match them, so each is
///   documented as `string`.
pub(in crate::parser) fn path_extractor_parameters(
    inner_ty: &Type,
    path_params: &[String],
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Vec<Parameter> {
    // A `$t:ty` / `(T)` argument is the type it wraps, and axum reads an
    // `Option<T>` extractor as its `Some` (`visit_some`): `Path<Option<Ids>>`
    // is read as `Path<Ids>` in every shape below, and so is `Path<Box<Ids>>`.
    let inner_ty = peel(unwrap_option(peel(inner_ty)));
    if let Type::Tuple(tuple) = inner_ty {
        // axum fills the tuple in full-path order, so a tuple LONGER than the
        // route's own parameters starts with the ones a nest prefix
        // (`Router::nest("/{tenant}", ..)`) supplies: the route's segments are
        // its LAST elements.
        let offset = tuple.elems.len().saturating_sub(path_params.len());
        return path_params
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                let schema = tuple
                    .elems
                    .get(offset + idx)
                    .map_or_else(string_path_schema, |elem| {
                        segment_schema(elem, known_schemas, struct_definitions)
                    });
                path_parameter(name, schema)
            })
            .into_list();
    }

    path_parameters_from(inner_ty, path_params, known_schemas, struct_definitions, 0)
}

fn path_parameters_from(
    inner_ty: &Type,
    path_params: &[String],
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    depth: usize,
) -> Vec<Parameter> {
    let inner_ty = peel(inner_ty);
    if let Type::Tuple(_) = inner_ty {
        return path_extractor_parameters(inner_ty, path_params, known_schemas, struct_definitions);
    }

    // `Path<HashMap<String, V>>` / `Path<Vec<T>>`: axum hands every segment
    // to the map / sequence, so each one is a `V` / `T` — never the whole
    // object or array. `Path<[T; N]>` is the same: serde reads it as a tuple
    // whose elements all share the type `T`. This arm also runs after a
    // newtype / `serde(from | try_from | transparent)` hop, so
    // `struct Segs([u32; 2]);` documents each segment as `T`. The crate's own
    // `HashSet<T>` is none.
    let shadows = Shadows {
        known_schemas,
        struct_definitions,
    };
    let collection_element = match inner_ty {
        Type::Array(array) => Some(array.elem.as_ref()),
        _ if shadows.names_user_type(inner_ty) => None,
        _ => path_collection_element(inner_ty),
    };
    if let Some(element) = collection_element {
        return path_params
            .iter()
            .map(|name| {
                path_parameter(
                    name,
                    segment_schema(element, known_schemas, struct_definitions),
                )
            })
            .into_list();
    }

    let struct_item = struct_definition(inner_ty, struct_definitions);
    // Container `#[serde(from = "X")]` / `try_from` (or `#[schema(value_type
    // = X)]`), or `#[serde(transparent)]` (named or tuple struct): the
    // segments are deserialized as `X` / the transparent field's type, not
    // as these fields. A plain newtype (`struct Ids(TwoIds);`,
    // `struct Segs(Vec<u32>);`) is read as its field too: axum's
    // `deserialize_newtype_struct` hands it the whole path, so several
    // segments are typed by the field's type (one segment keeps the
    // newtype's own schema below).
    let multi = path_params.len() > 1;
    if depth < MAX_CONVERSION_DEPTH
        && let Some(source) = struct_item.as_ref().and_then(|item| {
            deserialized_instead(item).or_else(|| multi.then(|| newtype_source(item)).flatten())
        })
    {
        return path_parameters_from(
            &source,
            path_params,
            known_schemas,
            struct_definitions,
            depth + 1,
        );
    }
    if let Some(struct_item) = struct_item
        .as_ref()
        .filter(|struct_item| matches!(struct_item.fields, syn::Fields::Named(_)))
    {
        return path_params
            .iter()
            .map(|name| {
                let found = find_path_field(struct_item, name, struct_definitions, depth);
                let field = found.as_ref().map(|(field, _)| field);
                let schema =
                    found
                        .as_ref()
                        .map_or_else(string_path_schema, |(field, flattened)| {
                            let schema =
                                typed_field_schema(field, known_schemas, struct_definitions);
                            // serde buffers a flattened struct's values through
                            // `deserialize_any`, which axum's path deserializer
                            // answers with a string: only a field read from one
                            // reads it back (a number / bool field rejects it, or
                            // an `Option` flatten silently becomes `None`).
                            let read = || {
                                is_read_from_a_string(
                                    &schema,
                                    field,
                                    &extract_schema_constraints(&field.attrs),
                                    known_schemas,
                                    struct_definitions,
                                )
                            };
                            if *flattened && !read() {
                                string_path_schema()
                            } else {
                                schema
                            }
                        });
                // The field's doc comment documents the parameter.
                Parameter {
                    description: field.and_then(|field| extract_doc_comment(&field.attrs)),
                    ..path_parameter(name, schema)
                }
            })
            .into_list();
    }

    if let Some(syn::Fields::Unnamed(fields)) = struct_item.as_ref().map(|item| &item.fields)
        && let Some(parameters) =
            tuple_struct_parameters(fields, path_params, known_schemas, struct_definitions)
    {
        return parameters;
    }

    if let [name] = path_params {
        return vec![single_segment_parameter(
            name,
            inner_ty,
            known_schemas,
            struct_definitions,
        )];
    }
    path_params
        .iter()
        .map(|name| path_parameter(name, string_path_schema()))
        .into_list()
}

/// `Path<Ids>` with `struct Ids(u32, Uuid)`: axum fills a tuple struct
/// positionally, like a tuple (only the positions serde reads count, and a
/// longer struct is aligned from the end). `None` for a syntactic newtype,
/// which serde reads as its field: one read position next to skipped ones is
/// still a one-element `deserialize_tuple_struct`.
fn tuple_struct_parameters(
    fields: &syn::FieldsUnnamed,
    path_params: &[String],
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    let read: Vec<&syn::Field> = fields
        .unnamed
        .iter()
        .filter(|field| {
            let flags = extract_serde_skip_flags(&field.attrs);
            !(flags.skip || flags.skip_deserializing)
        })
        .into_list();
    if fields.unnamed.len() < 2 || read.is_empty() {
        return None;
    }
    let offset = read.len().saturating_sub(path_params.len());
    let parameters = path_params.iter().enumerate().map(|(idx, name)| {
        let field = read.get(offset + idx);
        let schema = field.map_or_else(string_path_schema, |field| {
            typed_field_schema(field, known_schemas, struct_definitions)
        });
        Parameter {
            description: field.and_then(|field| extract_doc_comment(&field.attrs)),
            ..path_parameter(name, schema)
        }
    });
    Some(parameters.into_list())
}

/// The type a path segment is read as. serde hands a path segment to an
/// `Option<T>` as `Some` (`visit_some`), never as `null`, so the `Option`
/// wrapper is dropped: the segment stays a required `T`.
fn segment_type(ty: &Type) -> &Type {
    unwrap_option(ty)
}

/// The schema of one path segment of type `ty`, for the positions that read a
/// type (tuple elements, collection elements, a bare `Path<T>`).
fn segment_schema(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> SchemaRef {
    unknown_segment_as_string(parse_type_to_schema_ref(
        segment_type(ty),
        known_schemas,
        struct_definitions,
    ))
}

/// A segment whose type has no known shape documents `{}` (any value), which
/// a path segment never is: it becomes the string placeholder. An explicit
/// `#[schema(any)]` is the caller's to keep (see [`typed_field_schema`]).
fn unknown_segment_as_string(schema: SchemaRef) -> SchemaRef {
    if is_any_value_schema(&schema) {
        string_path_schema()
    } else {
        schema
    }
}

/// The schema of a path struct field as serde reads it, with the
/// `#[schema(..)]` / `#[garde(..)]` rules a validated path enforces.
fn typed_field_schema(
    field: &syn::Field,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> SchemaRef {
    let mut constraints = extract_schema_constraints(&field.attrs);
    // A path segment is never `null` (see [`segment_type`]), also when the
    // field's type or its `#[schema(value_type = ..)]` is an `Option`.
    let mut field = field.clone();
    field.ty = segment_type(&field.ty).clone();
    if let Some(value_type) = constraints.value_type.as_mut() {
        value_type.0 = segment_type(&value_type.0).clone();
    }
    let schema = field_schema_ref(
        &field,
        &constraints,
        SerdeSide::Deserialize,
        known_schemas,
        struct_definitions,
    );
    // `#[schema(any)]` decides the field's schema, so its `{}` stays.
    let mut schema = if constraints.any_decides() {
        schema
    } else {
        unknown_segment_as_string(schema)
    };
    apply_field_rules(&mut schema, &field, &constraints);
    schema
}

/// The field serde fills from the path segment `name`: one read under that
/// deserialize-side name or `#[serde(alias)]`, searched through the structs
/// of `#[serde(flatten)]` fields too (then flagged `true`); never a skipped
/// field.
fn find_path_field(
    struct_item: &syn::ItemStruct,
    name: &str,
    struct_definitions: &HashMap<&str, &str>,
    depth: usize,
) -> Option<(syn::Field, bool)> {
    let rename_all = input_rename_all(&struct_item.attrs);
    let mut flattened = Vec::new();
    // serde matches the own named fields first: the flattened structs only see
    // a segment none of them reads, so they are searched after the loop.
    for field in &struct_item.fields {
        let keys = SerdeKeys::of(&field.attrs);
        if keys.skip.skip || keys.skip.skip_deserializing {
            continue;
        }
        if keys.flatten {
            flattened.push(field);
            continue;
        }
        if serde_field_name(field, rename_all.as_deref()) == name
            || keys.aliases.iter().any(|alias| alias == name)
        {
            return Some((field.clone(), false));
        }
    }
    flattened.into_iter().find_map(|field| {
        let constraints = extract_schema_constraints(&field.attrs);
        let (member, _) = flattened_member(field, constraints.value_type.as_ref());
        let inner = named_struct_fields(member, struct_definitions)
            .filter(|_| depth < MAX_CONVERSION_DEPTH)?;
        find_path_field(&inner, name, struct_definitions, depth + 1).map(|(found, _)| (found, true))
    })
}

/// An inline `{type: string, ..}` schema (a string field, `Uuid`, ...).
pub(in crate::parser) fn is_string_schema(schema: &SchemaRef) -> bool {
    matches!(schema, SchemaRef::Inline(schema) if schema.schema_type == Some(vespera_core::schema::SchemaType::String))
}

/// `{}`: the unconstrained schema an unknown type falls back to (any value).
/// A path segment is never any value, so callers keep the string placeholder.
pub(in crate::parser) fn is_any_value_schema(schema: &SchemaRef) -> bool {
    matches!(schema, SchemaRef::Inline(inline) if json::to_string(&**inline).is_ok_and(|json| json == "{}"))
}

/// The per-segment type of a `Path<Map<K, V>>` (`V`), `Path<Seq<(K, V)>>`
/// (`V`) or `Path<Seq<T>>` (`T`).
fn path_collection_element(ty: &Type) -> Option<&Type> {
    let ty = strip_type_groups(ty);
    let segment = last_path_segment(ty)?;
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let mut types = args.args.iter().filter_map(|arg| match arg {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    });
    if utils_is_map_type(ty) {
        types.nth(1)
    } else if ["Vec", "VecDeque", "HashSet", "BTreeSet"]
        .iter()
        .any(|name| segment.ident.unraw() == name)
    {
        // A sequence of `(key, value)` pairs (`Path<Vec<(String, V)>>`) gets
        // one pair per segment: the segment itself is the `V`.
        types.next().map(|element| match element {
            Type::Tuple(pair) if pair.elems.len() == 2 => &pair.elems[1],
            other => other,
        })
    } else {
        None
    }
}

pub(super) fn parse_path_extractor(
    ty: &Type,
    path_params: &[String],
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident.unraw() != "Path" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    let Some(syn::GenericArgument::Type(inner_ty)) = args.args.first() else {
        return None;
    };
    let parameters =
        path_extractor_parameters(inner_ty, path_params, known_schemas, struct_definitions);
    (!parameters.is_empty()).then_some(parameters)
}

/// The parameter of a `Path<T>` with one path segment. An unknown `T` (e.g. a
/// type of another crate) has no known shape: the string placeholder is kept,
/// as the bare-argument form does.
fn single_segment_parameter(
    name: &str,
    inner_ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Parameter {
    path_parameter(
        name,
        segment_schema(inner_ty, known_schemas, struct_definitions),
    )
}

pub(super) fn parse_bare_path_parameter(
    param_name: &str,
    ty: &Type,
    path_param_set: &HashSet<&str>,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Vec<Parameter>> {
    if !path_param_set.contains(param_name) {
        return None;
    }
    let ty = segment_type(ty);
    let schema = parse_type_to_schema_ref(ty, known_schemas, struct_definitions);
    // A type that does not describe one segment says nothing about it: a
    // custom extractor such as `org: OrgCtx` or `session: Session` (a struct
    // the segment is not) keeps the `{type: string}` placeholder.
    if !is_segment_schema(&schema, ty, known_schemas, struct_definitions, 0) {
        return None;
    }
    Some(vec![path_parameter(param_name, schema)])
}

/// Whether the schema of a bare path argument of type `ty` describes one path
/// segment: an inline scalar, or a `$ref` to a unit-variant enum (a string on
/// the wire). An inline `{}`, object or array, and a `$ref` to a struct or any
/// other definition, is not a segment's value.
fn is_segment_schema(
    schema: &SchemaRef,
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    depth: usize,
) -> bool {
    match schema {
        SchemaRef::Ref(_) => {
            is_unit_enum(ty, struct_definitions)
                || is_segment_newtype(ty, known_schemas, struct_definitions, depth)
        }
        SchemaRef::Inline(inline) => {
            !is_any_value_schema(schema)
                && matches!(
                    inline.schema_type,
                    Some(
                        SchemaType::String
                            | SchemaType::Number
                            | SchemaType::Integer
                            | SchemaType::Boolean
                    )
                )
        }
    }
}

/// Whether `ty` is a struct serde reads as its segment's value: a newtype
/// (`struct UserId(u64);`) or a container `transparent` / `from` / `try_from`
/// conversion whose source is a segment type (see [`is_segment_schema`]).
/// `Path<UserId>` documents the same `$ref`, so a bare argument keeps it.
fn is_segment_newtype(
    ty: &Type,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
    depth: usize,
) -> bool {
    struct_definition(ty, struct_definitions).is_some_and(|struct_item| {
        deserialized_instead(&struct_item)
            .or_else(|| newtype_source(&struct_item))
            .is_some_and(|source| {
                let source = unwrap_option(&source);
                let schema = parse_type_to_schema_ref(source, known_schemas, struct_definitions);
                depth < MAX_CONVERSION_DEPTH
                    && is_segment_schema(
                        &schema,
                        source,
                        known_schemas,
                        struct_definitions,
                        depth + 1,
                    )
            })
    })
}

/// Whether `ty` names a declared enum whose variants are all unit variants.
/// The declared item is the one `ty`'s path resolves to (`b::Status` is not
/// `a::Status`, even when both are registered under the bare ident).
fn is_unit_enum(ty: &Type, struct_definitions: &HashMap<&str, &str>) -> bool {
    let Type::Path(type_path) = strip_type_groups(ty) else {
        return false;
    };
    definition_key(&type_path.path, |key| struct_definitions.contains_key(key))
        .and_then(|key| struct_definitions.get(key.as_str()).copied())
        .and_then(|source| syn::parse_str::<syn::Item>(source).ok())
        .is_some_and(|item| {
            matches!(item, syn::Item::Enum(item)
                if !item.variants.is_empty()
                    && item.variants.iter().all(|variant| matches!(variant.fields, syn::Fields::Unit)))
        })
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use vespera_core::route::ParameterLocation;

    use super::parse_path_extractor;
    use crate::parser::parameters::parse_function_parameter;

    /// Lifetime / const arguments are skipped when picking the element type.
    #[rstest::rstest]
    #[case::map_with_lifetime("HashMap<'a, String, u64>", Some("u64"))]
    #[case::vec_with_lifetime("Vec<'a, u32>", Some("u32"))]
    #[case::map_without_value("HashMap<'a, String>", None)]
    #[case::plain("u64", None)]
    #[case::other_generic("Option<u64>", None)]
    fn collection_element_skips_non_type_arguments(
        #[case] ty: &str,
        #[case] expected: Option<&str>,
    ) {
        let ty: syn::Type = syn::parse_str(ty).unwrap();
        let element = super::path_collection_element(&ty).map(|t| quote::quote!(#t).to_string());
        assert_eq!(element.as_deref(), expected);
    }

    #[test]
    fn path_param_by_name_match() {
        let func: syn::ItemFn = syn::parse_str("fn test(user_id: i32) {}").unwrap();
        let path_params = vec!["user_id".to_string()];
        let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();

        for arg in &func.sig.inputs {
            let result = parse_function_parameter(
                arg,
                &path_params,
                &path_param_set,
                &HashSet::new(),
                &HashMap::new(),
            );
            assert!(result.is_some(), "Expected path parameter by name match");
            let params = result.unwrap();
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].r#in, ParameterLocation::Path);
            assert_eq!(params[0].name, "user_id");
        }
    }

    #[test]
    fn tuple_extractor_shorter_than_path_falls_back_to_string() {
        let ty: syn::Type = syn::parse_quote!((u32,));
        let names = vec!["id".to_string(), "rest".to_string()];
        let params =
            super::path_extractor_parameters(&ty, &names, &HashSet::new(), &HashMap::new());
        let types: Vec<_> = params
            .iter()
            .map(|p| match &p.schema {
                Some(vespera_core::schema::SchemaRef::Inline(s)) => {
                    (p.name.as_str(), s.schema_type)
                }
                other => panic!("unexpected schema {other:?}"),
            })
            .collect();
        assert_eq!(
            types,
            vec![
                ("id", Some(vespera_core::schema::SchemaType::Integer)),
                ("rest", Some(vespera_core::schema::SchemaType::String)),
            ]
        );
    }

    /// `[T; N]` is read through serde's tuple path, but every element has the
    /// same type, so each route segment is a `T` (R97-PARSER0-L1: it was
    /// documented as one array-valued parameter).
    #[rstest::rstest]
    #[case::single_segment_array("[u32; 1]", &["id"], &[("id", "integer")])]
    #[case::two_segment_array("[u32; 2]", &["a", "b"], &[("a", "integer"), ("b", "integer")])]
    #[case::array_of_strings("[String; 1]", &["slug"], &[("slug", "string")])]
    fn array_extractor_types_each_segment_by_its_element(
        #[case] ty: &str,
        #[case] names: &[&str],
        #[case] expected: &[(&str, &str)],
    ) {
        let ty: syn::Type = syn::parse_str(ty).unwrap();
        let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        let params =
            super::path_extractor_parameters(&ty, &names, &HashSet::new(), &HashMap::new());
        let rendered: Vec<(String, String)> = params
            .iter()
            .map(|p| match &p.schema {
                Some(vespera_core::schema::SchemaRef::Inline(s)) => (
                    p.name.clone(),
                    serde_json::to_value(s.schema_type)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string(),
                ),
                other => panic!("unexpected schema {other:?}"),
            })
            .collect();
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(name, kind)| ((*name).to_string(), (*kind).to_string()))
            .collect();
        assert_eq!(rendered, expected);
    }

    /// `Path<T>` with an unknown `T` (another crate's type) keeps the string
    /// placeholder, like the bare-argument form does: `{}` accepts any value.
    #[test]
    fn single_segment_unknown_type_keeps_string_placeholder() {
        let ty: syn::Type = syn::parse_quote!(Path<OrgId>);
        let names = vec!["org".to_string()];
        let params = parse_path_extractor(&ty, &names, &HashSet::new(), &HashMap::new())
            .expect("Path<T> documents its segment");
        let [param] = params.as_slice() else {
            panic!("one segment, one parameter: {params:?}");
        };
        assert!(
            matches!(&param.schema, Some(vespera_core::schema::SchemaRef::Inline(s))
                if s.schema_type == Some(vespera_core::schema::SchemaType::String)),
            "unknown segment type must be a string, got {:?}",
            param.schema
        );
    }

    /// A segment whose type has no known shape (another crate's `OrgId`) is the
    /// string placeholder in every position that reads a type, like a bare
    /// `Path<OrgId>`: `{}` accepts any value, a path segment never does. An
    /// explicit `#[schema(any)]` on a struct field still documents `{}`.
    #[test]
    fn unknown_segment_types_fall_back_to_string() {
        let defs = HashMap::from([
            (
                "Ids",
                "pub struct Ids { pub org: OrgId, #[schema(any)] pub raw: OrgId }",
            ),
            ("Pair", "pub struct Pair(OrgId, u32);"),
        ]);
        let documented = |ty: syn::Type, names: &[&str]| {
            let names: Vec<String> = names.iter().map(ToString::to_string).collect();
            super::path_extractor_parameters(&ty, &names, &HashSet::new(), &defs)
                .into_iter()
                .map(|p| match p.schema {
                    Some(vespera_core::schema::SchemaRef::Inline(s)) => (p.name, s.schema_type),
                    other => panic!("unexpected schema {other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let string = Some(vespera_core::schema::SchemaType::String);
        let integer = Some(vespera_core::schema::SchemaType::Integer);
        assert_eq!(
            documented(syn::parse_quote!((OrgId, u32)), &["org", "id"]),
            vec![("org".to_string(), string), ("id".to_string(), integer)]
        );
        assert_eq!(
            documented(syn::parse_quote!(Vec<OrgId>), &["a", "b"]),
            vec![("a".to_string(), string), ("b".to_string(), string)]
        );
        assert_eq!(
            documented(syn::parse_quote!(Ids), &["org", "raw"]),
            vec![("org".to_string(), string), ("raw".to_string(), None)]
        );
        assert_eq!(
            documented(syn::parse_quote!(Pair), &["a", "b"]),
            vec![("a".to_string(), string), ("b".to_string(), integer)]
        );
    }

    #[test]
    fn path_extractor_rejects_missing_or_non_type_generic() {
        let bare: syn::Type = syn::parse_quote!(Path);
        assert!(parse_path_extractor(&bare, &[], &HashSet::new(), &HashMap::new()).is_none());
        let lifetime: syn::Type = syn::parse_quote!(Path<'static>);
        assert!(parse_path_extractor(&lifetime, &[], &HashSet::new(), &HashMap::new()).is_none());
    }

    /// `#[schema(..)]` / `#[garde(..)]` rules on a `Path<Struct>` field are
    /// documented on the path parameter's schema.
    #[test]
    fn path_struct_parameters_document_validation_rules() {
        let ty: syn::Type = syn::parse_quote!(Ids);
        let definitions: HashMap<&str, &str> = std::iter::once((
            "Ids",
            r#"pub struct Ids { #[garde(prefix("u-"))] pub user: String, #[schema(minimum = 1)] pub post: u64 }"#,
        ))
        .collect();
        let names = vec!["user".to_string(), "post".to_string()];
        let params = super::path_extractor_parameters(&ty, &names, &HashSet::new(), &definitions);
        insta::assert_snapshot!(
            "path_struct_parameters_validation_rules",
            serde_json::to_string_pretty(&params).unwrap()
        );
    }

    /// serde reads a path segment through `visit_some` (never `null`): an
    /// `Option` segment is a required, non-nullable parameter of its inner
    /// type, in a struct field (also `value_type`), a tuple element, a
    /// collection element and a bare argument.
    #[test]
    fn option_path_segments_are_not_nullable() {
        let defs = HashMap::from([(
            "Ids",
            "pub struct Ids { pub id: Option<u64>, #[schema(value_type = Option<u32>)] pub org: String }",
        )]);
        let names = vec!["id".to_string(), "org".to_string()];
        let ty: syn::Type = syn::parse_quote!(Ids);
        let mut documented = super::path_extractor_parameters(&ty, &names, &HashSet::new(), &defs);
        let tuple: syn::Type = syn::parse_quote!((Option<u64>, Option<u32>));
        documented.extend(super::path_extractor_parameters(
            &tuple,
            &names,
            &HashSet::new(),
            &HashMap::new(),
        ));
        let collection: syn::Type = syn::parse_quote!(Vec<Option<u32>>);
        documented.extend(super::path_extractor_parameters(
            &collection,
            &names,
            &HashSet::new(),
            &HashMap::new(),
        ));
        let bare: syn::Type = syn::parse_quote!(Option<u64>);
        let path_param_set: HashSet<&str> = ["id"].into_iter().collect();
        documented.extend(
            super::parse_bare_path_parameter(
                "id",
                &bare,
                &path_param_set,
                &HashSet::new(),
                &HashMap::new(),
            )
            .unwrap_or_default(),
        );
        assert_eq!(documented.len(), 7);
        for param in &documented {
            assert_eq!(param.required, Some(true), "{}", param.name);
            let json = serde_json::to_string(&param.schema).unwrap();
            assert!(!json.contains("null"), "{}: {json}", param.name);
            assert!(json.contains("\"integer\""), "{}: {json}", param.name);
        }
    }

    #[test]
    fn path_struct_fields_honour_value_type_and_custom_deserializers() {
        let ty: syn::Type = syn::parse_quote!(Key);
        let defs = HashMap::from([(
            "Key",
            r#"pub struct Key {
                #[serde(deserialize_with = "slug")]
                #[schema(value_type = String)]
                pub org: OrgSlug,
                #[serde(with = "hex")]
                pub id: Vec<u8>,
            }"#,
        )]);
        let names = vec!["org".to_string(), "id".to_string()];
        let params = super::path_extractor_parameters(&ty, &names, &HashSet::new(), &defs);
        let schemas: Vec<String> = params
            .iter()
            .map(|p| serde_json::to_string(&p.schema).unwrap())
            .collect();
        insta::assert_snapshot!("path_wire_override_fields", schemas.join("\n"));
    }

    /// Only a path type can name a declared enum: a tuple is never one.
    #[test]
    fn unit_enum_check_needs_a_path_type() {
        let defs = HashMap::from([("Status", "pub enum Status { A, B }")]);
        assert!(!super::is_unit_enum(&syn::parse_quote!((u8, u8)), &defs));
        assert!(super::is_unit_enum(&syn::parse_quote!(Status), &defs));
    }
}
