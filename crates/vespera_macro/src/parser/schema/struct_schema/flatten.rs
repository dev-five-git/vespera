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
//!   `allOf` paragraph below): the map's value schema is then not emitted as
//!   the object's `additionalProperties`, because JSON Schema cannot see the
//!   keys that member evaluates. The object stays open (nothing is rejected)
//!   and the value type of the unlisted keys is not documented. A map declared
//!   before such a member still constrains the keys of the members after it
//!   (`request_member`);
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
//!   variant keys, or the tag and content of an adjacently tagged enum) and
//!   its branches are a `oneOf` (exactly one may match, see `list_keys`). A
//!   struct flattening one takes none of them (it leaves them in the buffer,
//!   see the next bullet), so none are listed (R49-P3-M1);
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
//! the member leaves its keys (serde rejects them, so they do not open it)
//! or lists its keys (an externally tagged enum takes ONE variant key and
//! leaves the others to the outer object; an adjacently tagged one takes its
//! tag and its content key; under the outer `deny_unknown_fields` the listed
//! keys close the object; see `list_keys`).
//! See the bullets above. Keeping the object open also drops the flattened
//! map's value schema (see the map bullet). Such a member's resolved schema
//! is inlined with every object inside it reopened (see `embedded`: closed
//! branches, map variants, `$ref` branches): it never sees the outer keys, so
//! it must not reject them. A
//! newtype / transparent wrapper (`allOf: [$ref]`) and a recursive generic
//! instance (its materialised component) are merged like the struct or
//! flattened like the enum they name.

use crate::gather::{Gather as _, entry};
use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, btree_map::Entry},
    hash::Hash,
};
use syn::ext::IdentExt;

use vespera_core::schema::{AdditionalProperties, Schema, SchemaRef, SchemaType};

use super::super::{
    embedded::{open_embedded, unwrap_wrappers, without_unlisted_bounds},
    enum_schema::{without_other_map, without_single_key_bounds},
    garde_rules::refuses_none,
    request_view::{self, FlatRead},
    schema_attrs::{SchemaValueType, extract_schema_constraints},
    serde_attrs::{FieldCodec, SerdeEnumRepr, SerdeSide, extract_enum_repr, extract_untagged},
    type_schema::{
        generic_instances, is_builtin_openapi_type, is_external_crate_path, is_external_json_value,
        parse_type_to_schema_ref,
    },
};
use crate::schema_macro::type_utils::option_inner;
use crate::vespera_impl::json;

mod combinators;
mod leaving;
use combinators::{both, either, lenient};
use leaving::{drop_taken, earlier_keys, later_members, never_present, request_member};
mod keyed;
mod opaque;
use opaque::{OpaqueMember, opaque_member};
mod resolve;
use resolve::resolve_name;
pub(in crate::parser::schema) use resolve::{forget_resolutions, resolved_apart};
mod shadow;

/// Keys and constraints of an object, ready to be merged.
#[derive(Default)]
pub(super) struct ObjectParts {
    pub properties: BTreeMap<String, SchemaRef>,
    pub required: Vec<String>,
    /// Value schema of the unlisted keys (a flattened map).
    pub additional: Option<SchemaRef>,
    /// A flattened map of any values (`additionalProperties: true`, a
    /// `serde_json::Map`): serde may write any key there.
    pub any_values: bool,
    /// `allOf` members constraining listed keys only (alias groups).
    pub constraints: Vec<SchemaRef>,
    /// Members whose keys are unknown (flattened enums, unresolved types),
    /// each `$ref` once ([`Self::push_opaque`]).
    pub opaque: Vec<SchemaRef>,
    /// The source object was closed (`additionalProperties: false`), so its
    /// `$ref` cannot be composed with other keys.
    pub closed: bool,
}

impl ObjectParts {
    /// Adds a member whose keys are unknown. Two members may bring one `$ref`
    /// (both flatten the same type), which says no more the second time, and
    /// whoever merges this object looks into each: a type that flattens two
    /// members of its own kind had twice as many of them with every level.
    fn push_opaque(&mut self, member: SchemaRef) {
        let known = |known: &SchemaRef| match (known, &member) {
            (SchemaRef::Ref(known), SchemaRef::Ref(new)) => known.ref_path == new.ref_path,
            _ => false,
        };
        if !self.opaque.iter().any(known) {
            self.opaque.push(member);
        }
    }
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
    },
    /// A member whose keys cannot be known (see [`OpaqueMember`]).
    Opaque(OpaqueMember),
}

