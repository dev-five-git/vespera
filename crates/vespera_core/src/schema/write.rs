//! How a schema is written: its keywords in the order of the document, with
//! `nullable` carried by the shape.

use super::{Schema, SchemaRef, SchemaType};
use crate::record::{Field, Parts, View, Write};
use serde_json::Value;

/// The keywords of a schema (see [`Schema::written`]).
pub struct Keywords<'a> {
    schema: &'a Schema,
    nullable: bool,
}

impl Schema {
    /// The keywords this schema is written with, `nullable` in place of
    /// `self.nullable`.
    ///
    /// OpenAPI 3.1 has no `nullable` keyword, so it is carried by the shape:
    /// `type: [T, "null"]`, `anyOf: [{$ref}, {type: null}]` for a reference,
    /// `null` appended to an `enum`, and — for a schema (a `$ref` too) whose
    /// `oneOf` / `allOf` / `not` / `anyOf` would reject `null`, whether or
    /// not it has a `type` (`type: [T, "null"]` cannot override a sibling
    /// composition keyword) — `anyOf: [<schema>, {type: null}]`.  Any other
    /// type-less schema already accepts `null` and is emitted as is.
    #[doc(hidden)]
    #[must_use]
    pub const fn written(&self, nullable: bool) -> Keywords<'_> {
        Keywords {
            schema: self,
            nullable,
        }
    }
}

/// `{type: null}`.
const NULL: (&str, View<'static>) = ("type", View::Text(SchemaType::Null.document_name()));

/// Writes `value` under `key` when it is there.
fn some<T: Field>(write: &mut Write<'_>, key: &str, value: Option<&T>) -> bool {
    value.is_none_or(|value| write(key, value.view()))
}

/// Writes a numeric constraint when there is one.
fn bound(write: &mut Write<'_>, key: &str, value: Option<f64>) -> bool {
    value.is_none_or(|value| write(key, View::Number(value)))
}

/// Schema payload values with the `example` of the schema before them, or with
/// a `null` after them (borrowing, no cloned `Vec`).
struct Values<'a> {
    first: Option<&'a Value>,
    rest: &'a [Value],
    null: bool,
}

impl Parts for Values<'_> {
    fn each(&self, write: &mut Write<'_>) -> bool {
        for value in self.first.into_iter().chain(self.rest) {
            if !write("", View::Json(value)) {
                return false;
            }
        }
        !self.null || write("", View::Null)
    }
}

