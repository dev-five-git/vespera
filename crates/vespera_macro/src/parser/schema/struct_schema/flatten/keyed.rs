//! The request view of an OPTIONAL flattened externally tagged enum under the
//! outer `deny_unknown_fields` (sidecar of `flatten`).
//!
//! serde takes ONE variant key of the enum and leaves every other key of the
//! buffer to the outer struct, which rejects it. A flattened `Option` that
//! fails is `None` (its keys are then all left over), so the variant payloads
//! stay lenient; what must stay exclusive is the key count: zero keys or one,
//! never two. A lenient `anyOf [oneOf [..], {}]` would accept every key
//! combination through its `{}` branch.

use std::collections::BTreeMap;

use vespera_core::schema::{Schema, SchemaRef, SchemaType};

use super::combinators::exclusive_branches;

/// The `(key, payload)` entries of `listed` whose key an externally tagged
/// enum schema among `opaque` documents as a variant key (the enum's own
/// keys; a plain struct member's keys in the same list are not exclusive).
pub(super) fn enum_keys_among(
    opaque: &[SchemaRef],
    listed: &[(String, SchemaRef)],
) -> Vec<(String, SchemaRef)> {
    let variant_keys: Vec<String> = opaque
        .iter()
        .flat_map(super::variant_keys)
        .map(|(key, _)| key)
        .collect();
    listed
        .iter()
        .filter(|(key, _)| variant_keys.contains(key))
        .cloned()
        .collect()
}

/// `schema` with exactly one of its `listed` keys when `enforce` (an optional
/// enum under the outer deny) and it lists some; otherwise `schema` as it is.
pub(super) fn exclusive_enum(
    schema: SchemaRef,
    listed: &[(String, SchemaRef)],
    enforce: bool,
) -> SchemaRef {
    if enforce && !listed.is_empty() {
        exactly_one_key(listed)
    } else {
        schema
    }
}

/// Makes the enum branches of `opaque` exclusive when `listed` names variant
/// keys (serde takes one of them).
pub(super) fn exclusive_enums(opaque: &mut [SchemaRef], listed: &[(String, SchemaRef)]) {
    if !listed.is_empty() {
        for schema in opaque {
            exclusive_branches(schema);
        }
    }
}

/// The exactly-one-key member of an optional `opaque` enum's keys among
/// `listed` (see [`exactly_one_key`]) when `optional`; `None` otherwise, or when
/// none of them is one.
pub(super) fn optional_enum_keys(
    optional: bool,
    opaque: &[SchemaRef],
    listed: &[(String, SchemaRef)],
) -> Option<SchemaRef> {
    let keyed = enum_keys_among(opaque, listed);
    (optional && !keyed.is_empty()).then(|| exactly_one_key(&keyed))
}

/// `oneOf` of one object per key (`{K: payload}` required), plus the object
/// without any of the keys: exactly one of `keys` may be present. Each
/// payload is taken as given (the caller makes it lenient when needed).
pub(super) fn exactly_one_key(keys: &[(String, SchemaRef)]) -> SchemaRef {
    let mut branches: Vec<SchemaRef> = keys
        .iter()
        .map(|(key, payload)| {
            SchemaRef::Inline(Box::new(Schema {
                schema_type: Some(SchemaType::Object),
                properties: Some(BTreeMap::from([(key.clone(), payload.clone())])),
                required: Some(vec![key.clone()]),
                ..Schema::default()
            }))
        })
        .collect();
    let named = keys
        .iter()
        .map(|(key, _)| {
            SchemaRef::Inline(Box::new(Schema {
                required: Some(vec![key.clone()]),
                ..Schema::default()
            }))
        })
        .collect();
    branches.push(SchemaRef::Inline(Box::new(Schema {
        schema_type: Some(SchemaType::Object),
        not: Some(SchemaRef::Inline(Box::new(Schema {
            any_of: Some(named),
            ..Schema::default()
        }))),
        ..Schema::default()
    })));
    SchemaRef::Inline(Box::new(Schema {
        one_of: Some(branches),
        ..Schema::default()
    }))
}