/// Classify a `#[serde(flatten)]` field on `side`; an `omittable` member
/// (`skip_serializing_if` in the response view; a plain `skip_serializing`
/// member is dropped by the caller before it gets here) is optional like a
/// flattened `Option`. `codec` is the field's own.
pub(super) fn flatten_part(
    field: &syn::Field,
    codec: FieldCodec,
    side: SerdeSide,
    omittable: bool,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> FlatPart {
    let constraints = extract_schema_constraints(&field.attrs);
    // serde sees through `Box` / `Arc` / ... to a flattened `Option` too.
    let (ty, optional) = flattened_member(field, constraints.value_type.as_ref());
    // (A member that fails is a `None`, which garde may refuse in a request.)
    let refused = || side == SerdeSide::Deserialize && refuses_none(field);
    let optional = optional && !refused() || omittable;
    // `#[schema(value_type = T)]` documents a custom codec's wire shape,
    // exactly as on a field that is not flattened.
    let custom =
        constraints.any_decides() || (constraints.value_type.is_none() && codec.custom_for(side));
    let leaves = !custom && leaves_keys(ty, struct_definitions, WRAPPER_DEPTH);
    let request = request_view::in_request_view();
    let takes = if custom || !request {
        None
    } else {
        flat_enum(ty, struct_definitions, WRAPPER_DEPTH)
    };
    let variant_keyed = matches!(takes, Some(FlatEnum::External));
    let convert = || parse_type_to_schema_ref(ty, known_schemas, struct_definitions);
    let schema = if custom {
        SchemaRef::Inline(Box::default())
    } else {
        written_into_parent(ty, convert)
    };
    let (resolved, reference) = match &schema {
        SchemaRef::Inline(inline) => (Some((**inline).clone()), None),
        // A recursive generic instance (`Tree<u8>`) has no definition of its
        // own, but its materialised component, or none yet.
        SchemaRef::Ref(reference) => (
            resolve_type(ty, known_schemas, struct_definitions)
                .or_else(|| resolve_reference(reference, known_schemas, struct_definitions))
                .or_else(|| generic_instances::copy_of_open(convert)),
            Some(schema.clone()),
        ),
    };
    if let Some(parts) = resolved
        .as_ref()
        .and_then(|schema| decompose(schema, known_schemas, struct_definitions, &[]))
    {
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
        };
    }
    // A newtype / transparent wrapper around an enum is flattened like that
    // enum. An externally tagged enum's variant key sits among the other
    // keys and its unit variants are keys when flattened (`flattened_unit_
    // variants`). Its branches' combinator is chosen by `assemble`.
    let definition = resolved.clone();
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
    let (listed, tag, content) = match takes {
        Some(FlatEnum::External) => (variant_keys(&schema), None, None),
        Some(FlatEnum::Adjacent { tag, content }) => (
            vec![
                (tag.clone(), SchemaRef::Inline(Box::default())),
                (content.clone(), SchemaRef::Inline(Box::default())),
            ],
            Some(tag),
            Some(content),
        ),
        Some(FlatEnum::Internal { tag }) => (Vec::new(), Some(tag), None),
        None => (Vec::new(), None, None),
    };
    FlatPart::Opaque(OpaqueMember {
        schema,
        leaves,
        variant_keyed,
        listed: lenient_keys(listed, optional),
        optional,
        tag,
        content,
        definition: definition.map(Box::new),
    })
}

/// Runs `convert`, the conversion of a `ty` whose keys are written into the
/// object around it: a flattened member, the payload of an internally tagged
/// variant (see `generic_instances::flattened`).
pub(in crate::parser::schema) fn written_into_parent(
    ty: &syn::Type,
    convert: impl FnOnce() -> SchemaRef,
) -> SchemaRef {
    if is_instance(ty) {
        generic_instances::flattened(convert)
    } else {
        convert()
    }
}

