//! Schema combinators of the `#[serde(flatten)]` merge (sidecar of
//! `flatten`): `allOf` / `anyOf` / `oneOf` shapes the request and response
//! views are built from.

use vespera_core::schema::{Schema, SchemaRef};

/// `allOf: [first, second]` — a value both schemas accept.
pub(super) fn both(first: SchemaRef, second: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        all_of: Some(vec![first, second]),
        ..Schema::default()
    }))
}

/// `anyOf: [first, second]` — a value one of the schemas accepts.
pub(super) fn either(first: SchemaRef, second: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![first, second]),
        ..Schema::default()
    }))
}

/// Turns the `oneOf` branches of an inline `schema` into `anyOf` ones (a
/// schema without `oneOf` is left as it is).
pub(super) fn any_of_branches(schema: &mut SchemaRef) {
    if let SchemaRef::Inline(inline) = schema
        && inline.any_of.is_none()
    {
        inline.any_of = inline.one_of.take();
    }
}

/// `anyOf: [schema, {}]` — documents `schema` without rejecting anything
/// (a flattened `Option` is `None` when its value fails).
pub(super) fn lenient(schema: SchemaRef) -> SchemaRef {
    SchemaRef::Inline(Box::new(Schema {
        any_of: Some(vec![schema, SchemaRef::Inline(Box::default())]),
        ..Schema::default()
    }))
}
