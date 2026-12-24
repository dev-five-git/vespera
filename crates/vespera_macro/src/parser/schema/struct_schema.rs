//! Struct to JSON Schema conversion for `OpenAPI` generation.
//!
//! This module handles the conversion of Rust structs (as parsed by syn)
//! into OpenAPI-compatible JSON Schema definitions.

use std::{
    borrow::Borrow,
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
};
use syn::ext::IdentExt;

use syn::Fields;
use vespera_core::schema::{Schema, SchemaRef, SchemaType};

use super::{
    garde_rules::{apply_garde_rules, extract_garde_rules},
    schema_attrs::{SchemaConstraints, SchemaValueType, extract_schema_constraints},
    serde_attrs::{
        FieldCodec, SerdeKeys, SerdeSide, derives_serialize, extract_default, extract_doc_comment,
        extract_field_codec, extract_schema_ref_override, extract_serde_skip_flags, rename_field,
        strip_raw_prefix_owned,
    },
    type_schema::{documented_ident, parse_type_to_schema_ref},
    wire_override::{codec_field_schema_ref, current_container_override},
};
use crate::parser::type_groups::strip_type_groups;
use crate::schema_macro::type_utils::{first_generic_type_arg, is_option_type, option_inner};

mod flatten;

use flatten::{FlatPart, flatten_part};
pub(super) use flatten::{
    flattened_member, flattened_unit_variants, forget_resolutions, peel, resolve_reference,
    resolve_type,
};

/// Parses a Rust struct into an `OpenAPI` Schema.
///
/// This function extracts:
/// - Field names and types as properties
/// - Required fields: every field serde always writes. An `Option` is written
///   as `null`, so it is required in the response view. In the request view
///   (`request_view::with_request_view`, the `{Name}Input` view) a
///   `#[serde(default)]` field, an `Option` field, or a field with
///   `skip_serializing_if` (response only) is optional
/// - Doc comments as descriptions
/// - Serde attributes (rename, `rename_all`, skip, default, alias, flatten)
///
/// Tuple structs follow serde's wire shape: a newtype `struct Id(u64)` is its
/// inner schema, a multi-field `struct Pair(A, B)` is a fixed-length array.
///
/// # Arguments
/// * `struct_item` - The parsed struct from syn
/// * `known_schemas` - Map of known schema names for reference resolution
/// * `struct_definitions` - Map of struct names to their source code (for generics)
pub fn parse_struct_to_schema(
    struct_item: &syn::ItemStruct,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    super::item_memo::with_item_memo(|| {
        struct_to_schema(struct_item, known_schemas, struct_definitions)
    })
}

/// [`parse_struct_to_schema`] inside its definition memo.
fn struct_to_schema(
    struct_item: &syn::ItemStruct,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    // `Self` in a field names this struct (see `self_type`).
    let struct_item = &*super::self_type::struct_with_self_named(struct_item);
    // The generic definition's own component: `Tree<T>` inside `Tree<T>`
    // refers back to `Tree` instead of materialising `Tree_T`.
    // The field paths resolve their aliases in this struct's module (R98-P4-L1).
    crate::schema_assertions::with_declaring_item(&struct_item.ident.to_string(), || {
        super::generic_instances::with_definition(
            &struct_item.ident,
            &struct_item.generics,
            &struct_item.attrs,
            &|path: &syn::Path| {
                super::type_schema::scoped_component(path, known_schemas, struct_definitions)
            },
            || parse_struct_body(struct_item, known_schemas, struct_definitions),
        )
    })
}

