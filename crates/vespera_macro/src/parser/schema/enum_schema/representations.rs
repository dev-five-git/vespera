use crate::gather::{Gather as _, entry};
use std::{
    borrow::Borrow,
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
};

use vespera_core::schema::{AdditionalProperties, Discriminator, Schema, SchemaRef, SchemaType};

use super::super::{
    embedded::{constrains_unlisted, open_embedded, unwrap_wrappers},
    garde_rules::refuses_none,
    request_view::in_request_view,
    schema_attrs::extract_schema_constraints,
    serde_attrs::extract_doc_comment,
    struct_schema::{
        absent_is_none, flattened_unit_variants, peel, resolve_reference, resolve_type,
        tuple_fields_schema, with_description, written_into_parent,
    },
    type_schema::generic_instances,
};
use super::{
    EnumRenames,
    unit::other_tag_schema,
    variant::{WireVariant, newtype_field_schema},
};
use crate::schema_macro::type_utils::option_inner;

/// `{type: string, enum: keys}` — the tag values of one variant.
pub(super) fn tag_value_schema(keys: Vec<String>) -> Schema {
    Schema {
        r#enum: Some(keys.into_iter().map(serde_json::Value::String).into_list()),
        ..Schema::string()
    }
}

/// Every name a non-`other` variant is identified by (aliases included in the
/// request view).
fn known_keys(variants: &[WireVariant<'_>], rename_all: Option<&str>) -> Vec<serde_json::Value> {
    variants
        .iter()
        .filter(|variant| !variant.is_other())
        .flat_map(|variant| variant.wire_names(rename_all))
        .map(serde_json::Value::String)
        .into_list()
}

/// Every variant of a tagged enum paired with its tag-value schema
/// (in declaration order). In the request view the `#[serde(other)]`
/// catch-all accepts any string that is NOT one of the other variants' tags
/// (`{type: string, not: {enum: [...]}}`), which keeps the `oneOf` branches
/// mutually exclusive; serde writes it under its own name, so the response
/// view lists just that.
fn tagged_variants<'a, 'v>(
    variants: &'a [WireVariant<'v>],
    rename_all: Option<&'a str>,
) -> impl Iterator<Item = (&'a WireVariant<'v>, SchemaRef)> {
    let request = in_request_view();
    variants.iter().map(move |variant| {
        let schema = if request && variant.is_other() {
            other_tag_schema(known_keys(variants, rename_all))
        } else {
            tag_value_schema(variant.wire_names(rename_all))
        };
        (variant, SchemaRef::Inline(Box::new(schema)))
    })
}

fn non_empty<T>(items: Vec<T>) -> Option<Vec<T>> {
    (!items.is_empty()).then_some(items)
}