/// Whether `ty` is itself an instance of a generic type of the crate's own
/// (through `Box` / ...), not a map or another builtin holding one.
fn is_instance(ty: &syn::Type) -> bool {
    let generic = |last: &syn::PathSegment| {
        !last.arguments.is_none() && !is_builtin_openapi_type(&last.ident.unraw().to_string())
    };
    matches!(peel(ty), syn::Type::Path(ty) if ty.path.segments.last().is_some_and(generic))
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
    // serde reads a `serde_json::Value` through `deserialize_any`, which leaves
    // every buffered key in place.
    is_external_json_value(&type_path.path)
        || local_item(&type_path.path, struct_definitions).is_some_and(|item| {
            match request_view::flat_read(&item) {
                FlatRead::Takes => false,
                FlatRead::Leaves { .. } => true,
                FlatRead::Through(inner) => {
                    depth > 0 && leaves_keys(inner, struct_definitions, depth - 1)
                }
            }
        })
}

/// The definition `path` names among `struct_definitions`, by the key
/// `definition_key` resolves. A path through an external crate
/// (`serde_json::Value`) names no local item, so it never falls back to the
/// bare ident: a local `struct Value` is not that type (as
/// `request_view::FlatKinds::resolve` does).
pub(super) fn local_definition<'d>(
    path: &syn::Path,
    struct_definitions: &'d HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<&'d str> {
    let scoped =
        super::super::lookup_key(path).filter(|key| struct_definitions.contains_key(key.as_str()));
    let key = match scoped {
        Some(key) => key,
        None if is_external_crate_path(path) => return None,
        None => path.segments.last()?.ident.unraw().to_string(),
    };
    struct_definitions.get(key.as_str()).map(AsRef::as_ref)
}

/// The item [`local_definition`] names.
fn local_item(
    path: &syn::Path,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<std::rc::Rc<syn::Item>> {
    local_definition(path, struct_definitions)
        .and_then(crate::parser::schema::item_memo::parse_item)
}

/// How serde takes the keys of a flattened enum (see [`flat_enum`]).
enum FlatEnum {
    /// One variant key (`{"A": ..}`): the first buffered key naming a variant.
    External,
    /// The tag and the content key of an adjacently tagged enum.
    Adjacent { tag: String, content: String },
    /// The tag of an internally tagged enum (it borrows every key, so it takes
    /// none, but its variants need the tag).
    Internal { tag: String },
}

/// The definition `ty` names (through `Box` / `Arc` / ... and references), as
/// an item, when it is one of `struct_definitions`.
fn flat_item(
    ty: &syn::Type,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
) -> Option<std::rc::Rc<syn::Item>> {
    let syn::Type::Path(type_path) = peel(ty) else {
        return None;
    };
    local_item(&type_path.path, struct_definitions)
}

/// The way serde takes keys from the buffer for the enum `ty` names (seen
/// through `depth` newtype / transparent wrappers): an externally tagged enum
/// takes its first variant key, an adjacently tagged one its tag and content,
/// and an internally tagged one borrows every key but needs its tag
/// ([`FlatEnum::Internal`]). `None` for anything else: a struct (its keys are
/// known, see [`request_view::flat_read`]), an untagged enum (it borrows every
/// key, see `FlatRead::Leaves`), or an unresolved type.
fn flat_enum(
    ty: &syn::Type,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    depth: usize,
) -> Option<FlatEnum> {
    let item = flat_item(ty, struct_definitions)?;
    match &*item {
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
                SerdeEnumRepr::InternallyTagged { tag } => Some(FlatEnum::Internal { tag }),
                SerdeEnumRepr::Untagged => None,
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

/// `keys` with each value made lenient when its member is optional (a failing
/// optional member is `None`, so its keys are accepted).
fn lenient_keys(keys: Vec<(String, SchemaRef)>, optional: bool) -> Vec<(String, SchemaRef)> {
    keys.into_iter()
        .map(|(key, schema)| (key, if optional { lenient(schema) } else { schema }))
        .into_list()
}

/// Lists `keys` as properties of the object a deny-closed request view builds.
fn list_keys(own: &mut ObjectParts, keys: Vec<(String, SchemaRef)>) {
    for (key, schema) in keys {
        own.properties.entry(key).or_insert(schema);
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
        .into_list();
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
                            properties: Some(entry(
                                key.to_string(),
                                SchemaRef::Inline(Box::new(Schema::new(SchemaType::Null))),
                            )),
                            required: Some(vec![key.to_string()]),
                            // That one key, like the request view's map form
                            // (an embedding context lifts or drops the bound).
                            max_properties: Some(1),
                            ..Schema::object()
                        }))
                    })
                    .into_list()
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
        .into_list();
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

