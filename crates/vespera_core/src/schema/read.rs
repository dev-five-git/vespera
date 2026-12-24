//! How a schema is read: any keyword order, a boolean schema, the OpenAPI 3.0
//! spellings. A [`SchemaSlot`] is one place of it for the reader of
//! [`record`](crate::record).

use super::write::NullAdmission;
use super::{AdditionalProperties, Reference, Schema, SchemaRef, SchemaType};
use crate::record::{Field, Fill, Named as _, Rule, Slot, View, duplicate};
use serde_core::{
    Deserialize, Deserializer,
    de::{Error as DeError, IgnoredAny, MapAccess, SeqAccess, Visitor},
};

/// A value of a schema that is read by its JSON type.
pub enum SchemaSlot<'a> {
    /// A schema or a reference to one.
    Any(&'a mut SchemaRef),
    /// The same, a reference kept as a schema that holds only its `ref_path`.
    Object(&'a mut Schema),
    Additional(&'a mut AdditionalProperties),
    /// The `type` keyword.
    Type(&'a mut Option<TypeKeyword>),
    /// `exclusiveMinimum` / `exclusiveMaximum`.
    Bound(&'a mut Option<ExclusiveBound>),
}

impl SchemaSlot<'_> {
    pub(crate) fn read<'de, D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
        // `any`, not `map`: a JSON Schema 2020-12 boolean schema is a bare
        // `true` / `false`, which a map-only request would reject.
        match self {
            Self::Any(schema) => *schema = input.deserialize_any(SchemaRefVisitor)?,
            Self::Object(schema) => {
                *schema = match input.deserialize_any(SchemaRefVisitor)? {
                    SchemaRef::Inline(inline) => *inline,
                    SchemaRef::Ref(reference) => Schema {
                        ref_path: Some(reference.ref_path),
                        ..Schema::default()
                    },
                }
            }
            Self::Additional(value) => {
                *value = input.deserialize_any(AdditionalPropertiesVisitor)?;
            }
            Self::Type(keyword) => *keyword = Option::deserialize(input)?,
            Self::Bound(bound) => *bound = Option::deserialize(input)?,
        }
        Ok(())
    }
}

/// A schema in any position: the object form, or a JSON Schema 2020-12
/// boolean schema (`true` ≡ `{}`, `false` ≡ `{"not": {}}`, as in a
/// `components.schemas` / `$defs` entry).
///
/// Shares [`SchemaRef`]'s field-by-field visitor, so a [`Schema`] and an
/// inline [`SchemaRef`] read every keyword identically (including the
/// OpenAPI 3.0 boolean `exclusiveMinimum` / `exclusiveMaximum`); a pure
/// `{"$ref": ...}` object becomes a schema carrying only `ref_path`.
impl Field for Schema {
    fn blank() -> Self {
        Self::default()
    }

    fn slot(&mut self) -> Slot<'_> {
        Slot::Schema(SchemaSlot::Object(self))
    }

    fn view(&self) -> View<'_> {
        View::Schema(self, self.nullable == Some(true))
    }
}

crate::record::serde!(Schema);

struct SchemaRefVisitor;