/// **Keyword order is part of the emitted wire shape** (the generated
/// `openapi.json` and every `insta` snapshot are byte-compared): no statement
/// may migrate between the groups, nor a group between the others.
impl Parts for Keywords<'_> {
    fn each(&self, write: &mut Write<'_>) -> bool {
        let Self { schema, nullable } = *self;
        let nullable_ref = nullable && schema.ref_path.is_some();
        if nullable_ref && schema.any_of.is_some() {
            return write(
                "anyOf",
                View::Invalid(
                    "invalid Schema: nullable `$ref` serializes through anyOf and cannot also carry explicit any_of",
                ),
            );
        }
        // A nullable `$ref` is emitted as `anyOf: [{$ref}, {type:null}]`; a
        // sibling `type` would then describe the SAME node twice and produce
        // ambiguous/invalid output (`anyOf` AND `type` at one level).  Vespera's
        // own `Schema::nullable_reference` always leaves `schema_type` None, so
        // this only fires for a hand-built `Schema` that mixed the two — reject
        // it like the `any_of` case above instead of serializing broken OpenAPI.
        // It runs before the composition wrapper below, so a nullable `$ref`
        // with a `oneOf` / `allOf` / `not` sibling is rejected the same way.
        if nullable_ref && schema.schema_type.is_some() {
            return write(
                "anyOf",
                View::Invalid(
                    "invalid Schema: nullable `$ref` serializes through anyOf and cannot also carry an explicit type; build it via Schema::nullable_reference",
                ),
            );
        }
        // A nullable `$ref` with a sibling `oneOf` / `allOf` / `not` is
        // wrapped too: `anyOf: [{$ref}, {type: null}]` next to the keyword
        // would still reject `null`.  (With an explicit `any_of` it is the
        // error above — there is no slot left for the null branch.)
        if nullable && schema.composition_rejects_null() {
            return write(
                "anyOf",
                View::Array(&[View::Schema(schema, false), View::Object(&NULL)]),
            );
        }
        self.head(nullable_ref, write)
            && bound(write, "minimum", schema.minimum)
            && bound(write, "maximum", schema.maximum)
            && bound(write, "exclusiveMinimum", schema.exclusive_minimum)
            && bound(write, "exclusiveMaximum", schema.exclusive_maximum)
            && bound(write, "multipleOf", schema.multiple_of)
            && some(write, "minLength", schema.min_length.as_ref())
            && some(write, "maxLength", schema.max_length.as_ref())
            && some(write, "pattern", schema.pattern.as_ref())
            && some(write, "items", schema.items.as_ref())
            && some(write, "prefixItems", schema.prefix_items.as_ref())
            && some(write, "minItems", schema.min_items.as_ref())
            && some(write, "maxItems", schema.max_items.as_ref())
            && some(write, "uniqueItems", schema.unique_items.as_ref())
            && self.members(write)
            && self.composition(write)
            && some(write, "readOnly", schema.read_only.as_ref())
            && some(write, "writeOnly", schema.write_only.as_ref())
            && some(write, "deprecated", schema.deprecated.as_ref())
            && some(write, "externalDocs", schema.external_docs.as_ref())
            && some(write, "$defs", schema.defs.as_ref())
            && some(write, "$dynamicAnchor", schema.dynamic_anchor.as_ref())
            && some(write, "$dynamicRef", schema.dynamic_ref.as_ref())
    }
}

impl Keywords<'_> {
    /// `$ref` … `examples`.
    fn head(&self, nullable_ref: bool, write: &mut Write<'_>) -> bool {
        let schema = self.schema;
        self.reference(nullable_ref, write)
            && self.types(write)
            && some(write, "format", schema.format.as_ref())
            && some(write, "title", schema.title.as_ref())
            && some(write, "description", schema.description.as_ref())
            && some(write, "default", schema.default.as_ref())
            && self.examples(write)
    }

    /// `$ref`, a nullable one as a choice.
    fn reference(&self, nullable_ref: bool, write: &mut Write<'_>) -> bool {
        match &self.schema.ref_path {
            Some(path) if nullable_ref => {
                let reference = ("$ref", View::Text(path));
                let either = [View::Object(&reference), View::Object(&NULL)];
                write("anyOf", View::Array(&either))
            }
            path => some(write, "$ref", path.as_ref()),
        }
    }

    /// Nullable scalar → `[T, "null"]`; plain scalar → `T`. A nullable
    /// `null` (e.g. `Option<()>`) stays the single `"null"` (never
    /// `["null","null"]`).
    fn types(&self, write: &mut Write<'_>) -> bool {
        match self.schema.schema_type {
            Some(schema_type) if self.nullable && schema_type != SchemaType::Null => {
                let either = [schema_type.view(), NULL.1];
                write("type", View::Array(&either))
            }
            schema_type => some(write, "type", schema_type.as_ref()),
        }
    }

    /// `examples`, the OpenAPI 3.0 `example` first.
    fn examples(&self, write: &mut Write<'_>) -> bool {
        let Schema {
            example, examples, ..
        } = self.schema;
        if example.is_none() && examples.is_none() {
            return true;
        }
        let values = Values {
            first: example.as_ref(),
            rest: examples.as_deref().unwrap_or_default(),
            null: false,
        };
        write("examples", View::Array(&values))
    }

    /// `properties` … `propertyNames`.
    fn members(&self, write: &mut Write<'_>) -> bool {
        let schema = self.schema;
        let properties = schema.properties.as_ref();
        let required = schema.required.as_ref();
        some(
            write,
            "properties",
            properties.filter(|all| !all.is_empty()),
        ) && some(write, "required", required.filter(|all| !all.is_empty()))
            && some(
                write,
                "additionalProperties",
                schema.additional_properties.as_ref(),
            )
            && some(write, "minProperties", schema.min_properties.as_ref())
            && some(write, "maxProperties", schema.max_properties.as_ref())
            && some(write, "propertyNames", schema.property_names.as_ref())
    }

    /// `enum` … `discriminator`. An `anyOf` never meets the one the head
    /// writes for a nullable `$ref`: [`Parts::each`] refuses the two together.
    fn composition(&self, write: &mut Write<'_>) -> bool {
        let schema = self.schema;
        // A nullable `enum` must name `null` or it still rejects it, whatever
        // `type` says.
        schema.r#enum.as_deref().is_none_or(|values| {
            let values = Values {
                first: None,
                rest: values,
                null: self.nullable && !values.contains(&Value::Null),
            };
            write("enum", View::Array(&values))
        }) && some(write, "allOf", schema.all_of.as_ref())
            && some(write, "anyOf", schema.any_of.as_ref())
            && some(write, "oneOf", schema.one_of.as_ref())
            && some(write, "not", schema.not.as_ref())
            && some(write, "discriminator", schema.discriminator.as_ref())
    }
}