/// Parse externally tagged enum: `{"VariantName": {...}}`
/// This is serde's default representation.
///
/// In the request view each `#[serde(alias)]` of a data variant is one more
/// `{"alias": <data>}` branch, and a `#[serde(other)]` variant accepts any
/// string that names no other variant.
pub(super) fn parse_externally_tagged_enum(
    variants: &[WireVariant<'_>],
    description: Option<String>,
    renames: EnumRenames<'_>,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    let mut one_of_schemas = Vec::with_capacity(variants.len());
    let request = in_request_view();

    for variant in variants {
        let variant_description = extract_doc_comment(&variant.variant.attrs);
        if request && variant.is_other() {
            let known = known_keys(variants, renames.variants);
            // Like any unit variant, also the map form `{"Unknown": null}`.
            let map_form = other_map_schema(&known);
            one_of_schemas.push(SchemaRef::Inline(Box::new(Schema {
                description: variant_description.clone(),
                ..other_tag_schema(known)
            })));
            one_of_schemas.push(SchemaRef::Inline(Box::new(Schema {
                description: variant_description,
                ..map_form
            })));
            continue;
        }
        let keys = variant.wire_names(renames.variants);

        if let Some(data_schema) = variant.data_schema(renames, known_schemas, struct_definitions) {
            // Tuple / struct variant: {"VariantName": <data>} — exactly
            // that one key: serde_json's `deserialize_enum` rejects anything
            // after the variant entry (see `without_single_key_bounds` for
            // the contexts that merge more keys next to it).
            let branch = |key: String, data: SchemaRef| {
                SchemaRef::Inline(Box::new(Schema {
                    description: variant_description.clone(),
                    properties: Some(entry(key.clone(), data)),
                    required: Some(vec![key]),
                    max_properties: Some(1),
                    ..Schema::object()
                }))
            };
            // The last key (most often the only one) takes the data schema.
            let mut keys = keys;
            if let Some(last) = keys.pop() {
                for key in keys {
                    one_of_schemas.push(branch(key, data_schema.clone()));
                }
                one_of_schemas.push(branch(last, data_schema));
            }
        } else {
            // Unit variant in mixed enum: string with const value
            one_of_schemas.push(SchemaRef::Inline(Box::new(Schema {
                description: variant_description.clone(),
                ..tag_value_schema(keys.clone())
            })));
            // serde_json also reads the map form `{"Name": null}`
            // (`VariantAccess::unit_variant` deserializes `()` from the
            // entry's value).
            if request {
                one_of_schemas.extend(keys.into_iter().map(|key| {
                    SchemaRef::Inline(Box::new(Schema {
                        description: variant_description.clone(),
                        properties: Some(entry(
                            key.clone(),
                            SchemaRef::Inline(Box::new(Schema::new(SchemaType::Null))),
                        )),
                        required: Some(vec![key]),
                        max_properties: Some(1),
                        ..Schema::object()
                    }))
                }));
            }
        }
    }

    Schema {
        schema_type: None,
        description,
        one_of: non_empty(one_of_schemas),
        ..Schema::new(SchemaType::Object)
    }
}

/// The map form of an externally tagged `#[serde(other)]` variant: one
/// entry with a `null` value whose key names none of the `known` variants
/// (`{"Hexagon": null}`): `propertyNames: {not: {enum: [known...]}}`.
fn other_map_schema(known: &[serde_json::Value]) -> Schema {
    Schema {
        additional_properties: Some(AdditionalProperties::Schema(SchemaRef::Inline(Box::new(
            Schema::new(SchemaType::Null),
        )))),
        min_properties: Some(1),
        max_properties: Some(1),
        property_names: (!known.is_empty()).then(|| {
            SchemaRef::Inline(Box::new(Schema {
                not: Some(SchemaRef::Inline(Box::new(Schema {
                    r#enum: Some(known.to_vec()),
                    ..Schema::default()
                }))),
                ..Schema::default()
            }))
        }),
        ..Schema::object()
    }
}

/// `schema` without the `maxProperties: 1` of its externally tagged data
/// branches (see [`parse_externally_tagged_enum`]), for a context where
/// serde reads the enum from a map holding other keys too — a `flatten`ed
/// enum (`FlatMapDeserializer` picks the variant key out of the buffered
/// map) or an internally tagged newtype payload (next to the tag). `None`
/// when there is no such branch.
pub(in crate::parser::schema) fn without_single_key_bounds(schema: &Schema) -> Option<Schema> {
    let branches = schema.one_of.as_ref()?;
    // Nothing is copied when no branch carries the bound.
    if !branches.iter().any(
        |branch| matches!(branch, SchemaRef::Inline(inline) if inline.max_properties == Some(1)),
    ) {
        return None;
    }
    let mut changed = false;
    let one_of = branches
        .iter()
        .map(|branch| match branch {
            SchemaRef::Inline(inline) if inline.max_properties == Some(1) => {
                changed = true;
                SchemaRef::Inline(Box::new(Schema {
                    max_properties: None,
                    ..(**inline).clone()
                }))
            }
            other => other.clone(),
        })
        .into_list();
    changed.then(|| Schema {
        one_of: Some(one_of),
        ..schema.clone()
    })
}

/// Whether `schema` is the map form of an externally tagged
/// `#[serde(other)]` variant (see [`other_map_schema`]).
fn is_other_map(schema: &Schema) -> bool {
    schema.properties.as_ref().is_none_or(BTreeMap::is_empty)
        && schema.min_properties == Some(1)
        && matches!(&schema.additional_properties, Some(AdditionalProperties::Schema(SchemaRef::Inline(value))) if value.schema_type == Some(SchemaType::Null))
}

/// `schema` without the map form of its `#[serde(other)]` variant, for a
/// `flatten`ed enum: `FlatMapDeserializer::deserialize_enum` only picks an
/// entry whose key names a declared variant, so an unknown key never reaches
/// the catch-all. `None` when there is no such branch.
pub(in crate::parser::schema) fn without_other_map(schema: &Schema) -> Option<Schema> {
    let branches = schema.one_of.as_ref()?;
    let kept: Vec<SchemaRef> = branches
        .iter()
        .filter(|branch| !matches!(branch, SchemaRef::Inline(inline) if is_other_map(inline)))
        .cloned()
        .into_list();
    (kept.len() != branches.len()).then(|| Schema {
        one_of: Some(kept),
        ..schema.clone()
    })
}

/// An externally tagged enum `payload` read as an internally tagged newtype
/// payload, next to the `tag` (`None` when `payload` is no such enum).
/// serde reads it from the map left once the tag is taken out
/// (`ContentDeserializer::deserialize_enum`), which must hold exactly ONE
/// entry: every keyed branch allows the tag plus that key
/// (`maxProperties: 2`), a unit variant is its key (`{tag, "A": null}`), and
/// the `#[serde(other)]` map form lists the tag as a property — its
/// `additionalProperties: {type: null}` would reject the tag's value
/// otherwise — also for an all-unit enum, whose request view only has the
/// string form of the catch-all.
fn tagged_enum_payload(payload: &Schema, tag: &Tag<'_>) -> Option<Schema> {
    let open = without_single_key_bounds(payload);
    let mut schema = single_entry_enum(open.as_ref().unwrap_or(payload)).or(open)?;
    let branches = schema.one_of.as_mut()?;
    for branch in branches.iter_mut() {
        // Every branch of an externally tagged enum is inline.
        if let SchemaRef::Inline(inline) = branch {
            if is_other_map(inline) {
                **inline = Schema {
                    max_properties: Some(2),
                    ..with_tag_property((**inline).clone(), tag)
                };
            } else if inline.schema_type == Some(SchemaType::Object) {
                inline.max_properties = Some(2);
            }
        }
    }
    Some(schema)
}

/// An externally tagged enum `schema` as serde reads it from a map holding
/// just its one entry (`ContentDeserializer::deserialize_enum`: an
/// internally tagged payload once the tag is taken out, or an enum nested
/// inside one): every unit variant is its key (`{"A": null}`, bounded to
/// that one key, see [`flattened_unit_variants`]), and a `#[serde(other)]`
/// catch-all — whose all-unit request view only has the string form — is
/// also read from its map form. `None` when nothing changes.
pub(in crate::parser::schema) fn single_entry_enum(schema: &Schema) -> Option<Schema> {
    let mut schema = flattened_unit_variants(schema)?;
    let branches = schema.one_of.as_mut()?;
    let known = branches
        .iter()
        .filter_map(inline_branch)
        .find_map(|branch| match &branch.not {
            Some(SchemaRef::Inline(not)) if branch.schema_type == Some(SchemaType::String) => {
                not.r#enum.clone()
            }
            _ => None,
        });
    if let Some(known) = known
        && !branches.iter().filter_map(inline_branch).any(is_other_map)
    {
        branches.push(SchemaRef::Inline(Box::new(other_map_schema(&known))));
    }
    Some(schema)
}

/// The schema of an inline branch.
fn inline_branch(branch: &SchemaRef) -> Option<&Schema> {
    if let SchemaRef::Inline(inline) = branch {
        Some(inline)
    } else {
        None
    }
}

/// Whether an internally tagged newtype payload object constrains unlisted
/// properties — closed (`#[serde(deny_unknown_fields)]`,
/// `additionalProperties: false`) or a map (`additionalProperties: <value>`)
/// — which would reject the tag inside an `allOf`, so the tag is merged into
/// it instead.
fn is_closed_payload(payload: &Schema) -> bool {
    matches!(
        payload.additional_properties,
        Some(AdditionalProperties::Bool(false) | AdditionalProperties::Schema(_))
    )
}

/// The tag of one variant of an internally tagged enum.
struct Tag<'a> {
    key: &'a str,
    /// The values that name the variant.
    value: &'a SchemaRef,
}

