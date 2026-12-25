use crate::gather::Gather as _;
use std::collections::{HashMap, HashSet};
use syn::ext::IdentExt;

use quote::ToTokens;
use syn::Type;
use vespera_core::{
    route::{Parameter, ParameterLocation, ParameterStyle},
    schema::{Schema, SchemaRef, SchemaType},
};

use super::shared::{
    convert_to_inline_schema, deserialized_instead, deserialized_source, input_rename_all,
    is_defined_struct, is_read_from_a_string, named_struct_fields, nested_struct_definition,
    newtype_source, serde_field_name, struct_definition_keyed,
};
use crate::{
    parser::{
        response::Shadows,
        schema::{
            SerdeKeys, SerdeSide, apply_field_rules, extract_default, extract_doc_comment,
            flattened_member, may_be_missing, parse_struct_to_schema, parse_type_to_schema_ref,
            peel, refuses_none,
            schema_attrs::{SchemaConstraints, extract_schema_constraints},
            some_value,
            wire_override::{field_documented_type, field_schema_ref},
        },
        type_groups::strip_type_groups,
    },
    schema_macro::type_utils::{is_option_type, option_inner},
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
    enum_parameter(
        param_name.to_string(),
        inner_ty,
        !(outer_optional || optional_query),
        known_schemas,
        struct_definitions,
    )
    .map(|parameter| vec![parameter])
}