impl<'de> Visitor<'de> for SchemaRefVisitor {
    type Value = SchemaRef;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an OpenAPI schema reference or inline schema object")
    }

    /// A boolean schema (OpenAPI 3.1 / JSON Schema 2020-12), stored as its
    /// object equivalent: `true` ≡ `{}` (accepts anything), `false` ≡
    /// `{"not": {}}` (accepts nothing).  It serializes in that object form.
    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
    where
        E: DeError,
    {
        let schema = if value {
            Schema::default()
        } else {
            Schema {
                not: Some(SchemaRef::Inline(Box::default())),
                ..Schema::default()
            }
        };
        Ok(SchemaRef::Inline(Box::new(schema)))
    }

    fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let mut schema = Schema::default();
        let mut pure_ref = true;
        let mut has_inline_fields = false;
        let mut ref_path = None;
        let mut pending = PendingFlags::default();
        // Round 46 (CJ2-L1): a repeated keyword is refused as the derived
        // reads refuse one, instead of keeping the last value silently.
        // `$ref` is exempt (keep-latest, see below); unknown and `x-*` keys
        // are ignored whether repeated or not.
        // One bit per keyword already read.
        let mut seen = 0_u64;

        while let Some(key) = access.next_key::<SchemaField>()? {
            if !matches!(
                key,
                SchemaField::RefPath | SchemaField::Extension | SchemaField::Unknown
            ) {
                let bit = 1 << key as u32;
                if seen & bit != 0 {
                    return Err(duplicate(SchemaField::KEYWORDS[key as usize]));
                }
                seen |= bit;
            }
            match key {
                // Only the FIRST `$ref`, seen before any inline field, can still
                // make this a pure reference.  A repeated `$ref` (or one that
                // follows an inline field) falls through to the generic arm,
                // which stores it on the inline schema like any other field.
                // A JSON `null` is absent, as in the generic arm: it leaves no
                // reference, whichever key order the object was written in.
                SchemaField::RefPath if pure_ref && ref_path.is_none() && !has_inline_fields => {
                    access.next_value_seed(Fill::plain(ref_path.slot()))?;
                }
                // `_` (not a binding): a binding pattern on its own line gets
                // no coverage region on current rustc.
                // Dropped like an unknown key, but it leaves `pure_ref` alone:
                // `{"$ref": .., "x-foo": 1}` still loads as a reference.
                SchemaField::Extension => {
                    let _ = access.next_value::<IgnoredAny>()?;
                }
                _ => {
                    if let Some(path) = ref_path.take() {
                        schema.ref_path = Some(path);
                    }
                    pure_ref = false;
                    has_inline_fields = true;
                    match keyword(key, &mut schema, &mut pending) {
                        Some((slot, rule)) => access.next_value_seed(Fill {
                            slot,
                            rule,
                            strict: false,
                        })?,
                        None => _ = access.next_value::<IgnoredAny>()?,
                    }
                }
            }
        }

        if pure_ref && let Some(path) = ref_path {
            return Ok(SchemaRef::Ref(Reference::new(path)));
        }
        pending.finish(&mut schema);
        Ok(SchemaRef::Inline(Box::new(schema)))
    }
}

/// Keywords whose final value depends on keys that may come later in the
/// object, resolved once the whole object was read.
#[derive(Default)]
struct PendingFlags {
    types: Option<TypeKeyword>,
    /// An explicit (OpenAPI 3.0) `nullable`.
    nullable: Option<bool>,
    exclusive_minimum: Option<ExclusiveBound>,
    exclusive_maximum: Option<ExclusiveBound>,
}