impl Tag<'_> {
    /// `{key: value}`, the key required.
    fn object(&self, description: Option<String>) -> Schema {
        Schema {
            description,
            properties: Some(entry(self.key.to_owned(), self.value.clone())),
            required: Some(vec![self.key.to_owned()]),
            ..Schema::object()
        }
    }

    /// The tag next to what `payload` describes.
    fn beside(&self, payload: SchemaRef, description: Option<String>) -> Schema {
        Schema {
            description,
            all_of: Some(vec![
                SchemaRef::Inline(Box::new(self.object(None))),
                payload,
            ]),
            ..Schema::default()
        }
    }
}

/// `object` with the required `tag` property (first in `required`, unless a
/// field of the object has its name).
fn with_tag_property(mut object: Schema, tag: &Tag<'_>) -> Schema {
    object
        .properties
        .get_or_insert_with(BTreeMap::new)
        .insert(tag.key.to_owned(), tag.value.clone());
    let required = object.required.get_or_insert_with(Vec::new);
    if !required.iter().any(|key| key == tag.key) {
        required.insert(0, tag.key.to_owned());
    }
    // The tag is one more property of the object (a map payload's
    // `length` bounds count its entries only).
    object.min_properties = object.min_properties.map(|min| min + 1);
    object.max_properties = object.max_properties.map(|max| max + 1);
    // So its name is one more of theirs, but where they are any except the
    // variants of an enum (`other_map_schema`).
    object.property_names = object.property_names.map(|names| match &names {
        SchemaRef::Inline(inline) if inline.not.is_some() => names,
        _ => SchemaRef::Inline(Box::new(Schema {
            any_of: Some(vec![
                SchemaRef::Inline(Box::new(tag_value_schema(vec![tag.key.to_owned()]))),
                names,
            ]),
            ..Schema::default()
        })),
    });
    object
}