/// The type a `#[serde(flatten)]` `field` is documented through — its
/// `#[schema(value_type)]`, else its declared type — and whether it is an
/// `Option` (seen through `&` / `Box` / `Arc` / `Rc` / `Cow`, then its inner
/// type is returned). Shared with `request_view`, so the schema and the "needs
/// a request view" check see the same member.
pub(in crate::parser) fn flattened_member<'a>(
    field: &'a syn::Field,
    value_type: Option<&'a SchemaValueType>,
) -> (&'a syn::Type, bool) {
    let declared = value_type.map_or(&field.ty, |ty| &ty.0);
    option_inner(peel(declared)).map_or((declared, false), |inner| (inner, true))
}

/// `ty` without the smart pointers / references serde sees through.
pub(in crate::parser) fn peel(ty: &syn::Type) -> &syn::Type {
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
                    segment.ident.unraw().to_string().as_str(),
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
/// flattened struct only takes the keys it knows. `seen` lists the `$ref`s
/// whose parts are being merged around this schema (see [`referenced_parts`]).
fn decompose(
    schema: &Schema,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    seen: &[String],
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
            any_values: matches!(
                schema.additional_properties,
                Some(AdditionalProperties::Bool(true))
            ),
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
                SchemaRef::Ref(_) => {
                    referenced_parts(first, known_schemas, struct_definitions, seen)?
                }
                SchemaRef::Inline(own) => (own.schema_type == Some(SchemaType::Object))
                    .then(|| decompose(own, known_schemas, struct_definitions, seen))??,
            };
            for member in rest {
                match referenced_parts(member, known_schemas, struct_definitions, seen) {
                    Some(member_parts) => {
                        merge(&mut parts, member_parts, false, &BTreeSet::new());
                    }
                    None => parts.push_opaque(member.clone()),
                }
            }
            Some(parts)
        }
        _ => None,
    }
}

/// The parts of the component a `$ref` member names, when its definition is
/// known (an `Input` component maps back to its source type). A `$ref` that
/// is already in `seen` closes a cycle (`struct S(Box<S>)`, or `A(Box<B>)`
/// with `B(Box<A>)`): no finite value has such a type, so the member is
/// opaque instead of recursing until the macro overflows its stack.
fn referenced_parts(
    member: &SchemaRef,
    known_schemas: &HashSet<impl Borrow<str> + Eq + Hash>,
    struct_definitions: &HashMap<impl Borrow<str> + Eq + Hash, impl AsRef<str>>,
    seen: &[String],
) -> Option<ObjectParts> {
    let SchemaRef::Ref(reference) = member else {
        return None;
    };
    if seen.contains(&reference.ref_path) {
        return None;
    }
    let schema = resolve_reference(reference, known_schemas, struct_definitions)?;
    let mut seen = seen.to_vec();
    seen.push(reference.ref_path.clone());
    decompose(&schema, known_schemas, struct_definitions, &seen)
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
///
/// serde hands one buffered value to every member that reads its key, so a
/// key two members declare must satisfy both schemas. Which members read a
/// key (request view): a taking member removes it from serde's buffer, so a
/// member declared after that taker never sees it. `assemble` drops such keys
/// from those members first (`drop_taken`), so only the members that still
/// read a key reach this merge. A `pinned` key (an own
/// field of the object) keeps its schema in the request view: serde matches own
/// named fields before any flattened member sees the key. A non-optional member
/// that REQUIRES a pinned key never gets it, so the request view refuses every
/// value of that key (`{not: {}}`, R83-P3-2). The response view
/// writes both entries (`{"kind": "x", "kind": 5}`), so a pinned key there
/// documents either schema.
fn merge(
    target: &mut ObjectParts,
    parts: ObjectParts,
    optional: bool,
    pinned: &BTreeSet<String>,
) -> bool {
    let request = request_view::in_request_view();
    let consumed: Vec<String> = if request && !optional {
        parts
            .required
            .iter()
            .filter(|key| pinned.contains(*key))
            .cloned()
            .into_list()
    } else {
        Vec::new()
    };
    for (key, schema) in parts.properties {
        match target.properties.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(schema);
            }
            Entry::Occupied(slot)
                if (request && pinned.contains(slot.key())) || same_schema(slot.get(), &schema) => {
            }
            Entry::Occupied(mut slot) => {
                let joined = if !request && pinned.contains(slot.key()) {
                    either(slot.get().clone(), schema)
                } else {
                    both(slot.get().clone(), schema)
                };
                slot.insert(joined);
            }
        }
    }
    for key in consumed {
        target.properties.insert(key, never_present());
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
        for member in parts.opaque {
            target.push_opaque(member);
        }
    }
    target.closed |= parts.closed;
    target.any_values |= parts.any_values;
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