impl PendingFlags {
    fn finish(self, schema: &mut Schema) {
        // The `type` array named `"null"`.
        let type_nullable = self.types.is_some_and(|types| types.nullable);
        schema.schema_type = self.types.map(|types| types.schema_type);
        // A `"null"` in the `type` array admits `null` only when no sibling
        // keyword rejects it: `{type:[T,"null"], enum:[a,b]}` and
        // `{type:[T,"null"], allOf:[..]}` both reject `null`, while a
        // `oneOf` / `anyOf` with a `{type:null}` branch or a `not` of a
        // non-null schema admits it (`Schema::composition_null_admission`).  Mapping those
        // to `nullable` would widen them on re-serialization (`null` appended
        // to the enum / an `anyOf [.., {type:null}]` wrapper), so the type
        // array's `null` is dropped there instead — the same accepted set.
        // A `$ref` (a sibling `$ref`, or one in `allOf` / `oneOf` / `not`) is
        // not resolvable here, so whether it admits `null` is unknown.  Such a
        // `type` array is re-expressed as the equivalent `anyOf: [{type: T},
        // {type: null}]` (`type_array_as_any_of`): the `$ref` stays ANDed with
        // `T` or `null`, exactly as the loaded document says.  Narrowing it to
        // `type: T` could drop a `null` the document accepts.
        let type_kept = type_nullable
            && (schema.ref_path.is_some()
                || (schema.composition_mentions_ref()
                    && schema.composition_null_admission() != NullAdmission::Admits));
        if type_kept {
            type_array_as_any_of(schema);
        }
        // Otherwise the type array's `null` is kept only when no sibling
        // keyword rejects it (`{type:[T,"null"], enum:[a,b]}` or
        // `{type:[T,"null"], allOf:[{type:T}]}` reject `null`; a `oneOf` /
        // `anyOf` with a `{type:null}` branch admits it).  Mapping the rejecting
        // cases to `nullable` would widen them on re-serialization (`null`
        // appended to the enum / an `anyOf [.., {type:null}]` wrapper), so the
        // `null` is dropped there instead, the same accepted set.
        // An explicit 3.0 `nullable` keeps its widening meaning on purpose:
        // 3.0.3 narrowed it (no effect without an explicit `type`, and an
        // `enum` without `null` still rejects `null`), but 3.0.0-3.0.2 and
        // common generators read `{type, nullable: true, enum: [..]}` as a
        // nullable enum, which is also what `Schema::nullable` means for
        // vespera's own `Option<T>`.  Narrowing would make such documents
        // reject `null` they were written to accept.
        let type_admits_null = type_nullable
            && !type_kept
            && schema
                .r#enum
                .as_ref()
                .is_none_or(|values| values.contains(&serde_json::Value::Null))
            && schema.composition_null_admission() == NullAdmission::Admits;
        schema.nullable = if type_admits_null {
            Some(true)
        } else {
            self.nullable
        };
        schema.exclusive_minimum =
            ExclusiveBound::resolve(self.exclusive_minimum, &mut schema.minimum);
        schema.exclusive_maximum =
            ExclusiveBound::resolve(self.exclusive_maximum, &mut schema.maximum);
        // An explicit 3.0 `nullable` next to a `$ref` that also carries a
        // `type` or an `anyOf` has no flat serializable form (the nullable
        // `$ref` itself becomes the `anyOf`), so the widening is spelled out
        // here as `anyOf: [<schema>, {type: null}]` — the shape serialization
        // emits for every other nullable composition.
        if schema.nullable == Some(true)
            && schema.ref_path.is_some()
            && (schema.schema_type.is_some() || schema.any_of.is_some())
        {
            schema.nullable = None;
            let inner = std::mem::take(schema);
            let null = Schema {
                schema_type: Some(SchemaType::Null),
                ..Schema::default()
            };
            schema.any_of = Some(vec![
                SchemaRef::Inline(Box::new(inner)),
                SchemaRef::Inline(Box::new(null)),
            ]);
        }
    }
}

/// `exclusiveMinimum` / `exclusiveMaximum`: the OpenAPI 3.1 number, or the
/// OpenAPI 3.0 boolean modifier of `minimum` / `maximum`.
#[derive(Clone, Copy)]
pub enum ExclusiveBound {
    /// OpenAPI 3.0: `true` makes the sibling `minimum` / `maximum` exclusive.
    Flag(bool),
    /// OpenAPI 3.1: the exclusive bound itself.
    Value(f64),
}

impl ExclusiveBound {
    /// The 3.1 exclusive bound.  A 3.0 `true` moves the inclusive `bound`
    /// (`minimum` / `maximum`) into it; a 3.0 `false` is the default and
    /// leaves `bound` inclusive.
    fn resolve(this: Option<Self>, bound: &mut Option<f64>) -> Option<f64> {
        match this? {
            Self::Value(value) => Some(value),
            Self::Flag(true) => bound.take(),
            Self::Flag(false) => None,
        }
    }
}

impl<'de> Deserialize<'de> for ExclusiveBound {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_any(ExclusiveBoundVisitor)
    }
}

struct ExclusiveBoundVisitor;