fn parse_struct_body(
    struct_item: &syn::ItemStruct,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    // Extract struct-level doc comment for schema description
    let struct_description = extract_doc_comment(&struct_item.attrs);

    if let Some((schema_name, nullable)) = extract_schema_ref_override(&struct_item.attrs) {
        return Schema {
            ref_path: Some(vespera_core::schema::Reference::schema(&schema_name).ref_path),
            nullable: nullable.then_some(true),
            description: struct_description,
            ..Default::default()
        };
    }

    // `#[schema(value_type = T)]`, or serde `into` (response view) /
    // `from` / `try_from` (request view): the wire shape is `T`'s.
    let side = super::request_view::current_side();
    let keys = SerdeKeys::of(&struct_item.attrs);
    let constraints = extract_schema_constraints(&struct_item.attrs);
    if let Some(ty) = current_container_override(&keys, &constraints) {
        let schema_ref = parse_type_to_schema_ref(ty, known_schemas, struct_definitions);
        return with_description(schema_ref, struct_description);
    }

    // Transparent wrappers (serde requires exactly one non-skipped field) and
    // newtype tuple structs (serde decides "newtype" by the DECLARED field
    // count) serialize as their inner value, so they use the inner schema.
    let inner_field = match &struct_item.fields {
        Fields::Named(fields_named) if keys.transparent => {
            single_emitted_field(fields_named.named.iter(), side)
        }
        Fields::Unnamed(fields_unnamed) if keys.transparent => {
            single_emitted_field(fields_unnamed.unnamed.iter(), side)
        }
        Fields::Unnamed(fields_unnamed) if fields_unnamed.unnamed.len() == 1 => {
            fields_unnamed.unnamed.first()
        }
        _ => None,
    };
    if let Some(field) = inner_field {
        let schema_ref = positional_field_schema(field, side, known_schemas, struct_definitions);
        return with_description(schema_ref, struct_description);
    }

    match &struct_item.fields {
        Fields::Named(fields_named) => {
            let request = super::request_view::in_request_view();
            let serializes = derives_serialize(&struct_item.attrs);
            // The response view of an owner that derives `Serialize` documents
            // serde's own `rename_all`: a `try_from_multipart` rule names the
            // form fields and never reaches serde's output.
            let rename_all = if serializes && !request {
                keys.serde_rename_all(side)
            } else {
                keys.rename_all(side)
            };
            let container_default = request && keys.default.is_some();
            let mut fields = collect_named_fields(
                fields_named,
                rename_all,
                container_default,
                serializes,
                known_schemas,
                struct_definitions,
            );
            // `#[serde(tag = "t")]` on a struct: serde's Serialize writes
            // `"t": <serialize name>` before the fields (also through the map
            // path a `flatten` struct uses), so the response view requires
            // it. serde's Deserialize ignores the tag entirely: an absent tag
            // is accepted and a present one is just an unknown key (rejected
            // under `deny_unknown_fields`), so the request view (`{Name}Input`,
            // see `request_view::struct_differs`) leaves it out.
            if !request && let Some(tag) = &keys.tag {
                let rust_name = struct_item.ident.unraw().to_string();
                let serde_name = keys
                    .field_rename(SerdeSide::Serialize, false)
                    .unwrap_or(&rust_name);
                insert_tag_key(&mut fields, tag.clone(), serde_name);
            }

            // `deny_unknown_fields` (or a strict Multipart derive) → closed
            // object (see `into_object_schema` for how it combines with `flatten`).
            fields.into_object_schema(
                struct_description,
                keys.deny_unknown_fields
                    || crate::multipart_impl::rejects_unknown_parts(&struct_item.attrs),
            )
        }
        // `struct Pair(A, B)` → `[A, B]` (positions skipped on the current
        // side are not serialized / read, so they are not array items).
        Fields::Unnamed(fields_unnamed) => Schema {
            description: struct_description,
            ..tuple_fields_schema(
                fields_unnamed,
                keys.default.is_some(),
                known_schemas,
                struct_definitions,
            )
        },
        // `struct Marker;` → serde writes (and reads) a unit struct as `null`.
        Fields::Unit => Schema {
            description: struct_description,
            ..Schema::new(SchemaType::Null)
        },
    }
}

