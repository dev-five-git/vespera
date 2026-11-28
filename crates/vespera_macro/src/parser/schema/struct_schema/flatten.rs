//! `#[serde(flatten)]` members merged into the enclosing object.
//!
//! serde's derive (serde 1.0.229, `serde_derive::de::struct_`) buffers every
//! key the outer struct does not know itself, then deserializes each
//! flattened member from that buffer:
//!
//! - a flattened STRUCT without flatten fields of its own takes only the
//!   keys it knows (`FlatStructAccess`), so its own `deny_unknown_fields`
//!   never fires — its fields are simply more keys of the outer object;
//! - a flattened struct WITH a flatten field of its own (read through
//!   `deserialize_map`) and a flattened internally tagged / untagged enum
//!   (`deserialize_any`) read through `FlatMapAccess` and take nothing
//!   (see `request_view::FlatRead`): their keys stay in the buffer, so the
//!   outer `deny_unknown_fields` rejects them (in the request view their
//!   properties are `{not: {}}`, and such an opaque member does not open
//!   the object) and every flattened map reads them, also one declared
//!   after them;
//! - a flattened MAP reads every key still in the buffer
//!   (`FlatMapAccess`) WITHOUT taking it: it types the outer object's
//!   unlisted keys AND every key of a flattened member declared after it
//!   (that member takes its keys only later), so in the request view those
//!   members' properties must satisfy the map's value schema too. The one
//!   exception is an opaque member that keeps the object open (see the
//!   `allOf` paragraph below): the map's value schema is then not emitted at
//!   all, because JSON Schema `additionalProperties` cannot see the keys that
//!   member evaluates. The object stays open (nothing is rejected), but the
//!   value type of the unlisted keys is not documented;
//! - a flattened `Option<T>` is `None` whenever `T` fails, so it never makes
//!   a key required; in the request view its keys reject nothing, except
//!   when the outer `deny_unknown_fields` is set and `T` leaves its keys
//!   (its properties are then `{not: {}}`, see [`request_member`]);
//! - a flattened unit struct reads nothing;
//! - a flattened externally tagged enum takes the FIRST buffered key naming
//!   a variant (`FlatMapDeserializer::deserialize_enum`) and leaves any
//!   other variant key to the outer struct, so its request-view branches are
//!   an `anyOf` (several may match), never a `oneOf`. Under the outer
//!   `deny_unknown_fields` the request view lists the keys it takes (the
//!   variant keys, or the tag and content of an adjacently tagged enum; a
//!   struct flattening one lists its own) and its branches are a `oneOf`
//!   (exactly one may match, see `list_keys`);
//! - the OUTER `deny_unknown_fields` rejects any key no member consumed
//!   (a map borrows, never consumes, so with it the map stays empty);
//! - a flattened newtype (`deserialize_newtype_struct` passes the buffer
//!   on) or `#[serde(transparent)]` wrapper reads like the type it wraps.
//!
//! JSON Schema `additionalProperties` only sees the `properties` of its own
//! schema object, so composing members with `allOf` gets these semantics
//! wrong (an outer `{"id": 1}` would be checked against a flattened map's
//! value schema, and a `deny_unknown_fields` member would reject every outer
//! key). Members whose keys are known are therefore MERGED into one object,
//! except a plain struct member with no flattened map and no closed sibling,
//! which stays a `$ref` `allOf` member so its component is reused (see
//! `assemble`). A `deny_unknown_fields` container, or any member that is a
//! flattened map or a closed object, merges EVERY known member: the outer
//! closing applies to the whole object, which an `allOf` member cannot see.
//! Only members whose keys cannot be known (a flattened enum, an
//! unresolvable type) stay `allOf` members — and they keep the merged object
//! open, except in the request view of a `deny_unknown_fields` object when
//! the member leaves its keys (serde rejects them, so they do not open it;
//! see the bullets above). Keeping the object open also drops the flattened
//! map's value schema (see the map bullet). Such a member's resolved schema
//! is inlined with every object inside it reopened (see `embedded`: closed
//! branches, map variants, `$ref` branches): it never sees the outer keys, so
//! it must not reject them. A
//! newtype / transparent wrapper (`allOf: [$ref]`) and a recursive generic
//! instance (its materialised component) are merged like the struct or
//! flattened like the enum they name.

use std::{
    borrow::Borrow,
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
};

use vespera_core::schema::{AdditionalProperties, Schema, SchemaRef, SchemaType};