impl Visitor<'_> for ExclusiveBoundVisitor {
    type Value = ExclusiveBound;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a number or (OpenAPI 3.0) a boolean")
    }

    fn visit_bool<E: DeError>(self, value: bool) -> Result<Self::Value, E> {
        Ok(ExclusiveBound::Flag(value))
    }

    fn visit_f64<E: DeError>(self, value: f64) -> Result<Self::Value, E> {
        Ok(ExclusiveBound::Value(value))
    }

    #[allow(clippy::cast_precision_loss)] // same conversion serde's own f64 visitor applies
    fn visit_i64<E: DeError>(self, value: i64) -> Result<Self::Value, E> {
        Ok(ExclusiveBound::Value(value as f64))
    }

    #[allow(clippy::cast_precision_loss)] // same conversion serde's own f64 visitor applies
    fn visit_u64<E: DeError>(self, value: u64) -> Result<Self::Value, E> {
        Ok(ExclusiveBound::Value(value as f64))
    }
}

/// Declares [`SchemaField`], one variant per keyword a [`Schema`] is read
/// from.  `KEYWORDS` holds their names at the variant's own number.
macro_rules! schema_fields {
    ($($variant:ident = $keyword:literal,)+) => {
        #[derive(Clone, Copy)]
        enum SchemaField {
            $($variant,)+
            /// An `x-*` specification extension: dropped on load, and (unlike
            /// a keyword) it does not turn a `$ref` object into an inline
            /// schema.
            Extension,
            Unknown,
        }

        impl SchemaField {
            const KEYWORDS: &[&str] = &[$($keyword),+];

            fn of(name: &str) -> Self {
                match name {
                    $($keyword => Self::$variant,)+
                    _ if name.starts_with("x-") => Self::Extension,
                    _ => Self::Unknown,
                }
            }
        }
    };
}

schema_fields! {
    RefPath = "$ref",
    Type = "type",
    Format = "format",
    Title = "title",
    Description = "description",
    Default = "default",
    Example = "example",
    Examples = "examples",
    Minimum = "minimum",
    Maximum = "maximum",
    ExclusiveMinimum = "exclusiveMinimum",
    ExclusiveMaximum = "exclusiveMaximum",
    MultipleOf = "multipleOf",
    MinLength = "minLength",
    MaxLength = "maxLength",
    Pattern = "pattern",
    Items = "items",
    PrefixItems = "prefixItems",
    MinItems = "minItems",
    MaxItems = "maxItems",
    UniqueItems = "uniqueItems",
    Properties = "properties",
    Required = "required",
    AdditionalProperties = "additionalProperties",
    MinProperties = "minProperties",
    MaxProperties = "maxProperties",
    PropertyNames = "propertyNames",
    Enum = "enum",
    AllOf = "allOf",
    AnyOf = "anyOf",
    OneOf = "oneOf",
    Not = "not",
    Discriminator = "discriminator",
    Nullable = "nullable",
    ReadOnly = "readOnly",
    WriteOnly = "writeOnly",
    Deprecated = "deprecated",
    ExternalDocs = "externalDocs",
    Defs = "$defs",
    DynamicAnchor = "$dynamicAnchor",
    DynamicRef = "$dynamicRef",
}

impl<'de> Deserialize<'de> for SchemaField {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_identifier(SchemaFieldVisitor)
    }
}

struct SchemaFieldVisitor;

impl Visitor<'_> for SchemaFieldVisitor {
    type Value = SchemaField;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON Schema field name")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: DeError,
    {
        Ok(SchemaField::of(value))
    }
}