/// Fixed-length array of a tuple struct / tuple variant on the side of the
/// view being built: a position skipped on that side
/// (`#[serde(skip)]`, `skip_serializing` in the response view,
/// `skip_deserializing` in the request view) is neither written nor read,
/// and each position honours its `#[schema(value_type)]` / `#[schema(any)]` /
/// serde `with` family (see [`field_schema_ref`]). serde reads a missing
/// trailing position from its `#[serde(default)]` (or the container's, for
/// a tuple struct — `container_default`; serde_derive
/// `expr_is_missing_seq`), so the request view only requires the positions
/// up to the last one without a default.
pub(super) fn tuple_fields_schema(
    fields: &syn::FieldsUnnamed,
    container_default: bool,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Schema {
    let side = super::request_view::current_side();
    // serde_derive leaves out a position whose `skip_serializing_if`
    // predicate holds (and counts it out of the tuple length), so every
    // later element moves one slot to the left. (One read of a field's serde
    // attributes for everything below.)
    let emitted: Vec<(&syn::Field, SerdeKeys)> = fields
        .unnamed
        .iter()
        .map(|field| (field, SerdeKeys::of(&field.attrs)))
        .filter(|(_, keys)| !keys.skip.skipped_on(side))
        .collect();
    let omittable: Vec<bool> = emitted
        .iter()
        .map(|(_, keys)| side == SerdeSide::Serialize && keys.skip.skip_serializing_if)
        .collect();
    let len = emitted.len();
    let min_items = match side {
        SerdeSide::Serialize => omittable.iter().filter(|omittable| !**omittable).count(),
        SerdeSide::Deserialize if container_default => 0,
        SerdeSide::Deserialize => emitted
            .iter()
            .rposition(|(_, keys)| keys.default.is_none())
            .map_or(0, |last| last + 1),
    };
    let schemas: Vec<SchemaRef> = emitted
        .into_iter()
        .map(|(field, keys)| {
            let constraints = extract_schema_constraints(&field.attrs);
            // The response view of an `Option` serde skips when `None` only
            // ever writes its `Some` value (see `collect_named_fields`).
            let some_only = (side == SerdeSide::Serialize && keys.skips_none)
                .then(|| some_value(field, &constraints))
                .flatten();
            let (documented, constraints) = some_only
                .as_ref()
                .map_or((field, &constraints), |(field, constraints)| {
                    (&**field, constraints)
                });
            let schema_ref = positional_schema_with(
                documented,
                keys.codec,
                constraints,
                side,
                known_schemas,
                struct_definitions,
            );
            annotate_field(schema_ref, field, false)
        })
        .collect();
    // Slot `k` holds field `j >= k` when `j - k` omittable positions precede
    // `j`: one schema per possible field (`anyOf` when several can land there).
    // With nothing omittable slot `k` holds field `k` alone.
    let prefix_items = if omittable.contains(&true) {
        omittable_prefix_items(&schemas, &omittable)
    } else {
        schemas
    };
    Schema {
        prefix_items: Some(prefix_items),
        min_items: Some(min_items),
        max_items: Some(len),
        ..Schema::new(SchemaType::Array)
    }
}

/// The `prefixItems` of a tuple whose `omittable` positions may be left out
/// (see [`tuple_fields_schema`]).
fn omittable_prefix_items(schemas: &[SchemaRef], omittable: &[bool]) -> Vec<SchemaRef> {
    let len = schemas.len();
    (0..len)
        .map(|slot| {
            let mut candidates = (slot..len)
                .filter(|&field| {
                    field - slot
                        <= omittable[..field]
                            .iter()
                            .filter(|omittable| **omittable)
                            .count()
                })
                .map(|field| schemas[field].clone())
                .collect::<Vec<_>>();
            if candidates.len() == 1 {
                candidates.remove(0)
            } else {
                SchemaRef::Inline(Box::new(Schema {
                    any_of: Some(candidates),
                    ..Schema::default()
                }))
            }
        })
        .collect()
}

/// serde's transparent field on `side` (serde_derive `check_transparent` /
/// `allow_transparent`): the ONLY field that is not `PhantomData` and is not
/// skipped on that side (`skip` / `skip_serializing` when writing;
/// `skip` / `skip_deserializing` / a field `default` when reading).
pub fn single_emitted_field<'a>(
    fields: impl Iterator<Item = &'a syn::Field>,
    side: SerdeSide,
) -> Option<&'a syn::Field> {
    let mut emitted = fields.filter(|field| {
        if is_phantom_data(&field.ty) {
            return false;
        }
        let flags = extract_serde_skip_flags(&field.attrs);
        !flags.skip
            && match side {
                SerdeSide::Serialize => !flags.skip_serializing,
                SerdeSide::Deserialize => {
                    !flags.skip_deserializing && extract_default(&field.attrs).is_none()
                }
            }
    });
    let first = emitted.next()?;
    emitted.next().is_none().then_some(first)
}