use super::{
    super::{
        embedded::{open_embedded, unwrap_wrappers, without_unlisted_bounds},
        enum_schema::{parse_enum_to_schema, without_other_map, without_single_key_bounds},
        request_view::{self, FlatRead},
        schema_attrs::{SchemaConstraints, extract_schema_constraints},
        serde_attrs::{
            SerdeEnumRepr, SerdeSide, extract_enum_repr, extract_flatten, extract_serde_skip_flags,
            extract_untagged,
        },
        type_schema::{generic_instances, parse_type_to_schema_ref},
        wire_override::codec_applies,
    },
    parse_struct_to_schema,
};
use crate::schema_macro::type_utils::option_inner;

thread_local! {
    /// Rust idents whose definitions are being resolved (cycle guard: a
    /// struct flattening itself through `Option<Box<Self>>`).
    static RESOLVING: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Keys and constraints of an object, ready to be merged.
#[derive(Default)]
pub(super) struct ObjectParts {
    pub properties: BTreeMap<String, SchemaRef>,
    pub required: Vec<String>,
    /// Value schema of the unlisted keys (a flattened map).
    pub additional: Option<SchemaRef>,
    /// `allOf` members constraining listed keys only (alias groups).
    pub constraints: Vec<SchemaRef>,
    /// Members whose keys are unknown (flattened enums, unresolved types).
    pub opaque: Vec<SchemaRef>,
    /// The source object was closed (`additionalProperties: false`), so its
    /// `$ref` cannot be composed with other keys.
    pub closed: bool,
}

/// One `#[serde(flatten)]` field. `leaves`: serde leaves its keys in the
/// outer buffer ([`leaves_keys`]).
pub(super) enum FlatPart {
    /// A member whose keys are known; `reference` is its `$ref`, if any.
    Known {
        reference: Option<SchemaRef>,
        parts: ObjectParts,
        optional: bool,
        leaves: bool,
        /// Keys a deny-closed request view lists (see `list_keys`).
        listed: Vec<(String, SchemaRef)>,
    },
    /// A member whose keys cannot be known.
    Opaque {
        schema: SchemaRef,
        leaves: bool,
        /// An externally tagged enum (see [`flat_enum`]).
        variant_keyed: bool,
        /// Keys a deny-closed request view lists (see `list_keys`): the
        /// variant keys, or the tag and content of an adjacently tagged enum.
        listed: Vec<(String, SchemaRef)>,
    },
}

/// Classify a `#[serde(flatten)]` field on `side`; an `omittable` member
/// (`skip_serializing(_if)` in the response view) is optional like a
/// flattened `Option`.
pub(super) fn flatten_part(
    field: &syn::Field,
    side: SerdeSide,
    omittable: bool,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> FlatPart {
    classify_member(
        field,
        side,
        omittable,
        known_schemas,
        struct_definitions,
        WRAPPER_DEPTH,
    )
}

/// [`flatten_part`] with `depth` bounding how many flattened members are
/// followed to list their keys (`nested_keys`).
fn classify_member(
    field: &syn::Field,
    side: SerdeSide,
    omittable: bool,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    depth: usize,
) -> FlatPart {
    let constraints = extract_schema_constraints(&field.attrs);
    // serde sees through `Box` / `Arc` / ... to a flattened `Option` too.
    let (ty, optional) = flattened_member(field, &constraints);
    let optional = optional || omittable;
    // `#[schema(value_type = T)]` documents a custom codec's wire shape,
    // exactly as on a field that is not flattened.
    let custom = constraints.any_decides()
        || (constraints.value_type.is_none() && codec_applies(&field.attrs, side));
    let leaves = !custom && leaves_keys(ty, struct_definitions, WRAPPER_DEPTH);
    let request = request_view::in_request_view();
    let takes = if custom || !request {
        None
    } else {
        flat_enum(ty, struct_definitions, WRAPPER_DEPTH)
    };
    let variant_keyed = matches!(takes, Some(FlatEnum::External));
    let schema = if custom {
        SchemaRef::Inline(Box::default())
    } else {
        parse_type_to_schema_ref(ty, known_schemas, struct_definitions)
    };
    let (resolved, reference) = match &schema {
        SchemaRef::Inline(inline) => (Some((**inline).clone()), None),
        // A recursive generic instance (`Tree<u8>`) has no definition of its
        // own, but its materialised component.
        SchemaRef::Ref(reference) => (
            resolve_type(ty, known_schemas, struct_definitions)
                .or_else(|| resolve_reference(reference, known_schemas, struct_definitions)),
            Some(schema.clone()),
        ),
    };
    if let Some(parts) = resolved
        .as_ref()
        .and_then(|schema| decompose(schema, known_schemas, struct_definitions))
    {
        let listed = if request {
            nested_keys(ty, side, known_schemas, struct_definitions, depth)
        } else {
            Vec::new()
        };
        return FlatPart::Known {
            // A unit struct (`null`) has no keys: its `$ref` would make an
            // `allOf` member nothing satisfies next to the object.
            reference: reference.filter(|_| {
                resolved
                    .as_ref()
                    .is_some_and(|schema| schema.schema_type != Some(SchemaType::Null))
            }),
            parts,
            optional,
            leaves,
            listed: lenient_keys(listed, optional),
        };
    }
    // A newtype / transparent wrapper around an enum is flattened like that
    // enum. An externally tagged enum's variant key sits among the other
    // keys and its unit variants are keys when flattened (`flattened_unit_
    // variants`). Its branches' combinator is chosen by `assemble`.
    let schema = resolved
        .map(|resolved| unwrap_wrappers(resolved, known_schemas, struct_definitions))
        .and_then(|resolved| {
            // Each step rewrites the result of the previous one, if any.
            let step = |done: Option<Schema>, rewrite: fn(&Schema) -> Option<Schema>| {
                rewrite(done.as_ref().unwrap_or(&resolved)).or(done)
            };
            let open = step(None, without_single_key_bounds);
            let flattened = step(open, flattened_unit_variants);
            // serde never hands an unknown key to a flattened `other`.
            let flattened = step(flattened, without_other_map);
            // A member that cannot be merged only sees the keys the outer
            // struct does not know: no object inside it (a closed struct, a
            // map, a nested enum's single-key branch) may reject them.
            open_embedded(
                flattened.as_ref().unwrap_or(&resolved),
                &without_unlisted_bounds,
                known_schemas,
                struct_definitions,
            )
            .or(flattened)
        })
        .map_or(schema, |flattened| SchemaRef::Inline(Box::new(flattened)));
    let listed = match takes {
        Some(FlatEnum::External) => variant_keys(&schema),
        Some(FlatEnum::Adjacent { tag, content }) => vec![
            (tag, SchemaRef::Inline(Box::default())),
            (content, SchemaRef::Inline(Box::default())),
        ],
        None => Vec::new(),
    };
    // serde turns any failure of an optional member into `None`.
    let schema = if optional { lenient(schema) } else { schema };
    FlatPart::Opaque {
        schema,
        leaves,
        variant_keyed,
        listed: lenient_keys(listed, optional),
    }
}

/// How many newtype / transparent wrappers [`leaves_keys`] looks through
/// (a bound for `struct S(Box<S>)`).
const WRAPPER_DEPTH: usize = 8;

/// Whether serde leaves the keys of a flattened `ty` in the outer buffer
/// (`request_view::FlatRead::Leaves`, seen through `depth` newtype /
/// transparent wrappers): its definition must be known.
fn leaves_keys(
    ty: &syn::Type,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    depth: usize,
) -> bool {
    let syn::Type::Path(type_path) = peel(ty) else {
        return false;
    };
    super::super::definition_key(&type_path.path, |key| struct_definitions.contains_key(key))
        .and_then(|key| struct_definitions.get(key.as_str()))
        .and_then(|definition| syn::parse_str::<syn::Item>(definition.as_ref()).ok())
        .is_some_and(|item| match request_view::flat_read(&item) {
            FlatRead::Takes => false,
            FlatRead::Leaves { .. } => true,
            FlatRead::Through(inner) => {
                depth > 0 && leaves_keys(inner, struct_definitions, depth - 1)
            }
        })
}

/// How serde takes the keys of a flattened enum (see [`flat_enum`]).
enum FlatEnum {
    /// One variant key (`{"A": ..}`): the first buffered key naming a variant.
    External,
    /// The tag and the content key of an adjacently tagged enum.
    Adjacent { tag: String, content: String },
}

/// The definition `ty` names (through `Box` / `Arc` / ... and references), as
/// an item, when it is one of `struct_definitions`.
fn flat_item(
    ty: &syn::Type,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<syn::Item> {
    let syn::Type::Path(type_path) = peel(ty) else {
        return None;
    };
    super::super::definition_key(&type_path.path, |key| struct_definitions.contains_key(key))
        .and_then(|key| struct_definitions.get(key.as_str()))
        .and_then(|definition| syn::parse_str::<syn::Item>(definition.as_ref()).ok())
}

/// The way serde takes keys from the buffer for the enum `ty` names (seen
/// through `depth` newtype / transparent wrappers): an externally tagged enum
/// takes its first variant key, an adjacently tagged one its tag and content.
/// `None` for anything else: a struct (its keys are known, see
/// [`request_view::flat_read`]), an internally tagged or untagged enum (they
/// borrow every key, see `FlatRead::Leaves`), or an unresolved type.
fn flat_enum(
    ty: &syn::Type,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    depth: usize,
) -> Option<FlatEnum> {
    let item = flat_item(ty, struct_definitions)?;
    match &item {
        syn::Item::Enum(item)
            if !item
                .variants
                .iter()
                .any(|variant| extract_untagged(&variant.attrs)) =>
        {
            match extract_enum_repr(&item.attrs) {
                SerdeEnumRepr::ExternallyTagged => Some(FlatEnum::External),
                SerdeEnumRepr::AdjacentlyTagged { tag, content } => {
                    Some(FlatEnum::Adjacent { tag, content })
                }
                _ => None,
            }
        }
        _ => match request_view::flat_read(&item) {
            FlatRead::Through(inner) => {
                (depth > 0).then(|| flat_enum(inner, struct_definitions, depth - 1))?
            }
            FlatRead::Takes | FlatRead::Leaves { .. } => None,
        },
    }
}

/// The variant keys of a flattened externally tagged enum's schema, each with
/// its payload schema (a unit variant's key takes `null`). Nothing when the
/// schema is not inline or lists no key: the keys are then unknown, nothing
/// is listed, and the object stays open.
fn variant_keys(schema: &SchemaRef) -> Vec<(String, SchemaRef)> {
    let mut keys = Vec::new();
    if let SchemaRef::Inline(schema) = schema {
        if let Some(properties) = &schema.properties {
            keys.extend(
                properties
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
        for branch in schema
            .one_of
            .iter()
            .flatten()
            .chain(schema.any_of.iter().flatten())
        {
            keys.extend(variant_keys(branch));
        }
    }
    keys
}

/// The keys a flattened struct `ty` lists for a deny-closed request view: the
/// listed keys of its own flattened members (a struct flattening an enum
/// leaves that enum's keys to the outer struct, see `classify_member`).
/// `depth` bounds the members followed.
fn nested_keys(
    ty: &syn::Type,
    side: SerdeSide,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    depth: usize,
) -> Vec<(String, SchemaRef)> {
    let Some(item) = flat_item(ty, struct_definitions) else {
        return Vec::new();
    };
    match (request_view::flat_read(&item), &item) {
        (FlatRead::Through(inner), _) if depth > 0 => {
            nested_keys(inner, side, known_schemas, struct_definitions, depth - 1)
        }
        (FlatRead::Leaves { known_keys: true }, syn::Item::Struct(item)) if depth > 0 => item
            .fields
            .iter()
            .filter(|field| {
                let flags = extract_serde_skip_flags(&field.attrs);
                extract_flatten(&field.attrs) && !flags.skip && !flags.skip_deserializing
            })
            .flat_map(|field| {
                classify_member(
                    field,
                    side,
                    false,
                    known_schemas,
                    struct_definitions,
                    depth - 1,
                )
                .listed()
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `keys` with each value made lenient when its member is optional (a failing
/// optional member is `None`, so its keys are accepted).
fn lenient_keys(keys: Vec<(String, SchemaRef)>, optional: bool) -> Vec<(String, SchemaRef)> {
    keys.into_iter()
        .map(|(key, schema)| (key, if optional { lenient(schema) } else { schema }))
        .collect()
}

/// Lists `keys` as properties of the object a deny-closed request view builds.
fn list_keys(own: &mut ObjectParts, keys: Vec<(String, SchemaRef)>) {
    for (key, schema) in keys {
        own.properties.entry(key).or_insert(schema);
    }
}

impl FlatPart {
    /// The keys this member lists for a deny-closed request view.
    fn listed(self) -> Vec<(String, SchemaRef)> {
        match self {
            Self::Known { listed, .. } | Self::Opaque { listed, .. } => listed,
        }
    }
}

/// The flattened form of an externally tagged enum `schema` with unit
/// variants: serde writes (and reads) a flattened unit variant as the key
/// `{"A": null}`, never as the string `"A"`, so every `{type: string, enum:
/// [..]}` branch (or the whole schema of a unit-only enum) becomes one
/// `{A: null}` object per name (a name that already has such a branch — the
/// request view's map form, see `parse_externally_tagged_enum` — is not
/// listed twice). `None` when there is no such branch.
pub(in crate::parser::schema) fn flattened_unit_variants(schema: &Schema) -> Option<Schema> {
    let existing: Vec<&str> = schema
        .one_of
        .iter()
        .flatten()
        .filter_map(null_key_branch)
        .collect();
    let unit_keys = |schema: &Schema| {
        (schema.schema_type == Some(SchemaType::String) && schema.not.is_none())
            .then_some(schema.r#enum.as_ref())
            .flatten()
            .map(|keys| {
                keys.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter(|key| !existing.contains(key))
                    .map(|key| {
                        SchemaRef::Inline(Box::new(Schema {
                            description: schema.description.clone(),
                            properties: Some(BTreeMap::from([(
                                key.to_string(),
                                SchemaRef::Inline(Box::new(Schema::new(SchemaType::Null))),
                            )])),
                            required: Some(vec![key.to_string()]),
                            // That one key, like the request view's map form
                            // (an embedding context lifts or drops the bound).
                            max_properties: Some(1),
                            ..Schema::object()
                        }))
                    })
                    .collect::<Vec<_>>()
            })
    };
    let Some(branches) = &schema.one_of else {
        return unit_keys(schema).map(|one_of| Schema {
            description: schema.description.clone(),
            one_of: Some(one_of),
            ..Schema::default()
        });
    };
    let mut changed = false;
    let one_of = branches
        .iter()
        .flat_map(|branch| match branch {
            SchemaRef::Inline(inline) => unit_keys(inline).map_or_else(
                || vec![branch.clone()],
                |keys| {
                    changed = true;
                    keys
                },
            ),
            SchemaRef::Ref(_) => vec![branch.clone()],
        })
        .collect();
    changed.then(|| Schema {
        one_of: Some(one_of),
        ..schema.clone()
    })
}

/// The key of a `{key: null}` single-key object branch (a unit variant's
/// map form).
fn null_key_branch(branch: &SchemaRef) -> Option<&str> {
    let SchemaRef::Inline(branch) = branch else {
        return None;
    };
    let mut properties = branch.properties.as_ref()?.iter();
    let (key, SchemaRef::Inline(value)) = properties.next()? else {
        return None;
    };
    (properties.next().is_none()
        && value.schema_type == Some(SchemaType::Null)
        && branch.required.as_deref() == Some(std::slice::from_ref(key)))
    .then_some(key.as_str())
}

/// The schema of the user type `ty` names (through `Box` / `Arc` / `Rc` /
/// `Cow` / `&`), built from its definition in the current view — for a
/// `$ref` that cannot be looked up by component name (a renamed component,
/// an `Input` view, an enum). `None` for anything else (generic instances,
/// unknown types).
pub(in crate::parser::schema) fn resolve_type(
    ty: &syn::Type,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<Schema> {
    let syn::Type::Path(type_path) = peel(ty) else {
        return None;
    };
    if !type_path.path.segments.last()?.arguments.is_none() {
        return None;
    }
    // `b::Foo` names the `Foo` module `b` declares: two renames may share
    // the ident, and the bare ident aliases only one of them (the same key
    // the `$ref` itself resolves through).
    let key =
        super::super::definition_key(&type_path.path, |key| struct_definitions.contains_key(key))?;
    resolve_name(&key, known_schemas, struct_definitions)
}

/// The schema of the definition stored under `name` in the current view. A
/// definition already being resolved yields an empty object: its keys are
/// already part of the object being built.
fn resolve_name(
    name: &str,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<Schema> {
    let definition = struct_definitions.get(name)?;
    if RESOLVING.with(|stack| stack.borrow().iter().any(|open| open == name)) {
        return Some(Schema::object_empty());
    }
    let item = syn::parse_str::<syn::Item>(definition.as_ref()).ok()?;
    RESOLVING.with(|stack| stack.borrow_mut().push(name.to_string()));
    let schema = match &item {
        syn::Item::Struct(item) => Some(parse_struct_to_schema(
            item,
            known_schemas,
            struct_definitions,
        )),
        syn::Item::Enum(item) => Some(parse_enum_to_schema(
            item,
            known_schemas,
            struct_definitions,
        )),
        _ => None,
    };
    RESOLVING.with(|stack| stack.borrow_mut().pop());
    schema
}

/// The type a `#[serde(flatten)]` `field` is documented through — its
/// `#[schema(value_type)]` (from `constraints`), else its declared type —
/// and whether it is an `Option` (seen through `&` / `Box` / `Arc` / `Rc` /
/// `Cow`, then its inner type is returned). Shared with `request_view`, so
/// the schema and the "needs a request view" check see the same member.
pub(in crate::parser::schema) fn flattened_member<'a>(
    field: &'a syn::Field,
    constraints: &'a SchemaConstraints,
) -> (&'a syn::Type, bool) {
    let declared = constraints
        .value_type
        .as_ref()
        .map_or(&field.ty, |ty| &ty.0);
    option_inner(peel(declared)).map_or((declared, false), |inner| (inner, true))
}

/// `ty` without the smart pointers / references serde sees through.
pub(in crate::parser::schema) fn peel(ty: &syn::Type) -> &syn::Type {
    match ty {
        syn::Type::Reference(syn::TypeReference { elem, .. })
        | syn::Type::Paren(syn::TypeParen { elem, .. })
        | syn::Type::Group(syn::TypeGroup { elem, .. }) => peel(elem),
        syn::Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .filter(|segment| {
                matches!(
                    segment.ident.to_string().as_str(),
                    "Box" | "Arc" | "Rc" | "Cow"
                )
            })
            .and_then(|segment| match &segment.arguments {
                syn::PathArguments::AngleBracketed(args) => {
                    args.args.iter().find_map(|arg| match arg {
                        syn::GenericArgument::Type(inner) => Some(peel(inner)),
                        _ => None,
                    })
                }
                _ => None,
            })
            .unwrap_or(ty),
        _ => ty,
    }
}

/// The mergeable parts of an object schema: an object (a struct, a map — its
/// `additionalProperties` value — or both), the `allOf: [<object>, ...]` form
/// [`assemble`] emits around other members (a member `$ref` whose definition
/// is known is merged too), or `null` (a unit struct, which has no keys).
/// `additionalProperties: false` is dropped (and remembered in `closed`): a
/// flattened struct only takes the keys it knows.
fn decompose(
    schema: &Schema,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<ObjectParts> {
    if schema.ref_path.is_some()
        || schema.one_of.is_some()
        || schema.any_of.is_some()
        || schema.not.is_some()
    {
        return None;
    }
    match schema.schema_type {
        Some(SchemaType::Null) => Some(ObjectParts::default()),
        Some(SchemaType::Object) => Some(ObjectParts {
            properties: schema.properties.clone().unwrap_or_default(),
            required: schema.required.clone().unwrap_or_default(),
            additional: match &schema.additional_properties {
                Some(AdditionalProperties::Schema(value)) => Some(value.clone()),
                _ => None,
            },
            closed: matches!(
                schema.additional_properties,
                Some(AdditionalProperties::Bool(false))
            ),
            // An object's own `allOf` only holds alias groups (see
            // `NamedFields::into_object_schema`).
            constraints: schema.all_of.clone().unwrap_or_default(),
            ..ObjectParts::default()
        }),
        None => {
            let (first, rest) = schema.all_of.as_deref()?.split_first()?;
            let mut parts = match first {
                // A newtype / transparent wrapper (or a described field)
                // around a component: that component's keys.
                SchemaRef::Ref(_) => referenced_parts(first, known_schemas, struct_definitions)?,
                SchemaRef::Inline(own) => (own.schema_type == Some(SchemaType::Object))
                    .then(|| decompose(own, known_schemas, struct_definitions))??,
            };
            for member in rest {
                match referenced_parts(member, known_schemas, struct_definitions) {
                    Some(member_parts) => {
                        merge(&mut parts, member_parts, false);
                    }
                    None => parts.opaque.push(member.clone()),
                }
            }
            Some(parts)
        }
        _ => None,
    }
}

/// The parts of the component a `$ref` member names, when its definition is
/// known (an `Input` component maps back to its source type).
fn referenced_parts(
    member: &SchemaRef,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<ObjectParts> {
    let SchemaRef::Ref(reference) = member else {
        return None;
    };
    let schema = resolve_reference(reference, known_schemas, struct_definitions)?;
    decompose(&schema, known_schemas, struct_definitions)
}

/// The schema of the component a `$ref` names, when its definition is known
/// (an `Input` component maps back to its source type; a recursive generic
/// instance is its materialised component).
pub(in crate::parser::schema) fn resolve_reference(
    reference: &vespera_core::schema::Reference,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<Schema> {
    let name = vespera_core::schema::schema_name_of_ref(&reference.ref_path)?;
    let source = request_view::component_of_input(&name).unwrap_or_else(|| name.clone());
    resolve_name(&source, known_schemas, struct_definitions)
        .or_else(|| generic_instances::materialized(&name))
}

/// Merge `parts` into `target`; `optional` parts (a flattened `Option`)
/// contribute their keys but require nothing. Returns whether `parts` had
/// members whose keys are unknown (they keep the object open).
fn merge(target: &mut ObjectParts, parts: ObjectParts, optional: bool) -> bool {
    for (key, schema) in parts.properties {
        target.properties.entry(key).or_insert(schema);
    }
    let open = !parts.opaque.is_empty();
    // An optional member is `None` when any of its keys fail, so it never
    // requires anything (its unknown members are dropped for the same
    // reason; the object stays open instead).
    if !optional {
        for key in parts.required {
            if !target.required.contains(&key) {
                target.required.push(key);
            }
        }
        target.constraints.extend(parts.constraints);
        target.opaque.extend(parts.opaque);
    }
    target.closed |= parts.closed;
    // Two flattened maps: serde READS every buffered entry into each map
    // (the value must fit both), but WRITES each map's own entries (the
    // value fits one of them).
    target.additional = match (target.additional.take(), parts.additional) {
        (Some(first), Some(second)) if request_view::in_request_view() => Some(both(first, second)),
        (Some(first), Some(second)) => Some(either(first, second)),
        (first, second) => first.or(second),
    };
    open
}

/// `allOf: [first, second]` — a value both schemas accept.
fn both(first: SchemaRef, second: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        all_of: Some(vec![first, second]),
        ..Schema::default()
    }))
}

/// `anyOf: [first, second]` — a value one of the schemas accepts.
fn either(first: SchemaRef, second: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![first, second]),
        ..Schema::default()
    }))
}

/// Turns the `oneOf` branches of an inline `schema` into `anyOf` ones (a
/// schema without `oneOf` is left as it is).
fn any_of_branches(schema: &mut SchemaRef) {
    if let SchemaRef::Inline(inline) = schema
        && inline.any_of.is_none()
    {
        inline.any_of = inline.one_of.take();
    }
}

/// Turns the `anyOf` branches of an inline `schema` into `oneOf` ones, unless
/// one of them is the empty schema `{}` (the lenient branch of a flattened
/// `Option`, see [`lenient`]).
fn exclusive_branches(schema: &mut SchemaRef) {
    if let SchemaRef::Inline(inline) = schema
        && inline.one_of.is_none()
        && inline
            .any_of
            .as_ref()
            .is_some_and(|branches| branches.iter().all(|branch| !is_empty_schema(branch)))
    {
        inline.one_of = inline.any_of.take();
    }
}

/// Whether `schema` is the empty schema `{}` (it accepts every value).
fn is_empty_schema(schema: &SchemaRef) -> bool {
    matches!(schema, SchemaRef::Inline(inline)
        if serde_json::to_value(inline)
            .is_ok_and(|value| value.as_object().is_some_and(serde_json::Map::is_empty)))
}

/// `anyOf: [schema, {}]` — documents `schema` without rejecting anything
/// (a flattened `Option` is `None` when its value fails).
fn lenient(schema: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![schema, SchemaRef::Inline(Box::default())]),
        ..Schema::default()
    }))
}

/// The request-view adjustments of one merged member, in declaration order:
/// - an optional member (a flattened `Option`) is `None` whenever any of its
///   keys fail, so its properties (and map values) reject nothing;
/// - every non-optional map declared EARLIER also reads this member's keys
///   (it borrows the buffered entries before this member takes them), so
///   each of its properties must satisfy those maps' value schema too;
/// - `left`: the member leaves its keys in the buffer (see the module doc):
///   `later_maps` (the value schema of the non-optional maps declared
///   after it) read them too, and the outer `deny_unknown_fields`
///   (`rejected`) rejects them — every property is `{not: {}}`.
///
/// Returns the value schema later members must also satisfy.
fn request_member(
    parts: &mut ObjectParts,
    optional: bool,
    earlier_maps: Option<SchemaRef>,
    left: Option<(Option<SchemaRef>, bool)>,
) -> Option<SchemaRef> {
    let (later_maps, rejected) = left.unwrap_or_default();
    let maps = [earlier_maps.clone(), later_maps]
        .into_iter()
        .flatten()
        .reduce(both);
    for schema in parts.properties.values_mut() {
        if rejected {
            *schema = SchemaRef::Inline(Box::new(Schema {
                not: Some(SchemaRef::Inline(Box::default())),
                ..Schema::default()
            }));
            continue;
        }
        let own = std::mem::replace(schema, SchemaRef::Inline(Box::default()));
        let own = if optional { lenient(own) } else { own };
        *schema = match &maps {
            Some(map_value) => both(own, map_value.clone()),
            None => own,
        };
    }
    if optional {
        parts.additional = parts.additional.take().map(lenient);
        return earlier_maps;
    }
    match (earlier_maps, parts.additional.clone()) {
        (Some(first), Some(second)) => Some(both(first, second)),
        (first, second) => first.or(second),
    }
}

/// The object of `own` fields with the `flattened` members merged in.
///
/// A plain struct member (no map, nothing to close) keeps its `$ref` as an
/// `allOf` member, so its component — defaults and all — is reused. Every
/// other known member is merged; unknown members stay `allOf` members and
/// keep the object open (their keys cannot be listed).
///
/// `deny_unknown_fields` closes the merged object; with a flattened map the
/// request view is still closed (serde rejects every key no member
/// consumed, and a map consumes none), while the response view lists the
/// map's entries (serde writes them). In the request view an opaque member
/// that leaves its keys does not open the object under it either (serde
/// rejects them).
pub(super) fn assemble(
    mut own: ObjectParts,
    flattened: Vec<FlatPart>,
    description: Option<String>,
    deny_unknown_fields: bool,
) -> Schema {
    let request = request_view::in_request_view();
    let merge_all = deny_unknown_fields
        || flattened.iter().any(|part| {
            matches!(part, FlatPart::Known { parts, .. } if parts.additional.is_some() || parts.closed)
        });
    // The value schema of the non-optional maps declared after each member.
    let mut later_maps = Vec::with_capacity(flattened.len());
    let mut maps_after: Option<SchemaRef> = None;
    for part in flattened.iter().rev() {
        later_maps.push(maps_after.clone());
        if let FlatPart::Known {
            parts:
                ObjectParts {
                    additional: Some(value),
                    ..
                },
            optional: false,
            ..
        } = part
        {
            maps_after =
                Some(maps_after.map_or_else(|| value.clone(), |after| both(value.clone(), after)));
        }
    }
    let mut open = false;
    let mut earlier_maps: Option<SchemaRef> = None;
    for (part, later) in flattened.into_iter().zip(later_maps.into_iter().rev()) {
        match part {
            FlatPart::Opaque {
                mut schema,
                leaves,
                variant_keyed,
                listed,
            } => {
                // serde takes the FIRST buffered key naming a variant and
                // leaves any other one to the outer struct, so without the
                // outer `deny_unknown_fields` several branches may match
                // (`{"A": 1, "B": 2}`): `anyOf`. With it, the other key is
                // rejected, so exactly one branch may match: `oneOf`.
                if request && variant_keyed && !deny_unknown_fields {
                    any_of_branches(&mut schema);
                }
                // serde takes ONE of the keys it lists (or the tag and content of
                // an adjacently tagged enum) and leaves the others for the
                // outer `deny_unknown_fields`: the closed request view lists
                // them instead of opening the object.
                open |= !(request && deny_unknown_fields && (leaves || !listed.is_empty()));
                if request && deny_unknown_fields {
                    list_keys(&mut own, listed);
                }
                own.opaque.push(schema);
            }
            // Its keys are known, so it does not open the object.
            FlatPart::Known {
                reference: Some(reference),
                optional: false,
                ..
            } if !merge_all => own.opaque.push(reference),
            FlatPart::Known {
                mut parts,
                optional,
                leaves,
                listed,
                ..
            } => {
                // serde rejects every key such a member leaves behind, its
                // unknown members' keys too: they do not open the object.
                let rejected = request && deny_unknown_fields && leaves;
                if request {
                    let left = leaves.then_some((later, deny_unknown_fields));
                    earlier_maps = request_member(&mut parts, optional, earlier_maps, left);
                }
                if request && deny_unknown_fields {
                    // A nested enum's variant keys are exclusive too (serde
                    // takes one of them), as in the `Opaque` arm.
                    if !listed.is_empty() {
                        for schema in &mut parts.opaque {
                            exclusive_branches(schema);
                        }
                    }
                    list_keys(&mut own, listed);
                }
                open |= merge(&mut own, parts, optional) && !rejected;
            }
        }
    }
    let additional_properties = if open {
        None
    } else if deny_unknown_fields && (request || own.additional.is_none()) {
        Some(AdditionalProperties::Bool(false))
    } else {
        own.additional.map(AdditionalProperties::Schema)
    };
    let object = Schema {
        schema_type: Some(SchemaType::Object),
        properties: (!own.properties.is_empty()).then_some(own.properties),
        required: (!own.required.is_empty()).then_some(own.required),
        additional_properties,
        all_of: (!own.constraints.is_empty()).then_some(own.constraints),
        ..Schema::object_empty()
    };
    if own.opaque.is_empty() {
        return Schema {
            description,
            ..object
        };
    }
    let mut all_of = vec![SchemaRef::Inline(Box::new(object))];
    all_of.extend(own.opaque);
    Schema {
        description,
        all_of: Some(all_of),
        ..Schema::default()
    }
}

#[cfg(test)]
mod tests;