/// The newtype variant of an internally tagged enum whose payload is
/// `declared`.
///
/// Its value must serialize as a map, so it is emitted as
/// `allOf: [{tag object}, <inner schema>]` — except over a closed or map
/// payload (`additionalProperties: false | <value>`), which would reject the
/// tag: the tag is merged into a copy of the payload object instead. A unit
/// payload (`()`, a unit struct) serializes as just the tag, and an
/// externally tagged enum payload keeps its variant key next to the tag (a
/// unit variant as `{"A": null}`). Non-object inner types are rejected at
/// `#[derive(Schema)]` time when the syntax tells (see
/// `validate_enum_for_schema`), else once every component is known
/// (`reject_internally_tagged_non_object_refs`).
fn tagged_newtype(
    declared: &syn::Field,
    tag: &Tag<'_>,
    description: Option<String>,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    // serde never writes an `Option` payload's `None` here
    // (`TaggedSerializer::serialize_none` errors) and reads the
    // tagged map as `Some`: the payload is the inner type's (also
    // behind a `Box` / `Arc` / ..., which serde sees through).
    let peeled = option_inner(peel(&declared.ty)).map(|inner| syn::Field {
        ty: inner.clone(),
        ..declared.clone()
    });
    let field = peeled.as_ref().unwrap_or(declared);
    // The `value_type`, when present, is what the payload is documented as.
    let value_type = extract_schema_constraints(&field.attrs).value_type;
    let documented = value_type.as_ref().map_or(&field.ty, |ty| &ty.0);
    let convert = || newtype_field_schema(field, known_schemas, struct_definitions);
    let inner = written_into_parent(documented, convert);
    let rewritten = |payload: Schema| {
        payload_beside_tag(
            payload,
            tag,
            description.clone(),
            known_schemas,
            struct_definitions,
        )
    };
    let rewritten = match &inner {
        SchemaRef::Inline(payload) => rewritten((**payload).clone()),
        // A `$ref` payload is resolved from its Rust type (a request-view
        // `$ref` names the `Input` component, so the `$ref` itself cannot be
        // looked up). A recursive generic instance has no definition of its
        // own, but its materialised component, or none yet: it is built once
        // more. What is not written out leaves nothing behind.
        SchemaRef::Ref(reference) => generic_instances::undone_unless_some(|| {
            resolve_type(documented, known_schemas, struct_definitions)
                .or_else(|| resolve_reference(reference, known_schemas, struct_definitions))
                .or_else(|| generic_instances::copy_of_open(convert))
                .and_then(rewritten)
        }),
    };
    rewritten.unwrap_or_else(|| tag.beside(inner, description))
}