/// Whether two schemas document the same JSON (a key both members declare with
/// one schema keeps it, instead of repeating it in an `allOf`).
fn same_schema(first: &SchemaRef, second: &SchemaRef) -> bool {
    json::to_value(first) == json::to_value(second)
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
    let later = later_members(&flattened);
    let earlier = earlier_keys(&flattened);
    // Read only by the member loop: nothing to pin without a flattened member.
    let pinned: BTreeSet<String> = if flattened.is_empty() {
        BTreeSet::new()
    } else {
        own.properties.keys().cloned().into_set()
    };
    let mut open = false;
    let mut earlier_maps: Option<SchemaRef> = None;
    for ((part, (later_maps, mut later_keys)), earlier_before) in
        flattened.into_iter().zip(later).zip(earlier)
    {
        let taken_before = earlier_before.taken;
        let earlier_variant = earlier_before.variant;
        // Only a leaving member sees the keys a LATER externally tagged enum may
        // take (see `request_member`): a taker reads its keys before that enum.
        if !matches!(&part, FlatPart::Known { leaves: true, .. }) {
            later_keys.variant.clear();
        }
        // An earlier externally tagged enum may take a variant key before this
        // member reads it (or leave it for this member): a key it lists stays
        // lenient here, like a later enum's (see `request_member`).
        later_keys.variant.extend(earlier_variant.iter().cloned());
        // A member cannot be referenced when it shares a key an own field pins (in
        // either view: the `$ref` would contradict the own schema, R87-P3-M1, or
        // document only one of the two entries), when it shares a key an earlier
        // member took or an earlier externally tagged enum lists (request view:
        // serde reads its keys after they are gone, or only the first variant key
        // of the enum), or when it requires a key an own field pins (R83-P3-2,
        // request view). Its keys are then merged instead.
        let shares_taken = matches!(&part, FlatPart::Known { parts, .. }
                if parts.properties.keys().any(|key| pinned.contains(key))
                    || request
                        && (parts.properties.keys().any(|key| {
                            taken_before.contains(key) || earlier_variant.contains(key)
                        }) || parts.required.iter().any(|key| pinned.contains(key))));
        match part {
            FlatPart::Opaque(member) => {
                // serde has taken an earlier member's keys from the buffer before
                // this enum reads it (R85-P3-1), so they shadow its variants like
                // an own field's keys do.
                let shadowed: BTreeSet<String> = if request {
                    pinned.union(&taken_before).cloned().into_set()
                } else {
                    pinned.clone()
                };
                open |= opaque_member(
                    &mut own,
                    member,
                    &later_keys.required,
                    &shadowed,
                    deny_unknown_fields,
                );
            }
            // Its keys are known, so it does not open the object.
            FlatPart::Known {
                reference: Some(reference),
                optional: false,
                ..
            } if !merge_all && !shares_taken => own.push_opaque(reference),
            FlatPart::Known {
                mut parts,
                optional,
                leaves,
                ..
            } => {
                // serde rejects every key such a member leaves behind, its
                // unknown members' keys too: they do not open the object. Its
                // nested enums' keys are left behind as well (R49-P3-M1: serde
                // consumes none of them under the outer `deny_unknown_fields`),
                // so, like its own keys, they are not listed.
                let rejected = request && deny_unknown_fields && leaves;
                if request {
                    // serde has taken the earlier members' keys from the buffer
                    // before this member reads it: it never sees them.
                    drop_taken(&mut parts, &taken_before, optional);
                    let left = leaves.then_some((later_maps, deny_unknown_fields));
                    earlier_maps =
                        request_member(&mut parts, optional, earlier_maps, left, &later_keys);
                }
                open |= merge(&mut own, parts, optional, &pinned) && !rejected;
            }
        }
    }
    let additional_properties = if open || (own.any_values && !request) {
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

#[cfg(test)]
mod tests_leaving;
