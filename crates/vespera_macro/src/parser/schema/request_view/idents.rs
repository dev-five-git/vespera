//! The type idents a documented type names: the reference graph
//! `compute_input_names` follows to find the types whose request view differs
//! transitively. A sidecar of `request_view`.

use std::collections::BTreeSet;

use super::super::{
    ident_text::ident_text,
    scoped_ident::lookup_key,
    serde_attrs::{SerdeSide, entity_candidates, entity_schema_path},
};
use super::facts::{FieldFacts, ItemFacts, Members};
use crate::parser::type_groups::strip_type_groups;
use crate::schema_macro::type_utils::option_inner;
use crate::tree_walk::{Node, Reader, walk};

/// Every type ident named by the item's fields (generic arguments included),
/// their `#[schema(value_type = ..)]` types, the entity components of their
/// relations (see [`add_relation_targets`]), and the container's `value_type` /
/// `into` / `from` / `try_from` types. `known` holds every component name.
pub(super) fn referenced_idents(
    item: &ItemFacts<'_>,
    known: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut idents = BTreeSet::new();
    let mut add_fields = |fields: &[FieldFacts<'_>]| {
        for field in fields {
            collect_idents(&field.field.ty, &mut idents);
            add_relation_targets(&field.field.ty, known, &mut idents);
            if let Some(value_type) = &field.value_type {
                collect_idents(&value_type.0, &mut idents);
            }
        }
    };
    match &item.members {
        Members::Struct { facts, .. } => add_fields(facts),
        Members::Enum(variants) => variants.iter().for_each(|v| add_fields(&v.fields)),
    }
    for side in [SerdeSide::Serialize, SerdeSide::Deserialize] {
        if let Some(ty) = item.container_override(side) {
            collect_idents(ty, &mut idents);
        }
    }
    idents
}

pub(super) fn collect_idents(ty: &syn::Type, idents: &mut BTreeSet<String>) {
    struct Visitor<'a>(&'a mut BTreeSet<String>);
    impl Reader<'_> for Visitor<'_> {
        /// Every path's type ident: a module-qualified type (`b::Foo`) as its
        /// registry key instead of the bare ident, so it resolves to the
        /// declaration its path names. Its module segments (`b`, `crate`) name
        /// no type and are not inserted, nor is another crate's type (`::b::Foo`).
        fn read(&mut self, node: Node<'_>) {
            if let Node::Path(path) = node
                && path.leading_colon.is_none()
                && let Some(last) = path.segments.last()
            {
                self.0
                    .insert(lookup_key(path).unwrap_or_else(|| ident_text(&last.ident)));
            }
            walk(self, node);
        }
    }
    Visitor(idents).read(Node::Type(ty));
}

/// The component a `HasOne` / `BelongsTo` / `HasMany` field documents its
/// `<module>::Entity` as: the first candidate that is a known component (see
/// `entity_target`, which emits the same `$ref`). The request view of the type
/// with that relation differs when its target's does (the target's input is
/// referenced from the parent's request view). Other candidates are not
/// referenced: `$ref` never names them.
fn add_relation_targets(ty: &syn::Type, known: &BTreeSet<String>, idents: &mut BTreeSet<String>) {
    if let syn::Type::Path(type_path) = strip_type_groups(ty)
        && let Some(segment) = type_path.path.segments.last()
        && matches!(
            ident_text(&segment.ident).as_str(),
            "HasOne" | "BelongsTo" | "HasMany"
        )
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(entity)) = args.args.first()
    {
        let entity = option_inner(entity).unwrap_or(entity);
        // A renamed `<module>::Schema` is documented through its module-scoped
        // key (see `relation_target`), so that key is a referenced ident too.
        if let Some(key) = entity_schema_path(entity).as_ref().and_then(lookup_key) {
            idents.insert(key);
        }
        if let Some(target) = entity_candidates(entity)
            .and_then(|names| names.into_iter().find(|name| known.contains(name)))
        {
            idents.insert(target);
        }
    }
}