/// The variant of `tag` with `payload` written out: `None` when the tag can
/// stand next to the payload as it is documented (`allOf`).
fn payload_beside_tag(
    payload: Schema,
    tag: &Tag<'_>,
    description: Option<String>,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<Schema> {
    // A newtype / transparent wrapper is read like the value it wraps.
    let payload = unwrap_wrappers(payload, known_schemas, struct_definitions);
    // An externally tagged enum payload is read from the map left
    // once the tag is taken out: its variant key sits next to the
    // tag, and serde writes a unit variant as that key
    // (`TaggedSerializer::serialize_unit_variant`: `{tag, "A": null}`).
    if let Some(open) = tagged_enum_payload(&payload, tag) {
        return Some(tag.beside(SchemaRef::Inline(Box::new(open)), description));
    }
    match payload.schema_type {
        // Newtype of `()` / a unit struct serializes as just
        // the tag, and serde reads the payload only from an
        // EMPTY remaining map
        // (`ContentDeserializer::deserialize_unit`).
        Some(SchemaType::Null) => Some(Schema {
            additional_properties: Some(AdditionalProperties::Bool(false)),
            ..tag.object(description)
        }),
        // A map-like (or referenced struct) inner value carries
        // the tag: a closed payload object as one of its own
        // properties.
        // An enum payload's closed / map branches (also
        // nested, through `$ref`s) list the tag the same way.
        None | Some(SchemaType::Object) => {
            let reopen = |object: &Schema| {
                constrains_unlisted(object).then(|| with_tag_property(object.clone(), tag))
            };
            let open = open_embedded(&payload, &reopen, known_schemas, struct_definitions)?;
            // A closed payload lists the tag itself: `open` is that copy, with
            // its nested branches reopened as well.
            Some(if is_closed_payload(&payload) {
                Schema {
                    description: description.or(open.description),
                    ..open
                }
            } else {
                tag.beside(SchemaRef::Inline(Box::new(open)), description)
            })
        }
        // A non-object payload (a `$ref` to a non-object
        // component, an inline `Uuid` string) cannot carry the
        // tag in serde: it is kept as `allOf: [{tag}, <payload>]`
        // and reported once every component is known (see
        // `validate_enum_for_schema`).
        Some(_) => None,
    }
}

/// Parse internally tagged enum: `{"tag": "VariantName", ...fields...}`
/// Uses `OpenAPI` discriminator for the tag field.
///
/// serde allows unit, struct and newtype variants (see [`tagged_newtype`])
/// here; multi-field tuple variants are a serde compile error.
pub(super) fn parse_internally_tagged_enum(
    variants: &[WireVariant<'_>],
    description: Option<String>,
    renames: EnumRenames<'_>,
    tag: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    let mut one_of_schemas = Vec::with_capacity(variants.len());
    let tag_string = tag.to_string();
    for (variant, tag_schema) in tagged_variants(variants, renames.variants) {
        let variant_description = extract_doc_comment(&variant.variant.attrs);
        let tag = Tag {
            key: tag,
            value: &tag_schema,
        };
        // A variant-level `with` hides the payload's shape (serde_derive
        // checks it before the style, so also on a unit variant).
        let variant_schema = match (variant.codec_schema(), &variant.variant.fields) {
            (Some(codec), _) => tag.beside(codec, variant_description),
            // Unit variant: {"tag": "VariantName"}
            (None, syn::Fields::Unit) => tag.object(variant_description),
            // A skipped newtype is a unit on this side: the tag alone.
            (None, syn::Fields::Unnamed(_)) if variant.unit_style => {
                tag.object(variant_description)
            }
            (None, syn::Fields::Named(fields_named)) => {
                // Struct variant: {"tag": "VariantName", field1: type1, ...}
                let mut fields = variant.struct_fields(
                    fields_named,
                    renames.fields,
                    known_schemas,
                    struct_definitions,
                );
                fields
                    .properties
                    .insert(tag_string.clone(), tag_schema.clone());
                fields.required.insert(0, tag_string.clone());
                fields.into_object_schema(variant_description, renames.deny_unknown_fields)
            }
            (None, syn::Fields::Unnamed(fields)) if fields.unnamed.len() == 1 => tagged_newtype(
                &fields.unnamed[0],
                &tag,
                variant_description,
                known_schemas,
                struct_definitions,
            ),
            // Multi-field tuple variants are a serde compile error here.
            (None, syn::Fields::Unnamed(_)) => continue,
        };

        one_of_schemas.push(SchemaRef::Inline(Box::new(variant_schema)));
    }

    // Only multi-field tuple variants (a serde compile error): nothing is
    // accepted, and a `discriminator` without `oneOf` is invalid.
    let Some(one_of) = non_empty(one_of_schemas) else {
        return Schema {
            description,
            not: Some(SchemaRef::Inline(Box::default())),
            ..Schema::default()
        };
    };
    Schema {
        schema_type: None,
        description,
        one_of: Some(one_of),
        discriminator: Some(Discriminator {
            property_name: tag_string,
            mapping: None, // Mapping not needed for inline schemas
        }),
        ..Default::default()
    }
}

/// Parse adjacently tagged enum: `{"tag": "VariantName", "content": {...}}`
/// Uses `OpenAPI` discriminator for the tag field.
pub(super) fn parse_adjacently_tagged_enum(
    variants: &[WireVariant<'_>],
    description: Option<String>,
    renames: EnumRenames<'_>,
    tag: &str,
    content: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    let mut one_of_schemas = Vec::with_capacity(variants.len());
    let tag_string = tag.to_string();
    let content_string = content.to_string();
    for (variant, tag_schema) in tagged_variants(variants, renames.variants) {
        let variant_description = extract_doc_comment(&variant.variant.attrs);
        let fields = &variant.variant.fields;

        let mut properties = BTreeMap::new();
        let mut required = vec![tag_string.clone()];
        properties.insert(tag_string.clone(), tag_schema);

        // Add the content field if variant has data
        if let Some(data_schema) = variant.data_schema(renames, known_schemas, struct_definitions) {
            properties.insert(content_string.clone(), data_schema);
            // serde reads a missing content key of a newtype variant
            // (without a variant `deserialize_with`) through
            // `missing_field`, which an `Option` payload answers with `None`
            // (a value `#[garde(required)]` refuses);
            // a UNIT variant (here: one with a `deserialize_with`) is read
            // without its codec when the content key is missing.
            let may_be_absent = in_request_view()
                && (matches!(fields, syn::Fields::Unit)
                    || (!variant.keys.codec.deserialize
                        && matches!(fields, syn::Fields::Unnamed(fields)
                        if fields.unnamed.len() == 1
                            && !refuses_none(&fields.unnamed[0])
                            && absent_is_none(
                                &fields.unnamed[0].ty,
                                known_schemas,
                                struct_definitions,
                            ))));
            if !may_be_absent {
                required.push(content_string.clone());
            }
        } else if variant.unit_style {
            // serde reads a unit variant's content key when present — even
            // in an open container it is the content, never an ignored key —
            // and accepts only `null` (`UntaggedUnitVisitor`), so it is
            // listed, optional (serde never writes it).
            properties.insert(
                content_string.clone(),
                SchemaRef::Inline(Box::new(Schema::new(SchemaType::Null))),
            );
        }

        // serde's adjacently tagged visitor under `deny_unknown_fields`
        // rejects every key but the tag and the content.
        let variant_schema = Schema {
            description: variant_description,
            properties: Some(properties),
            required: Some(required),
            additional_properties: renames
                .deny_unknown_fields
                .then_some(AdditionalProperties::Bool(false)),
            ..Schema::object()
        };

        one_of_schemas.push(SchemaRef::Inline(Box::new(variant_schema)));
    }

    Schema {
        schema_type: None,
        description,
        one_of: non_empty(one_of_schemas),
        discriminator: Some(Discriminator {
            property_name: tag_string,
            mapping: None,
        }),
        ..Default::default()
    }
}

/// Parse untagged enum: variant data only, no tag.
///
/// Uses `anyOf` (not `oneOf`): serde picks the FIRST variant that
/// deserializes, so overlapping variants (e.g. `Int(i64)` / `Float(f64)`, or
/// a struct variant whose fields are a subset of another) are legal — `oneOf`
/// would make such values fail validation for matching more than one branch.
pub(super) fn parse_untagged_enum(
    variants: &[WireVariant<'_>],
    description: Option<String>,
    renames: EnumRenames<'_>,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    let mut any_of_schemas = Vec::with_capacity(variants.len());

    for variant in variants {
        let variant_description = extract_doc_comment(&variant.variant.attrs);
        let variant_schema = match (variant.codec_schema(), &variant.variant.fields) {
            (Some(codec), _) => {
                let mut schema = with_description(codec, None);
                schema.description = variant_description.or(schema.description);
                schema
            }
            (None, syn::Fields::Unit) => {
                // Unit variant in untagged enum: null
                Schema {
                    description: variant_description,
                    schema_type: Some(SchemaType::Null),
                    ..Default::default()
                }
            }
            // A skipped newtype is a unit on this side: serde writes `null`.
            (None, syn::Fields::Unnamed(_)) if variant.unit_style => Schema {
                description: variant_description,
                schema_type: Some(SchemaType::Null),
                ..Default::default()
            },
            (None, syn::Fields::Unnamed(fields_unnamed)) if fields_unnamed.unnamed.len() == 1 => {
                // Single field tuple variant - just the inner type; a variant
                // doc comment overrides the inner schema's own description.
                let inner = newtype_field_schema(
                    &fields_unnamed.unnamed[0],
                    known_schemas,
                    struct_definitions,
                );
                // A bare `$ref` needs no `allOf` wrapper unless a variant doc
                // comment has to sit beside it.
                if variant_description.is_none() && matches!(inner, SchemaRef::Ref(_)) {
                    any_of_schemas.push(inner);
                    continue;
                }
                let mut schema = with_description(inner, None);
                schema.description = variant_description.or(schema.description);
                schema
            }
            (None, syn::Fields::Unnamed(fields_unnamed)) => Schema {
                description: variant_description,
                ..tuple_fields_schema(fields_unnamed, false, known_schemas, struct_definitions)
            },
            (None, syn::Fields::Named(fields_named)) => variant
                .struct_fields(
                    fields_named,
                    renames.fields,
                    known_schemas,
                    struct_definitions,
                )
                .into_object_schema(variant_description, renames.deny_unknown_fields),
        };

        any_of_schemas.push(SchemaRef::Inline(Box::new(variant_schema)));
    }

    Schema {
        schema_type: None,
        description,
        any_of: non_empty(any_of_schemas),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_closed;

#[cfg(test)]
mod tests_fidelity;