impl Schema {
    /// Whether a composition keyword (`oneOf` / `allOf` / `not`, or an
    /// `anyOf` without a `{type: null}` branch) makes this schema reject
    /// `null` even when it is flagged `nullable`.
    ///
    /// Serialization only (deciding the `anyOf [.., {type: null}]` wrapper,
    /// which is always correct for a nullable schema): deserialization asks
    /// the finer [`Schema::composition_null_admission`].
    pub(super) fn composition_rejects_null(&self) -> bool {
        self.one_of.is_some()
            || self.all_of.is_some()
            || self.not.is_some()
            || self
                .any_of
                .as_deref()
                .is_some_and(|members| !has_null_branch(members))
    }

    /// Whether `null` validates against the composition keywords, as a
    /// three-valued judgement (see [`NullAdmission`]).  Deciding whether a
    /// deserialized `type: [T, "null"]` keeps its `null`: `Admits` keeps it
    /// (as `nullable`).  With no `$ref` in the composition, `Rejects` drops
    /// it; with one, both `Rejects` and `Unknown` (a `$ref` that cannot be
    /// resolved here) keep the type array as the `anyOf: [{type: T},
    /// {type: null}]` wrapper (`PendingFlags::finish` in `schema_ref.rs`).
    /// A schema without composition keywords trivially admits it.
    pub(super) fn composition_null_admission(&self) -> NullAdmission {
        let any_of = self
            .any_of
            .as_deref()
            .map_or(NullAdmission::Admits, |members| {
                NullAdmission::any(members.iter().map(member_null_admission))
            });
        let one_of = self
            .one_of
            .as_deref()
            .map_or(NullAdmission::Admits, |members| {
                NullAdmission::one_of(members.iter().map(member_null_admission))
            });
        let all_of = self
            .all_of
            .as_deref()
            .map_or(NullAdmission::Admits, |members| {
                NullAdmission::all(members.iter().map(member_null_admission))
            });
        let not = self.not.as_ref().map_or(NullAdmission::Admits, |member| {
            member_null_admission(member).negate()
        });
        NullAdmission::all([any_of, one_of, all_of, not])
    }

    /// Whether `null` validates against this inline schema as a whole: its
    /// `nullable`, `type`, `enum`, its own `$ref` (not resolvable here) and
    /// its composition keywords, all ANDed.
    fn null_admission(&self) -> NullAdmission {
        if self.nullable == Some(true) {
            return NullAdmission::Admits;
        }
        let type_admission = match self.schema_type {
            None | Some(SchemaType::Null) => NullAdmission::Admits,
            Some(_) => NullAdmission::Rejects,
        };
        let enum_admission = match &self.r#enum {
            Some(values) if !values.contains(&serde_json::Value::Null) => NullAdmission::Rejects,
            _ => NullAdmission::Admits,
        };
        let reference = if self.ref_path.is_some() {
            NullAdmission::Unknown
        } else {
            NullAdmission::Admits
        };
        NullAdmission::all([
            type_admission,
            enum_admission,
            reference,
            self.composition_null_admission(),
        ])
    }

    /// Whether a `$ref` sits in this schema's own composition keywords, at
    /// any depth (`allOf` / `anyOf` / `oneOf` / `not`, nested or not).  Such a
    /// `$ref` cannot be resolved here, so [`composition_null_admission`] is not
    /// provable for it.
    pub(super) fn composition_mentions_ref(&self) -> bool {
        [
            self.any_of.as_deref(),
            self.one_of.as_deref(),
            self.all_of.as_deref(),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .chain(self.not.as_ref())
        .any(member_mentions_ref)
    }
}

