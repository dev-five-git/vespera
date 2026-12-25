//! What the checks of `request_view` read off a documented type, its fields and
//! its variants: their serde keys and documented types. The checks ask for most
//! keys of every member, several times over, so each attribute list is parsed
//! once, here. A sidecar of `request_view`.

use crate::gather::Gather as _;
use std::{ops::Deref, rc::Rc};

use super::super::{
    garde_rules::refuses_none,
    schema_attrs::{SchemaValueType, extract_schema_constraints},
    serde_attrs::{SerdeKeys, SerdeSide},
    struct_schema::{flattened_member, read_in_place},
};
use super::flat_keys::{FlatRead, enum_read, struct_read};

/// A struct or enum (the only items that read keys).
pub(super) struct ItemFacts<'a> {
    pub(super) keys: SerdeKeys,
    /// `#[schema(value_type = T)]` on the container.
    pub(super) value_type: Option<SchemaValueType>,
    pub(super) attrs: &'a [syn::Attribute],
    pub(super) generics: &'a syn::Generics,
    pub(super) members: Members<'a>,
}

pub(super) enum Members<'a> {
    Struct {
        fields: &'a syn::Fields,
        facts: Vec<FieldFacts<'a>>,
    },
    Enum(Vec<VariantFacts<'a>>),
}

impl<'a> Members<'a> {
    fn of_struct(item: &'a syn::ItemStruct, plain: &Rc<FieldAttrs>) -> Self {
        Self::Struct {
            fields: &item.fields,
            facts: FieldFacts::all_of(&item.fields, plain),
        }
    }

    fn of_enum(item: &'a syn::ItemEnum, plain: &Rc<FieldAttrs>) -> Self {
        let variants = item.variants.iter().map(|variant| VariantFacts {
            variant,
            keys: SerdeKeys::of(&variant.attrs),
            fields: FieldFacts::all_of(&variant.fields, plain),
        });
        Self::Enum(variants.into_list())
    }
}

pub(super) struct VariantFacts<'a> {
    pub(super) variant: &'a syn::Variant,
    pub(super) keys: SerdeKeys,
    pub(super) fields: Vec<FieldFacts<'a>>,
}

pub(super) struct FieldFacts<'a> {
    pub(super) field: &'a syn::Field,
    attrs: Rc<FieldAttrs>,
}

/// What a field's attributes say.
#[derive(Default)]
pub(super) struct FieldAttrs {
    pub(super) keys: SerdeKeys,
    /// `#[schema(value_type = T)]`.
    pub(super) value_type: Option<SchemaValueType>,
    /// `#[schema(any)]`.
    pub(super) any: bool,
    /// `#[garde(required)]` on an `Option` ([`refuses_none`]).
    pub(super) refuses_none: bool,
}

impl Deref for FieldFacts<'_> {
    type Target = FieldAttrs;

    fn deref(&self) -> &FieldAttrs {
        &self.attrs
    }
}

impl<'a> FieldFacts<'a> {
    /// The facts of `fields`. The facts of every type of a document are held
    /// at once and most fields have no attribute: those share `plain`.
    fn all_of(fields: &'a syn::Fields, plain: &Rc<FieldAttrs>) -> Vec<Self> {
        fields
            .iter()
            .map(|field| {
                let attrs = if field.attrs.is_empty() {
                    Rc::clone(plain)
                } else {
                    let constraints = extract_schema_constraints(&field.attrs);
                    Rc::new(FieldAttrs {
                        keys: SerdeKeys::of(&field.attrs),
                        any: constraints.is_any(),
                        value_type: constraints.value_type,
                        refuses_none: refuses_none(field),
                    })
                };
                Self { field, attrs }
            })
            .into_list()
    }

    /// Whether serde reads the field on input: a field skipped there (`skip`,
    /// or `skip_deserializing`) takes no keys from the buffer, so a flattened
    /// one neither makes its struct a map nor leaves keys for a later map.
    pub(super) fn read_on_input(&self) -> bool {
        !self.keys.skip.skipped_on(SerdeSide::Deserialize)
    }

    /// The type a flattened field is documented through and whether it is an
    /// `Option` ([`flattened_member`]).
    pub(super) fn member(&self) -> (&syn::Type, bool) {
        flattened_member(self.field, self.value_type.as_ref())
    }
}

impl<'a> ItemFacts<'a> {
    /// The facts of `item`; `None` for an item that reads no keys.
    pub(super) fn of(item: &'a syn::Item) -> Option<Self> {
        let plain = Rc::default();
        let (attrs, generics, members) = match item {
            syn::Item::Struct(it) => (&it.attrs, &it.generics, Members::of_struct(it, &plain)),
            syn::Item::Enum(it) => (&it.attrs, &it.generics, Members::of_enum(it, &plain)),
            _ => return None,
        };
        Some(Self {
            keys: SerdeKeys::of(attrs),
            value_type: extract_schema_constraints(attrs).value_type,
            attrs,
            generics,
            members,
        })
    }

    /// The type the container is documented as on `side` instead of its own
    /// fields / variants (`wire_override::container_override_type`).
    pub(super) fn container_override(&self, side: SerdeSide) -> Option<&syn::Type> {
        self.value_type
            .as_ref()
            .map_or_else(|| self.keys.conversion(side), |ty| Some(&ty.0))
    }

    /// The type serde reads in place of the item, if it is another one.
    pub(super) fn read_in_place(&self) -> Option<&syn::Type> {
        let fields = match &self.members {
            Members::Struct { fields, .. } => Some(*fields),
            Members::Enum(_) => None,
        };
        read_in_place(&self.keys, fields)
    }

    /// The flattened members of a named struct serde reads on input.
    pub(super) fn flattened(&self) -> impl Iterator<Item = &FieldFacts<'a>> {
        let named = match &self.members {
            Members::Struct {
                fields: syn::Fields::Named(_),
                facts,
            } => facts.as_slice(),
            _ => &[],
        };
        named
            .iter()
            .filter(|field| field.keys.flatten && field.read_on_input())
    }

    /// How serde reads the item when it is flattened (`flat_keys::flat_read`).
    pub(super) fn read(&self) -> FlatRead<'a> {
        match &self.members {
            Members::Struct { fields, facts } => struct_read(
                fields,
                self.keys.transparent,
                facts.iter().map(|facts| {
                    (
                        facts.field,
                        facts.read_on_input(),
                        facts.read_on_input() && facts.keys.flatten,
                    )
                }),
            ),
            Members::Enum(variants) => enum_read(
                &self.keys.enum_repr(),
                variants.iter().any(|variant| variant.keys.untagged),
            ),
        }
    }
}