/// The response view's `#[serde(tag)]` key, documented in `fields`.
///
/// A field already named like the tag keeps its own schema and its single
/// `required` entry (serde writes the key twice, so the field's value is the
/// one a reader keeps). A flattened member that carries the key itself (its own
/// `kind`) replaces the placeholder the same way: serde writes the flattened
/// value after the tag, and a reader keeps it. An OPTIONAL member (a flattened
/// `Option`, or one skipped when it serializes nothing) may be absent, leaving
/// the tag alone: the placeholder stays, and the member's own schema joins it
/// (`anyOf`) for the `Some` case. An OPAQUE member (a flattened enum, or a type
/// whose keys are unknown) may write the key itself, so the key is left
/// unconstrained rather than documented as the placeholder alone. That holds
/// beside a known required member that also carries the key: a reader keeps
/// the last value written, which is the known member's `u8` or the opaque
/// member's own value, so the key's union is unconstrained (`{}`, which
/// subsumes the known member's schema; the merge keeps this entry first).
fn insert_tag_key(fields: &mut NamedFields, tag: String, serde_name: &str) {
    let placeholder = || {
        SchemaRef::Inline(Box::new(Schema {
            r#enum: Some(vec![serde_json::Value::String(serde_name.to_string())]),
            ..Schema::string()
        }))
    };
    // An opaque member's keys are unknown, so it may write the tag key itself
    // (after the tag, which a reader then keeps): the key is left unconstrained
    // and the placeholder is not documented as its only value.
    let opaque = fields
        .flattened
        .iter()
        .any(|part| matches!(part, FlatPart::Opaque { .. }));
    match (
        opaque,
        flattened_key_schema(&fields.flattened, &tag, false),
        flattened_key_schema(&fields.flattened, &tag, true),
    ) {
        (true, _, _) => {
            fields
                .properties
                .entry(tag.clone())
                .or_insert_with(|| SchemaRef::Inline(Box::default()));
        }
        (false, Some(_), _) => {}
        (false, None, Some(member)) => {
            fields.properties.entry(tag.clone()).or_insert_with(|| {
                SchemaRef::Inline(Box::new(Schema {
                    any_of: Some(vec![placeholder(), member]),
                    ..Schema::default()
                }))
            });
        }
        (false, None, None) => {
            fields
                .properties
                .entry(tag.clone())
                .or_insert_with(placeholder);
        }
    }
    if !fields.required.contains(&tag) {
        fields.required.insert(0, tag);
    }
}

/// The schema of `key` in the first flattened member with known keys whose
/// optionality is `optional` (see [`insert_tag_key`]).
fn flattened_key_schema(flattened: &[FlatPart], key: &str, optional: bool) -> Option<SchemaRef> {
    flattened.iter().find_map(|part| match part {
        FlatPart::Known {
            parts,
            optional: member_optional,
            ..
        } if *member_optional == optional => parts.properties.get(key).cloned(),
        _ => None,
    })
}

/// `PhantomData<..>` by its last path segment (serde's own test).
fn is_phantom_data(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Group(group) => is_phantom_data(&group.elem),
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident.unraw() == "PhantomData"),
        _ => false,
    }
}

/// Turn a `SchemaRef` into a `Schema`, attaching `description` (a `$ref` is
/// wrapped in `allOf` so the description can sit beside it). An inline
/// schema's own description wins.
pub(super) fn with_description(schema_ref: SchemaRef, description: Option<String>) -> Schema {
    match schema_ref {
        SchemaRef::Inline(mut schema) => {
            if schema.description.is_none() {
                schema.description = description;
            }
            *schema
        }
        SchemaRef::Ref(reference) => Schema {
            description,
            all_of: Some(vec![SchemaRef::Ref(reference)]),
            ..Default::default()
        },
    }
}

/// Properties collected from a set of named fields — shared by structs and
/// enum struct-variants so both honour the same field attributes.
#[derive(Default)]
pub(super) struct NamedFields {
    pub properties: BTreeMap<String, SchemaRef>,
    pub required: Vec<String>,
    /// `#[serde(flatten)]` members (see [`flatten`]).
    flattened: Vec<FlatPart>,
    /// Request view: fields that also accept `#[serde(alias)]` names, with
    /// whether the field is required — exactly one (required) or at most one
    /// (optional) name of each group may be present.
    alias_groups: Vec<(Vec<String>, bool)>,
}