/// Where the value of `field` goes and how it is read; `None` for a key that is
/// no keyword. A JSON `null` is absent (as for every typed keyword) but for a
/// `default` / `example`; those and the items of `enum` / `examples` refuse a
/// repeated key at every depth.
fn keyword<'a>(
    field: SchemaField,
    schema: &'a mut Schema,
    pending: &'a mut PendingFlags,
) -> Option<(Slot<'a>, Rule)> {
    let slot = match field {
        SchemaField::RefPath => {
            // The one keyword that may come again: the last one counts, a
            // `null` too.
            schema.ref_path = None;
            schema.ref_path.slot()
        }
        SchemaField::Type => Slot::Schema(SchemaSlot::Type(&mut pending.types)),
        SchemaField::Format => schema.format.slot(),
        SchemaField::Title => schema.title.slot(),
        SchemaField::Description => schema.description.slot(),
        SchemaField::Default => return Some((schema.default.slot(), Rule::Strict)),
        SchemaField::Example => return Some((schema.example.slot(), Rule::Strict)),
        SchemaField::Examples => return Some((schema.examples.slot(), Rule::StrictItems)),
        SchemaField::Minimum => schema.minimum.slot(),
        SchemaField::Maximum => schema.maximum.slot(),
        SchemaField::ExclusiveMinimum => {
            Slot::Schema(SchemaSlot::Bound(&mut pending.exclusive_minimum))
        }
        SchemaField::ExclusiveMaximum => {
            Slot::Schema(SchemaSlot::Bound(&mut pending.exclusive_maximum))
        }
        SchemaField::MultipleOf => schema.multiple_of.slot(),
        SchemaField::MinLength => schema.min_length.slot(),
        SchemaField::MaxLength => schema.max_length.slot(),
        SchemaField::Pattern => schema.pattern.slot(),
        SchemaField::Items => schema.items.slot(),
        SchemaField::PrefixItems => schema.prefix_items.slot(),
        SchemaField::MinItems => schema.min_items.slot(),
        SchemaField::MaxItems => schema.max_items.slot(),
        SchemaField::UniqueItems => schema.unique_items.slot(),
        SchemaField::Properties => return Some((schema.properties.slot(), Rule::Once)),
        SchemaField::Required => schema.required.slot(),
        SchemaField::AdditionalProperties => schema.additional_properties.slot(),
        SchemaField::MinProperties => schema.min_properties.slot(),
        SchemaField::MaxProperties => schema.max_properties.slot(),
        SchemaField::PropertyNames => schema.property_names.slot(),
        SchemaField::Enum => return Some((schema.r#enum.slot(), Rule::StrictItems)),
        SchemaField::AllOf => schema.all_of.slot(),
        SchemaField::AnyOf => schema.any_of.slot(),
        SchemaField::OneOf => schema.one_of.slot(),
        SchemaField::Not => schema.not.slot(),
        SchemaField::Discriminator => schema.discriminator.slot(),
        SchemaField::Nullable => pending.nullable.slot(),
        SchemaField::ReadOnly => schema.read_only.slot(),
        SchemaField::WriteOnly => schema.write_only.slot(),
        SchemaField::Deprecated => schema.deprecated.slot(),
        SchemaField::ExternalDocs => schema.external_docs.slot(),
        SchemaField::Defs => return Some((schema.defs.slot(), Rule::Once)),
        SchemaField::DynamicAnchor => schema.dynamic_anchor.slot(),
        SchemaField::DynamicRef => schema.dynamic_ref.slot(),
        SchemaField::Unknown | SchemaField::Extension => return None,
    };
    Some((slot, Rule::Plain))
}

/// Re-expresses the `type: T` of a loaded `type: [T, "null"]` as the
/// equivalent `anyOf: [{type: T}, {type: null}]`, for a schema whose `$ref`
/// keeps the `null` from being provable.  With no `anyOf` yet the choice is
/// set on the schema itself; an existing `anyOf` is left alone and the choice
/// goes into an `allOf` member instead (both are ANDed with the schema).
/// `type` is always `Some` here: a `type` array naming `null` with no other
/// type collapses to `type: "null"` before this runs.
fn type_array_as_any_of(schema: &mut Schema) {
    let typed = Schema {
        schema_type: schema.schema_type.take(),
        ..Schema::default()
    };
    let null = Schema {
        schema_type: Some(SchemaType::Null),
        ..Schema::default()
    };
    let choice = vec![
        SchemaRef::Inline(Box::new(typed)),
        SchemaRef::Inline(Box::new(null)),
    ];
    if schema.any_of.is_none() {
        schema.any_of = Some(choice);
    } else {
        schema
            .all_of
            .get_or_insert_with(Vec::new)
            .push(SchemaRef::Inline(Box::new(Schema {
                any_of: Some(choice),
                ..Schema::default()
            })));
    }
}

struct AdditionalPropertiesVisitor;

impl<'de> Visitor<'de> for AdditionalPropertiesVisitor {
    type Value = AdditionalProperties;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a boolean or an OpenAPI schema reference or inline schema object")
    }

    fn visit_bool<E: DeError>(self, value: bool) -> Result<Self::Value, E> {
        Ok(AdditionalProperties::Bool(value))
    }

    fn visit_map<M: MapAccess<'de>>(self, access: M) -> Result<Self::Value, M::Error> {
        SchemaRefVisitor
            .visit_map(access)
            .map(AdditionalProperties::Schema)
    }
}

