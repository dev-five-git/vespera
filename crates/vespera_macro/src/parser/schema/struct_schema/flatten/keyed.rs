//! The request view of an OPTIONAL flattened externally tagged enum under the
//! outer `deny_unknown_fields` (sidecar of `flatten`).
//!
//! serde takes ONE variant key of the enum and leaves every other key of the
//! buffer to the outer struct, which rejects it. serde takes a variant's entry
//! before it parses that variant's payload, so a failing payload claims its
//! key and the `Option` is `None` with that key consumed (the object is
//! accepted). Only a body with no variant key at all leaves the buffer
//! unchanged, and then the outer deny rejects its keys. The variant payloads
//! stay lenient; what must stay exclusive is the key count: zero keys or one,
//! never two. A lenient `anyOf [oneOf [..], {}]` would accept every key
//! combination through its `{}` branch.

use std::collections::BTreeMap;

use vespera_core::schema::{Schema, SchemaRef, SchemaType};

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