impl NamedFields {
    /// Object schema for these fields, `#[serde(flatten)]` members merged in
    /// (see [`flatten::assemble`]); `deny_unknown_fields` closes it.
    pub(super) fn into_object_schema(
        self,
        description: Option<String>,
        deny_unknown_fields: bool,
    ) -> Schema {
        let constraints = self
            .alias_groups
            .into_iter()
            .map(|(names, required)| {
                if !required {
                    return at_most_one(&names);
                }
                SchemaRef::Inline(Box::new(Schema {
                    one_of: Some(
                        names
                            .into_iter()
                            .map(|name| {
                                SchemaRef::Inline(Box::new(Schema {
                                    required: Some(vec![name]),
                                    ..Schema::default()
                                }))
                            })
                            .collect(),
                    ),
                    ..Schema::default()
                }))
            })
            .collect();
        flatten::assemble(
            flatten::ObjectParts {
                properties: self.properties,
                required: self.required,
                constraints,
                ..flatten::ObjectParts::default()
            },
            self.flattened,
            description,
            deny_unknown_fields,
        )
    }
}

/// `{not: {anyOf: [{required: [a, b]}, ..]}}` over every pair of `names`:
/// serde rejects a second name of the same field (`duplicate_field`), even
/// when the field may be absent.
fn at_most_one(names: &[String]) -> SchemaRef {
    let mut pairs = Vec::new();
    for (index, first) in names.iter().enumerate() {
        for second in &names[index + 1..] {
            pairs.push(SchemaRef::Inline(Box::new(Schema {
                required: Some(vec![first.clone(), second.clone()]),
                ..Schema::default()
            })));
        }
    }
    let both = if pairs.len() == 1 {
        pairs.remove(0)
    } else {
        SchemaRef::Inline(Box::new(Schema {
            any_of: Some(pairs),
            ..Schema::default()
        }))
    };
    SchemaRef::Inline(Box::new(Schema {
        not: Some(both),
        ..Schema::default()
    }))
}

