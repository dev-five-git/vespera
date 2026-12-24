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

use crate::gather::Gather as _;
use crate::gather::entry;
use std::collections::BTreeSet;

use vespera_core::schema::{Schema, SchemaRef, SchemaType};

/// A later taker's relaxed requirement for an OPTIONAL enum in the open view
/// (R96-P3-L1): the enum takes one listed key (its `None` on a failing payload
/// still takes it), so each `required` listed key K needs another listed key
/// in the body too (the enum takes that one, K stays for the taker). A body
/// holding only K is refused; a body with no listed key is refused by the
/// taker's own requirement. Kept outside the `lenient` wrap, which would
/// accept every body.
pub(super) fn needs_another_key(
    listed: &[(String, SchemaRef)],
    required: &BTreeSet<String>,
) -> SchemaRef {
    let all_of = listed
        .iter()
        .filter(|(key, _)| required.contains(key))
        .map(|(key, _)| {
            let missing = SchemaRef::Inline(Box::new(Schema {
                not: Some(SchemaRef::Inline(Box::new(Schema {
                    required: Some(vec![key.clone()]),
                    ..Schema::default()
                }))),
                ..Schema::default()
            }));
            let others: Vec<SchemaRef> = listed
                .iter()
                .filter(|(other, _)| other != key)
                .map(|(other, _)| {
                    SchemaRef::Inline(Box::new(Schema {
                        required: Some(vec![other.clone()]),
                        ..Schema::default()
                    }))
                })
                .into_list();
            if others.is_empty() {
                missing
            } else {
                SchemaRef::Inline(Box::new(Schema {
                    any_of: Some(vec![
                        missing,
                        SchemaRef::Inline(Box::new(Schema {
                            any_of: Some(others),
                            ..Schema::default()
                        })),
                    ]),
                    ..Schema::default()
                }))
            }
        })
        .into_list();
    SchemaRef::Inline(Box::new(Schema {
        all_of: Some(all_of),
        ..Schema::default()
    }))
}

/// `schema` with exactly one of its `listed` keys when `enforce` (an optional
/// enum under the outer deny) and it lists some; otherwise `schema` as it is.
/// When a later taker REQUIRES one of the listed keys (`required`), the
/// relaxed form of [`exactly_one_key_relaxed`] applies (R96-P3-L1).
pub(super) fn exclusive_enum(
    schema: SchemaRef,
    listed: &[(String, SchemaRef)],
    enforce: bool,
    required: &BTreeSet<String>,
) -> SchemaRef {
    if !enforce || listed.is_empty() {
        schema
    } else if listed.iter().any(|(key, _)| required.contains(key)) {
        exactly_one_key_relaxed(listed, required)
    } else {
        exactly_one_key(listed)
    }
}

/// The request view of an optional externally tagged enum under the outer deny
/// when a later non-optional taker REQUIRES some of its `listed` keys
/// (`required`, R96-P3-L1). serde takes ONE listed key for the enum (the first
/// buffered one, whatever its payload does) and the taker takes a required key
/// from the buffer. So a body is accepted when it holds exactly one listed key
/// that is not required (the enum takes it), or a required key with exactly one
/// other listed key (the enum takes the other one, the taker the required key),
/// or no listed key at all (the taker's own check refuses it). A body with just
/// a required key is refused. The order serde picks in is not modelled: a body
/// with a required key and another one is accepted (the over-approximation the
/// relaxed branches of `shadow::relax_required` make too).
pub(super) fn exactly_one_key_relaxed(
    keys: &[(String, SchemaRef)],
    required: &BTreeSet<String>,
) -> SchemaRef {
    let mut branches = Vec::new();
    for (key, payload) in keys {
        if required.contains(key) {
            for other in keys.iter().filter(|(other, _)| other != key) {
                branches.push(exclusive_branch(
                    &[(key.clone(), payload.clone()), other.clone()],
                    keys,
                ));
            }
        } else {
            branches.push(exclusive_branch(&[(key.clone(), payload.clone())], keys));
        }
    }
    branches.push(exclusive_branch(&[], keys));
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(branches),
        ..Schema::default()
    }))
}

/// An object holding exactly the `taken` keys (each required, with its payload)
/// and none of the other `keys`.
fn exclusive_branch(taken: &[(String, SchemaRef)], keys: &[(String, SchemaRef)]) -> SchemaRef {
    let others: Vec<SchemaRef> = keys
        .iter()
        .filter(|(key, _)| !taken.iter().any(|(taken, _)| taken == key))
        .map(|(key, _)| {
            SchemaRef::Inline(Box::new(Schema {
                required: Some(vec![key.clone()]),
                ..Schema::default()
            }))
        })
        .into_list();
    SchemaRef::Inline(Box::new(Schema {
        schema_type: Some(SchemaType::Object),
        properties: (!taken.is_empty()).then(|| taken.iter().cloned().collect()),
        required: (!taken.is_empty()).then(|| taken.iter().map(|(key, _)| key.clone()).into_list()),
        not: (!others.is_empty()).then(|| {
            SchemaRef::Inline(Box::new(Schema {
                any_of: Some(others),
                ..Schema::default()
            }))
        }),
        ..Schema::default()
    }))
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
                properties: Some(entry(key.clone(), payload.clone())),
                required: Some(vec![key.clone()]),
                ..Schema::default()
            }))
        })
        .into_list();
    let named = keys
        .iter()
        .map(|(key, _)| {
            SchemaRef::Inline(Box::new(Schema {
                required: Some(vec![key.clone()]),
                ..Schema::default()
            }))
        })
        .into_list();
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