/// Whether `member` is a `$ref`, or an inline schema that is one or holds
/// one in its composition keywords.
fn member_mentions_ref(member: &SchemaRef) -> bool {
    match member {
        SchemaRef::Ref(_) => true,
        SchemaRef::Inline(schema) => schema.ref_path.is_some() || schema.composition_mentions_ref(),
    }
}

/// Whether `null` validates against a composition member, as far as it is
/// provable here: a plain `$ref` is not resolvable and is [`NullAdmission::Unknown`].
fn member_null_admission(member: &SchemaRef) -> NullAdmission {
    match member {
        SchemaRef::Inline(schema) => schema.null_admission(),
        SchemaRef::Ref(_) => NullAdmission::Unknown,
    }
}

/// Whether `null` validates against a schema, judged without resolving `$ref`s.
/// `Admits` / `Rejects` are proofs; `Unknown` covers what this cannot decide
/// (a `$ref`), and is never treated as either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NullAdmission {
    Admits,
    Rejects,
    Unknown,
}

impl NullAdmission {
    /// Every member must admit (`allOf`, and the conjunction of keywords):
    /// one rejecting member rejects, otherwise any unknown member makes it
    /// unknown, and an empty set admits.
    fn all(items: impl IntoIterator<Item = Self>) -> Self {
        // One pass, no buffer: a rejecting member decides, an unknown one
        // only while no member rejects.
        let mut verdict = Self::Admits;
        for item in items {
            match item {
                Self::Rejects => return Self::Rejects,
                Self::Unknown => verdict = Self::Unknown,
                Self::Admits => {}
            }
        }
        verdict
    }

    /// Some member must admit (`anyOf`): one proven admit admits, all
    /// rejecting rejects (an empty set rejects), otherwise unknown.
    fn any(items: impl IntoIterator<Item = Self>) -> Self {
        let mut verdict = Self::Rejects;
        for item in items {
            match item {
                Self::Admits => return Self::Admits,
                Self::Unknown => verdict = Self::Unknown,
                Self::Rejects => {}
            }
        }
        verdict
    }

    /// Exactly one member must admit (`oneOf`).  Two proven admits reject
    /// (the count is at least two whatever the unknown members do); with an
    /// unknown member and fewer than two admits the outcome is unknown.
    fn one_of(items: impl IntoIterator<Item = Self>) -> Self {
        let (mut admits, mut unknown) = (0_usize, false);
        for item in items {
            match item {
                Self::Admits => admits += 1,
                Self::Unknown => unknown = true,
                Self::Rejects => {}
            }
        }
        if admits >= 2 {
            Self::Rejects
        } else if unknown {
            Self::Unknown
        } else if admits == 1 {
            Self::Admits
        } else {
            Self::Rejects
        }
    }

    /// `not`: the negation, unknown stays unknown.
    fn negate(self) -> Self {
        match self {
            Self::Admits => Self::Rejects,
            Self::Rejects => Self::Admits,
            Self::Unknown => Self::Unknown,
        }
    }
}

/// `{type: null}` (inline).
fn is_null_schema(member: &SchemaRef) -> bool {
    matches!(member, SchemaRef::Inline(schema) if schema.schema_type == Some(SchemaType::Null))
}

/// Whether one of `members` is `{type: null}`.
fn has_null_branch(members: &[SchemaRef]) -> bool {
    members.iter().any(is_null_schema)
}