/// Walk named fields applying every field-level attribute vespera understands:
/// `#[serde(skip)]` (and `skip_serializing` + `skip_deserializing`),
/// `#[serde(flatten)]`, `#[serde(rename)]` / `rename_all` / `alias`, doc
/// comments, `#[schema(...)]` constraints (incl. `any`), and `required`
/// inference (`skip_serializing_if` fields are not required in the response
/// view; `Option<T>` and `default` fields in the request view). A field one
/// side never touches is absent from that view (`skip_serializing` from the
/// response view, `skip_deserializing` from the request view).
pub(super) fn collect_named_fields(
    fields_named: &syn::FieldsNamed,
    rename_all: Option<&str>,
    container_default: bool,
    owner_serializes: bool,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> NamedFields {
    let mut out = NamedFields {
        required: Vec::with_capacity(fields_named.named.len()),
        ..NamedFields::default()
    };
    // Request view (see `request_view`): fields serde never reads are
    // dropped, keys use the deserialize name, `#[serde(default)]` (field or
    // container) makes a field optional, and aliases are accepted keys.
    let request = super::request_view::in_request_view();
    // Field-level rename takes precedence over rename_all.
    let side = if request {
        SerdeSide::Deserialize
    } else {
        SerdeSide::Serialize
    };
    for field in &fields_named.named {
        let mut keys = SerdeKeys::of(&field.attrs);
        let skip_flags = keys.skip;
        if skip_flags.skipped_on(side) {
            continue;
        }

        if keys.flatten {
            // Response view: a `skip_serializing_if` member may be left out
            // of the output entirely, so its keys are never required.
            let omittable = !request && skip_flags.skip_serializing_if;
            out.flattened.push(flatten_part(
                field,
                keys.codec,
                side,
                omittable,
                known_schemas,
                struct_definitions,
            ));
            continue;
        }

        let field_name = keys.field_rename(side, owner_serializes).map_or_else(
            || {
                let rust_name = field.ident.as_ref().map_or_else(
                    || "unknown".to_string(),
                    |i| strip_raw_prefix_owned(i.to_string()),
                );
                rename_field(&rust_name, rename_all)
            },
            ToString::to_string,
        );

        // `#[schema(any)]` / `#[schema(value_type = T)]` / serde `with`
        // replace the Rust type's schema (see `wire_override`).
        let constraints = extract_schema_constraints(&field.attrs);
        // Response view of an `Option` serde skips when `None`: only a
        // `Some` is ever written, so its value is documented (no `null`).
        let some_only = (!request && keys.skips_none)
            .then(|| some_value(field, &constraints))
            .flatten();
        let (field, constraints) = some_only
            .as_ref()
            .map_or((field, &constraints), |(field, constraints)| {
                (&**field, constraints)
            });
        let mut schema_ref = codec_field_schema_ref(
            field,
            keys.codec,
            constraints,
            side,
            known_schemas,
            struct_definitions,
        );

        // Doc comment → description; Rust `#[deprecated]` → `deprecated`;
        // `skip_deserializing` (output only) → `readOnly` in the response
        // view. A `$ref` is wrapped in `allOf` so the annotations can sit
        // beside it; explicit `#[schema(read_only, ..)]` constraints applied
        // below still win.
        let read_only = !request && skip_flags.skip_deserializing;
        schema_ref = annotate_field(schema_ref, field, read_only);

        apply_field_rules(&mut schema_ref, field, constraints);

        // Required in the response view unless a `skip_serializing_if`
        // predicate may leave the key out: serde always writes the rest, an
        // `Option` as `null` (its schema is nullable). In the request view a
        // field is optional with `#[serde(default)]` (field or container),
        // since serde fills a missing defaulted field in (the Multipart
        // derive's `#[form_data(default)]` likewise), and an `Option`, which
        // serde fills with `None` — unless a custom `deserialize_with` reads
        // it, which makes it mandatory.
        let optional = if request {
            container_default
                || keys.default.is_some()
                || crate::multipart_impl::has_form_data_default(&field.attrs)
        } else {
            skip_flags.skip_serializing_if
        };
        let absent_is_none = request
            && !keys.codec.deserialize
            && reads_missing_as_none(&field.ty, &|path: &syn::Path| {
                documented_ident(path, known_schemas)
            });

        // `#[serde(alias = "..")]`: serde's Deserialize also accepts each
        // alias as the key (a second key for the same field is a "duplicate
        // field" error), so in the request view every alias is a property
        // with the field's schema, and a required field needs exactly one of
        // its names.
        // serde_derive keeps a field's accepted names in a set: an alias equal
        // to the wire name, or repeated, is that one name.
        let mut aliases = if request {
            std::mem::take(&mut keys.aliases)
        } else {
            Vec::new()
        };
        if !aliases.is_empty() {
            let mut seen = HashSet::from([field_name.clone()]);
            aliases.retain(|alias| seen.insert(alias.clone()));
        }
        for alias in &aliases {
            out.properties
                .entry(alias.clone())
                .or_insert_with(|| schema_ref.clone());
        }
        let required = !absent_is_none && !optional;
        if aliases.is_empty() {
            if required {
                out.required.push(field_name.clone());
            }
        } else {
            let mut names = vec![field_name.clone()];
            names.extend(aliases);
            out.alias_groups.push((names, required));
        }

        out.properties.insert(field_name, schema_ref);
    }
    out
}

/// Whether serde reads a missing `ty` (an absent key of a field, the absent
/// content of a newtype variant) as `None`. serde's `missing_field` hands the
/// type a deserializer that answers an `Option` with `None` and any other type
/// with the "missing field" error, and the std wrappers hand it on, so an
/// `Option` counts behind them at any depth (`Box<Mutex<Option<T>>>`).
/// `local` tells whether a path names a documented type: a user's own
/// `Cell<T>` is read as the struct it is.
///
/// Syntactic: only a written `Option<..>` (or a path ending in it) counts. A
/// type alias of `Option` (`type Nick = Option<String>`) is not resolved, so
/// its field stays listed as required although serde accepts it missing (a
/// documented limit, not a spec-accuracy promise). A `$t:ty` fragment or `(T)`
/// is the same `Option`, so it is looked through first.
pub(super) fn reads_missing_as_none(ty: &syn::Type, local: &dyn Fn(&syn::Path) -> bool) -> bool {
    let ty = strip_type_groups(ty);
    if is_option_type(ty) {
        return true;
    }
    let syn::Type::Path(syn::TypePath { path, .. }) = ty else {
        return false;
    };
    path.segments.last().is_some_and(|segment| {
        first_generic_type_arg(segment).is_some_and(|inner| reads_missing_as_none(inner, local))
            && matches!(
                segment.ident.unraw().to_string().as_str(),
                "Box" | "Arc" | "Rc" | "Cow" | "Cell" | "RefCell" | "Mutex" | "RwLock"
            )
            && !local(path)
    })
}

/// `field` documented as the `T` of its `Option<T>` (or of a
/// `#[schema(value_type = Option<T>)]`), or `None` when it is no `Option`.
fn some_value<'a>(
    field: &'a syn::Field,
    constraints: &SchemaConstraints,
) -> Option<(std::borrow::Cow<'a, syn::Field>, SchemaConstraints)> {
    match &constraints.value_type {
        // The field itself is unchanged: only its documented type is.
        Some(value_type) => Some((
            std::borrow::Cow::Borrowed(field),
            SchemaConstraints {
                value_type: Some(SchemaValueType(
                    option_inner(strip_type_groups(&value_type.0))?.clone(),
                )),
                ..constraints.clone()
            },
        )),
        None => Some((
            std::borrow::Cow::Owned(syn::Field {
                ty: option_inner(strip_type_groups(&field.ty))?.clone(),
                ..field.clone()
            }),
            constraints.clone(),
        )),
    }
}