/// The one parameter of a known `ty` that is not a struct, an enum: which keys
/// it reads depends on the variant, and with the default `style: form, explode:
/// true` the properties of an object are keys of the query string.
fn enum_parameter(
    name: String,
    ty: &Type,
    required: bool,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Option<Parameter> {
    let ty = &deserialized_source(ty, struct_definitions);
    // One of the crate's own, also when it is called `Value` or `Date`: a
    // scalar, a sequence or a map documents nothing.
    let shadows = Shadows {
        known_schemas,
        struct_definitions,
    };
    if !shadows.names_user_type(ty) || is_defined_struct(ty, struct_definitions) {
        return None;
    }
    Some(Parameter {
        name,
        r#in: ParameterLocation::Query,
        required: Some(required),
        schema: Some(parse_type_to_schema_ref(
            ty,
            known_schemas,
            struct_definitions,
        )),
        ..Default::default()
    })
}

/// One `in: query` parameter per deserialized field of a `Query<Struct>`.
///
/// Mirrors serde's input-side view of the struct: `#[serde(skip)]` /
/// `skip_deserializing` fields are never read from the query string, and
/// `#[serde(flatten)]` fields of a known struct contribute that struct's
/// fields (all optional when the flattened field is an `Option`), a flattened
/// enum is one parameter ([`enum_parameter`]) named after its field, and a map
/// has no fixed names and is left out.
/// A key may be left out when serde fills it: a `default`, or a type it reads
/// as an `Option` ([`may_be_missing`], the rule of a struct's `required`).
/// (serde buffers flattened values as strings, so with `serde_urlencoded`
/// only flattened fields read from a string deserialize from a query string:
/// any other one is documented as a plain string, without the `style` /
/// `explode` of an array.)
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
        Reached::default(),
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

/// How serde comes to the struct being walked.
#[derive(Clone, Copy, Default)]
struct Reached {
    /// Below a flattened `Option`: every key may be left out.
    optional: bool,
    /// Below a `#[serde(flatten)]`, which hands the values over as strings.
    flattened: bool,
}

fn collect_query_struct_parameters(
    ty: &Type,
    reached: Reached,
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
    let ty = peel(ty);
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
            reached,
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
    let own = Reached {
        optional: reached.optional || extract_default(&struct_item.attrs).is_some(),
        ..reached
    };
    let read: Vec<(&syn::Field, SerdeKeys)> = struct_item
        .fields
        .iter()
        .map(|field| (field, SerdeKeys::of(&field.attrs)))
        .filter(|(_, keys)| !(keys.skip.skip || keys.skip.skip_deserializing))
        .into_list();
    let own_names = own_wire_names(&read, rename_all.as_deref());

    for (field, keys) in &read {
        let constraints = extract_schema_constraints(&field.attrs);
        if keys.flatten {
            // serde sees the keys through the pointers around the member.
            let (member, optional) = flattened_member(field, constraints.value_type.as_ref());
            let member_reached = Reached {
                optional: reached.optional || optional && !refuses_none(field),
                flattened: true,
            };
            let mut flattened = Vec::new();
            collect_query_struct_parameters(
                member,
                member_reached,
                known_schemas,
                struct_definitions,
                visiting,
                &mut flattened,
                budget,
            );
            if flattened.is_empty() {
                flattened.extend(enum_parameter(
                    serde_field_name(field, rename_all.as_deref()),
                    member,
                    !member_reached.optional,
                    known_schemas,
                    struct_definitions,
                ));
            }
            parameters.extend(
                flattened
                    .into_iter()
                    .filter(|parameter| !own_names.contains(&parameter.name)),
            );
            continue;
        }
        parameters.push(own_parameter(
            serde_field_name(field, rename_all.as_deref()),
            (field, keys),
            &constraints,
            own,
            known_schemas,
            struct_definitions,
        ));
    }
    visiting.pop();
}

/// The parameter `name` a field that is not flattened is, in a struct serde
/// came to as `reached` says.
fn own_parameter(
    name: String,
    (field, keys): (&syn::Field, &SerdeKeys),
    constraints: &SchemaConstraints,
    reached: Reached,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> Parameter {
    // #[serde(default)] fields are optional in request inputs even
    // when the Rust type is non-Option (B4: request optional). serde fills
    // an absent key with `None` only when it reads the field itself: a
    // custom `deserialize_with` / `with` makes the key mandatory
    // (`missing_field`) unless the field has a `default`.
    let optional =
        reached.optional || may_be_missing(field, keys, known_schemas, struct_definitions);
    // What garde asks for is never `null`, and the value of its `Option` alone.
    let refuses_none = refuses_none(field);
    let some = refuses_none
        .then(|| some_value(field, constraints))
        .flatten();
    let (documented, documented_constraints) = some
        .as_ref()
        .map_or((field, constraints), |(field, constraints)| {
            (&**field, constraints)
        });
    let mut field_schema = field_schema_ref(
        documented,
        documented_constraints,
        SerdeSide::Deserialize,
        known_schemas,
        struct_definitions,
    );
    inline_nested_definition(
        &mut field_schema,
        documented,
        documented_constraints,
        known_schemas,
        struct_definitions,
    );
    // `#[schema(..)]` / `#[garde(..)]` rules a `Validated<Query<T>>` enforces.
    apply_field_rules(&mut field_schema, field, constraints);

    let schema = if reached.flattened
        && !is_read_from_a_string(
            &field_schema,
            documented,
            documented_constraints,
            known_schemas,
            struct_definitions,
        ) {
        SchemaRef::Inline(Box::new(Schema::string()))
    } else {
        // A `$t:ty` fragment or `(T)` field is the same type.
        let nullable = !refuses_none && is_option_type(strip_type_groups(&field.ty));
        convert_to_inline_schema(field_schema, nullable)
    };
    let is_array = matches!(
        &schema,
        SchemaRef::Inline(schema) if schema.schema_type == Some(SchemaType::Array)
    );
    Parameter {
        name,
        r#in: ParameterLocation::Query,
        // The field's doc comment documents the parameter.
        description: extract_doc_comment(&field.attrs),
        required: Some(!optional),
        schema: Some(schema),
        example: None,
        style: is_array.then_some(ParameterStyle::Form),
        explode: is_array.then_some(true),
        ..Default::default()
    }
}

/// Inlines the `$ref` of a nested struct field with the field type's own
/// definition: a `#[schema(name)]` may give an unrelated struct the component
/// name the `$ref` carries, so that name is not looked up.
fn inline_nested_definition(
    field_schema: &mut SchemaRef,
    field: &syn::Field,
    constraints: &SchemaConstraints,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) {
    if matches!(field_schema, SchemaRef::Ref(_))
        && let Some(nested_struct_item) =
            field_documented_type(field, constraints, SerdeSide::Deserialize)
                .and_then(|ty| nested_struct_definition(&ty, struct_definitions))
    {
        let nested_schema =
            parse_struct_to_schema(&nested_struct_item, known_schemas, struct_definitions);
        *field_schema = SchemaRef::Inline(Box::new(nested_schema));
    }
}

/// The wire names the own named fields among `read` have (aliases included), the
/// keys serde matches before it buffers the rest for the flattened fields: none
/// where no field is flattened.
fn own_wire_names(read: &[(&syn::Field, SerdeKeys)], rename_all: Option<&str>) -> HashSet<String> {
    let mut names = HashSet::new();
    if read.iter().any(|(_, keys)| keys.flatten) {
        for (field, keys) in read.iter().filter(|(_, keys)| !keys.flatten) {
            names.insert(serde_field_name(field, rename_all));
            names.extend(keys.aliases.iter().cloned());
        }
    }
    names
}

#[cfg(test)]
mod tests;