/// The `type` keyword as written, one name or an array of names, folded into
/// what a [`Schema`] holds.
#[derive(Clone, Copy)]
pub struct TypeKeyword {
    schema_type: SchemaType,
    /// The array named `"null"` next to another type (`type: [T, "null"]`).
    nullable: bool,
}

impl<'de> Deserialize<'de> for TypeKeyword {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_any(TypeVisitor)
    }
}

/// The schema type named by `value`, or `None` for an unknown name.
fn parse_type_name(value: &str) -> Option<SchemaType> {
    let mut schema_type = SchemaType::Null;
    let names = schema_type.names();
    schema_type.set(names.iter().position(|name| *name == value)?);
    Some(schema_type)
}

/// One type name inside a `type` array. A bad name fails with the expected
/// shape and the offending value (serde's untagged derive would report only
/// "did not match any variant").
struct SchemaTypeName(SchemaType);

struct NameVisitor;

impl Visitor<'_> for NameVisitor {
    type Value = SchemaTypeName;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON Schema type name")
    }

    fn visit_str<E: DeError>(self, value: &str) -> Result<Self::Value, E> {
        parse_type_name(value)
            .map(SchemaTypeName)
            .ok_or_else(|| E::invalid_value(serde_core::de::Unexpected::Str(value), &self))
    }
}

impl<'de> Deserialize<'de> for SchemaTypeName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NameVisitor)
    }
}

struct TypeVisitor;