/// A field's doc comment → `description`, Rust `#[deprecated]` →
/// `deprecated`, plus `readOnly` when set. A `$ref` is wrapped in `allOf`
/// so the annotations can sit beside it.
fn annotate_field(schema_ref: SchemaRef, field: &syn::Field, read_only: bool) -> SchemaRef {
    let doc = extract_doc_comment(&field.attrs);
    let deprecated = field
        .attrs
        .iter()
        .any(|attr| attr.path().is_ident("deprecated"));
    if !(doc.is_some() || deprecated || read_only) {
        return schema_ref;
    }
    let mut schema = match schema_ref {
        SchemaRef::Inline(schema) => schema,
        SchemaRef::Ref(reference) => Box::new(Schema {
            all_of: Some(vec![SchemaRef::Ref(reference)]),
            ..Default::default()
        }),
    };
    if doc.is_some() {
        schema.description = doc;
    }
    schema.deprecated = deprecated.then_some(true).or(schema.deprecated);
    schema.read_only = read_only.then_some(true).or(schema.read_only);
    SchemaRef::Inline(schema)
}

/// The schema of a positional field (a tuple-struct position, a newtype
/// struct / variant payload, a transparent struct's field) on `side`: its
/// wire type (see [`field_schema_ref`]) with its `#[garde(..)]` rules and
/// `#[schema(..)]` constraints applied, like a named field's.
pub(super) fn positional_field_schema(
    field: &syn::Field,
    side: SerdeSide,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> SchemaRef {
    let constraints = extract_schema_constraints(&field.attrs);
    let codec = extract_field_codec(&field.attrs);
    positional_schema_with(
        field,
        codec,
        &constraints,
        side,
        known_schemas,
        struct_definitions,
    )
}

/// [`positional_field_schema`] with the field's `codec` and `constraints` given
/// (a response view may document the `Some` value of a skipped `Option`).
fn positional_schema_with(
    field: &syn::Field,
    codec: FieldCodec,
    constraints: &SchemaConstraints,
    side: SerdeSide,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> SchemaRef {
    let mut schema_ref = codec_field_schema_ref(
        field,
        codec,
        constraints,
        side,
        known_schemas,
        struct_definitions,
    );
    if !constraints.any_decides() {
        apply_garde_rules(
            &mut schema_ref,
            &field.ty,
            &extract_garde_rules(&field.attrs),
            constraints,
        );
    }
    // Only keywords land on the schema (`value_type` / `any` / `dive` are
    // already reflected): a bare payload `$ref` stays a `$ref`.
    // `apply_constraints` writes keywords only, so the constraints apply as
    // they are; they are copied (without the three) only to tell whether a
    // keyword is left when one of the three is set.
    let overrides =
        constraints.dive.is_some() || constraints.any.is_some() || constraints.value_type.is_some();
    let has_keywords = if overrides {
        !SchemaConstraints {
            dive: None,
            any: None,
            value_type: None,
            ..constraints.clone()
        }
        .is_empty()
    } else {
        !constraints.is_empty()
    };
    if has_keywords {
        apply_constraints_to_schema_ref(&mut schema_ref, constraints);
    }
    schema_ref
}

/// Document a field's validation rules on its schema: the `#[garde(...)]`
/// rules a `garde::Validate` derive enforces (see [`super::garde_rules`]),
/// then the field-level `#[schema(min_length=..., pattern=..., ...)]`
/// constraints `c` (explicit — they win). Shared by object properties and
/// query / path struct parameters.
pub fn apply_field_rules(schema_ref: &mut SchemaRef, field: &syn::Field, c: &SchemaConstraints) {
    if !c.any_decides() {
        apply_garde_rules(schema_ref, &field.ty, &extract_garde_rules(&field.attrs), c);
    }
    if !c.is_empty() {
        apply_constraints_to_schema_ref(schema_ref, c);
    }
}

/// Merge field-level `#[schema(...)]` constraints into the field's
/// `SchemaRef`.  For `Inline` variants the constraints are written
/// directly onto the inner `Schema`; for `Ref` variants we promote to an
/// `allOf` wrapper so the constraints can sit alongside `$ref`.
fn apply_constraints_to_schema_ref(schema_ref: &mut SchemaRef, c: &SchemaConstraints) {
    match schema_ref {
        SchemaRef::Inline(schema) => apply_constraints(schema, c),
        SchemaRef::Ref(_) => {
            // mem::replace lets us move the Ref out without leaving an
            // invalid value behind; the placeholder is overwritten
            // before the function returns.
            let taken = std::mem::replace(
                schema_ref,
                SchemaRef::Inline(Box::new(Schema::object_empty())),
            );
            if let SchemaRef::Ref(reference) = taken {
                let mut wrapper = Schema {
                    all_of: Some(vec![SchemaRef::Ref(reference)]),
                    ..Default::default()
                };
                apply_constraints(&mut wrapper, c);
                *schema_ref = SchemaRef::Inline(Box::new(wrapper));
            }
        }
    }
}

/// Apply each set constraint to the corresponding `Schema` field.
fn apply_constraints(schema: &mut Schema, c: &SchemaConstraints) {
    if let Some(v) = c.min_length {
        schema.min_length = Some(v);
    }
    if let Some(v) = c.max_length {
        schema.max_length = Some(v);
    }
    if let Some(ref v) = c.pattern {
        schema.pattern = Some(v.clone());
    }
    if let Some(v) = c.minimum {
        schema.minimum = Some(v);
    }
    if let Some(v) = c.maximum {
        schema.maximum = Some(v);
    }
    // A bare flag makes the bound already documented (a garde `range`, the
    // type's own `minimum: 0`) exclusive.
    if c.exclusive_minimum == Some(true) {
        schema.exclusive_minimum = schema.minimum;
    }
    if c.exclusive_maximum == Some(true) {
        schema.exclusive_maximum = schema.maximum;
    }
    if let Some(v) = c.multiple_of {
        schema.multiple_of = Some(v);
    }
    if let Some(v) = c.min_items {
        schema.min_items = Some(v);
    }
    if let Some(v) = c.max_items {
        schema.max_items = Some(v);
    }
    if let Some(v) = c.unique_items {
        schema.unique_items = Some(v);
    }
    if let Some(ref v) = c.format {
        schema.format = Some(v.clone());
    }
    if let Some(ref v) = c.example {
        schema.example = Some(v.clone());
    }
    if let Some(v) = c.read_only {
        schema.read_only = Some(v);
    }
    if let Some(v) = c.write_only {
        schema.write_only = Some(v);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_wire_override;

#[cfg(test)]
mod tests_wire_names;

#[cfg(test)]
mod tests_serde_fidelity;

#[cfg(test)]
mod tests_transparent;

#[cfg(test)]
mod tests_ref_escape;

#[cfg(test)]
mod tests_self;

#[cfg(test)]
mod tests_option_output;