impl<'de> Visitor<'de> for TypeVisitor {
    type Value = TypeKeyword;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON Schema type name or an array of type names")
    }

    fn visit_str<E: DeError>(self, value: &str) -> Result<Self::Value, E> {
        parse_type_name(value)
            .map(|schema_type| TypeKeyword {
                schema_type,
                nullable: false,
            })
            .ok_or_else(|| E::invalid_value(serde_core::de::Unexpected::Str(value), &self))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut named = None;
        let mut null = false;
        let mut conflict = false;
        while let Some(SchemaTypeName(next)) = seq.next_element()? {
            if next == SchemaType::Null {
                null = true;
            } else {
                conflict |= named.is_some_and(|current| current != next);
                named = Some(next);
            }
        }
        // Refused after the whole array was read, so a bad name later in it is
        // still the error reported.
        if conflict {
            return Err(DeError::custom(
                "OpenAPI schema `type` arrays with multiple non-null types are not representable; use anyOf/oneOf instead",
            ));
        }
        match (named, null) {
            (Some(schema_type), nullable) => Ok(TypeKeyword {
                schema_type,
                nullable,
            }),
            // `["null"]` (or `["null","null"]`) is the singular `type: "null"`:
            // as "no type, nullable" it would re-serialize to `{}`, silently
            // dropping the null constraint.
            (None, true) => Ok(TypeKeyword {
                schema_type: SchemaType::Null,
                nullable: false,
            }),
            // 2020-12 (OpenAPI 3.1) gives the `type` array `minItems: 1`; an
            // empty one would otherwise collapse to an unconstrained schema.
            (None, false) => Err(DeError::invalid_length(0, &"at least one type name")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_ref_rejects_non_object_with_descriptive_error() {
        let error = serde_json::from_str::<SchemaRef>("[]").unwrap_err();

        assert!(
            error
                .to_string()
                .contains("an OpenAPI schema reference or inline schema object"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn additional_properties_keeps_booleans_and_nested_schema_errors() {
        let parse = serde_json::from_str::<AdditionalProperties>;
        assert!(matches!(
            parse("true").unwrap(),
            AdditionalProperties::Bool(true)
        ));
        assert!(matches!(
            parse("false").unwrap(),
            AdditionalProperties::Bool(false)
        ));
        assert!(matches!(
            parse(r##"{"$ref":"#/components/schemas/A"}"##).unwrap(),
            AdditionalProperties::Schema(SchemaRef::Ref(_))
        ));
        let error = parse(r#"{"type":["string","integer"]}"#)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("not representable"),
            "unexpected error: {error}"
        );
        let error = parse("[]").unwrap_err().to_string();
        assert!(
            error.contains("a boolean or an OpenAPI schema"),
            "unexpected error: {error}"
        );

        let error = serde_json::from_str::<Schema>(
            r#"{"type":"object","additionalProperties":{"type":["string","integer"]}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("not representable"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn schema_field_rejects_a_non_string_visitor_input() {
        // `serde_json` rejects a numeric key before the visitor sees it, so
        // drive the visitor directly through a u64 deserializer to reach the
        // `Visitor` impl's inherited (non-`visit_str`) entry points.
        let deserializer =
            serde_core::de::value::U64Deserializer::<serde_core::de::value::Error>::new(42);
        let Err(error) = SchemaField::deserialize(deserializer) else {
            panic!("a u64 schema field must be rejected");
        };

        assert!(
            error.to_string().contains("a JSON Schema field name"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn schema_field_rejects_non_string_identifier_with_descriptive_error() {
        let Err(error) = serde_json::from_str::<SchemaField>("42") else {
            panic!("a numeric schema field must be rejected");
        };

        assert!(
            error.to_string().contains("a JSON Schema field name"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn duplicate_ref_keys_produce_inline_schema_and_keep_latest_path() {
        let schema_ref: SchemaRef = serde_json::from_str(
            r##"{"$ref":"#/components/schemas/Old","$ref":"#/components/schemas/New"}"##,
        )
        .unwrap();

        match schema_ref {
            SchemaRef::Inline(schema) => {
                assert_eq!(schema.ref_path.as_deref(), Some("#/components/schemas/New"));
            }
            SchemaRef::Ref(_) => panic!("duplicate $ref keys must not deserialize as a pure ref"),
        }
    }

    #[test]
    fn a_null_after_a_reference_takes_it_back() {
        let schema: Schema =
            serde_json::from_str(r##"{"$ref":"#/components/schemas/Old","$ref":null}"##).unwrap();
        assert_eq!(schema.ref_path, None);
    }

    #[test]
    fn extension_siblings_keep_a_reference_pure() {
        for json in [
            r##"{"$ref":"#/components/schemas/A","x-foo":1}"##,
            r##"{"x-foo":{"nested":true},"$ref":"#/components/schemas/A"}"##,
        ] {
            match serde_json::from_str::<SchemaRef>(json).unwrap() {
                SchemaRef::Ref(reference) => {
                    assert_eq!(reference.ref_path, "#/components/schemas/A");
                }
                SchemaRef::Inline(_) => panic!("an x-* sibling must not make {json} inline"),
            }
        }
    }

    #[test]
    fn keyword_siblings_still_make_a_reference_inline() {
        for json in [
            r##"{"$ref":"#/components/schemas/A","nullable":true}"##,
            r##"{"$ref":"#/components/schemas/A","unknownKeyword":1}"##,
            r##"{"$ref":"#/components/schemas/A","x-foo":1,"description":"d"}"##,
        ] {
            match serde_json::from_str::<SchemaRef>(json).unwrap() {
                SchemaRef::Inline(schema) => {
                    assert_eq!(schema.ref_path.as_deref(), Some("#/components/schemas/A"));
                }
                SchemaRef::Ref(_) => panic!("a keyword sibling must keep {json} inline"),
            }
        }
    }

    #[test]
    fn unknown_schema_field_is_ignored_without_losing_known_fields() {
        let schema_ref: SchemaRef =
            serde_json::from_str(r#"{"unknown":{"nested":[1,2,3]},"title":"Known title"}"#)
                .unwrap();

        match schema_ref {
            SchemaRef::Inline(schema) => {
                assert_eq!(schema.title.as_deref(), Some("Known title"));
            }
            SchemaRef::Ref(_) => panic!("an object with inline fields must deserialize inline"),
        }
    }
}
