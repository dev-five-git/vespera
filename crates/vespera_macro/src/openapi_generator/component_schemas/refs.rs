//! The component `$ref`s of the built document, read off the typed model.
//!
//! The rules are the JSON walk's ([`collect_component_refs`] over the
//! serialized value): a `$ref` string of an object counts unless it sits under
//! literal data ([`LITERAL_DATA_KEYS`]), and the keys of a name map
//! ([`NAME_MAP_KEYS`]) are never checked. Walking the model instead of a
//! serialized copy of it visits exactly the places a serialized `$ref` can come
//! from:
//!
//! - a [`Schema`]: its `ref_path` (written as `$ref`, or inside the
//!   `anyOf` of a nullable reference), every nested [`SchemaRef`] (`items`,
//!   `prefixItems`, `properties`, `additionalProperties`, `propertyNames`,
//!   `allOf` / `anyOf` / `oneOf` / `not`, `$defs`) and a discriminator
//!   `mapping` entry literally named `$ref`; `default` / `example(s)` /
//!   `enum` are literal data, and its other keywords are scalars;
//! - a [`Reference`](vespera_core::schema::Reference): its `$ref`;
//! - the path objects: parameter / header / media type schemas, `content`,
//!   `encoding` and `headers` maps, and the `x-*` extensions and response
//!   `links` (plain JSON, walked by the JSON rules). `security` and `servers`
//!   hold no object a `$ref` string could sit in, and `callbacks` (rare) is
//!   serialized and walked as JSON.
//!
//! A value whose serialization fails (a non-finite numeric constraint, a
//! nullable `$ref` with a sibling `type` / `anyOf`) contributes nothing, as
//! the JSON walk's `to_value(..).unwrap_or_default()` did.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use vespera_core::{
    route::{Header, MediaType, Operation, Parameter, PathItem, RequestBody, Response},
    schema::{
        AdditionalProperties, Reference, Schema, SchemaRef, SchemaType, schema_name_of_ref,
        split_schema_ref,
    },
};

use crate::vespera_impl::json;

/// Keys whose value is literal data (an example or a default value), not a
/// schema: a `$ref` inside one is not a reference.
pub(super) const LITERAL_DATA_KEYS: [&str; 6] =
    ["example", "examples", "default", "const", "enum", "value"];

/// Keys whose value maps names (property, status, media type, ...) to schemas
/// or OpenAPI objects: the keys inside are names, never keywords, so a
/// property literally named `example` still counts.
const NAME_MAP_KEYS: [&str; 10] = [
    "properties",
    "patternProperties",
    "dependentSchemas",
    "$defs",
    "definitions",
    "responses",
    "callbacks",
    "content",
    "headers",
    "encoding",
];

/// Component names of every `$ref` inside `value`, skipping literal data (the
/// JSON walk the typed one replaces, kept for the differential tests).
#[cfg(test)]
pub(super) fn collect_component_refs(value: &serde_json::Value, out: &mut Vec<Name<'_>>) {
    collect_refs_in(value, false, out);
}

/// The name of a component, read off a `$ref`.
type Name<'a> = Cow<'a, str>;

/// The component `reference` names: borrowed when its spelling holds no escape
/// and no suffix (the name of every Rust type), else read by the general rule.
fn component(reference: &str) -> Option<Name<'_>> {
    if let Some(name) = reference.strip_prefix("#/components/schemas/")
        && !name.bytes().any(|byte| matches!(byte, b'/' | b'%' | b'~'))
    {
        return Some(Cow::Borrowed(name));
    }
    schema_name_of_ref(reference).map(Cow::Owned)
}

/// [`collect_component_refs`] for `value`; `names` marks a name map (see
/// [`NAME_MAP_KEYS`]) whose keys are not checked.
fn collect_refs_in(value: &serde_json::Value, names: bool, out: &mut Vec<Name<'_>>) {
    match value {
        serde_json::Value::Object(map) if names => {
            for child in map.values() {
                collect_refs_in(child, false, out);
            }
        }
        serde_json::Value::Object(map) => {
            object_entries(map.iter().map(|(key, child)| (key.as_str(), child)), out);
        }
        serde_json::Value::Array(items) => {
            for child in items {
                collect_refs_in(child, false, out);
            }
        }
        _ => {}
    }
}

/// The entries of one keyword object (not a name map), by the JSON rules.
fn object_entries<'a>(
    entries: impl Iterator<Item = (&'a str, &'a serde_json::Value)>,
    out: &mut Vec<Name<'_>>,
) {
    for (key, child) in entries {
        if LITERAL_DATA_KEYS.contains(&key) {
            continue;
        }
        if key == "$ref"
            && let Some(name) = child.as_str().and_then(schema_name_of_ref)
        {
            out.push(Cow::Owned(name));
        }
        collect_refs_in(child, NAME_MAP_KEYS.contains(&key), out);
    }
}

/// Every component reachable from `pending` (its `$ref`s, transitively).
pub(super) fn reach<'a>(
    schemas: &'a BTreeMap<String, Schema>,
    mut pending: Vec<Name<'a>>,
) -> BTreeSet<&'a str> {
    let mut reached: BTreeSet<&str> = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if let Some((name, schema)) = schemas.get_key_value(&*name)
            && reached.insert(name)
        {
            let start = pending.len();
            if !schema_refs(schema, &mut pending) {
                pending.truncate(start);
            }
        }
    }
    reached
}

/// The component `$ref`s of `paths`, split by side.
pub(super) struct PathRefs<'a> {
    /// Request parameters and bodies (see [`path_item_refs`]).
    pub(super) request: Vec<Name<'a>>,
    /// Everything else (responses, callbacks, ...).
    pub(super) other: Vec<Name<'a>>,
}

pub(super) fn path_refs(paths: &BTreeMap<String, PathItem>) -> PathRefs<'_> {
    let mut refs = PathRefs {
        request: Vec::new(),
        other: Vec::new(),
    };
    for item in paths.values() {
        let (request, other) = (refs.request.len(), refs.other.len());
        if !path_item_refs(item, &mut refs) {
            refs.request.truncate(request);
            refs.other.truncate(other);
        }
    }
    refs
}

/// The `$ref`s of one path item, split into [`PathRefs`]: the request side is
/// the path-level `parameters`, and each operation's `parameters` and
/// `requestBody`. Only operation-level keys count: a response schema with a
/// property named `parameters` or `requestBody` is not a request. The other
/// path-level fields (`summary`, `servers`, `$ref`, extensions) are not walked.
/// `false` when the item does not serialize.
fn path_item_refs<'a>(item: &'a PathItem, refs: &mut PathRefs<'a>) -> bool {
    let mut ok = parameters_refs(item.parameters.as_deref(), &mut refs.request);
    for operation in [
        &item.get,
        &item.put,
        &item.post,
        &item.delete,
        &item.options,
        &item.head,
        &item.patch,
        &item.trace,
    ]
    .into_iter()
    .flatten()
    {
        ok &= operation_refs(operation, refs);
    }
    ok
}

/// The `$ref`s of one operation (see [`path_item_refs`]).
fn operation_refs<'a>(operation: &'a Operation, refs: &mut PathRefs<'a>) -> bool {
    let mut ok = parameters_refs(operation.parameters.as_deref(), &mut refs.request);
    if let Some(body) = &operation.request_body {
        ok &= request_body_refs(body, &mut refs.request);
    }
    for response in operation.responses.values() {
        ok &= response_refs(response, &mut refs.other);
    }
    if let Some(callbacks) = &operation.callbacks {
        match json::to_value(callbacks) {
            Some(value) => collect_refs_in(&value, true, &mut refs.other),
            None => ok = false,
        }
    }
    // An operation's own keys are walked as such (no literal-data or `$ref`
    // check at that level), the flattened extensions included.
    for (key, value) in &operation.extensions {
        collect_refs_in(
            value,
            NAME_MAP_KEYS.contains(&key.as_str()),
            &mut refs.other,
        );
    }
    ok
}

fn parameters_refs<'a>(parameters: Option<&'a [Parameter]>, out: &mut Vec<Name<'a>>) -> bool {
    let mut ok = true;
    for parameter in parameters.unwrap_or_default() {
        ok &= optional_schema_refs(parameter.schema.as_ref(), out);
        ok &= content_refs(parameter.content.as_ref(), out);
    }
    ok
}

fn request_body_refs<'a>(body: &'a RequestBody, out: &mut Vec<Name<'a>>) -> bool {
    content_refs(Some(&body.content), out)
}

fn response_refs<'a>(response: &'a Response, out: &mut Vec<Name<'a>>) -> bool {
    let mut ok = headers_refs(response.headers.as_ref(), out);
    ok &= content_refs(response.content.as_ref(), out);
    if let Some(links) = &response.links {
        object_entries(links.iter().map(|(key, value)| (key.as_str(), value)), out);
    }
    ok
}

fn headers_refs<'a>(
    headers: Option<&'a BTreeMap<String, Header>>,
    out: &mut Vec<Name<'a>>,
) -> bool {
    let mut ok = true;
    for header in headers.into_iter().flat_map(BTreeMap::values) {
        ok &= optional_schema_refs(header.schema.as_ref(), out);
        ok &= content_refs(header.content.as_ref(), out);
    }
    ok
}

fn content_refs<'a>(
    content: Option<&'a BTreeMap<String, MediaType>>,
    out: &mut Vec<Name<'a>>,
) -> bool {
    let mut ok = true;
    for media in content.into_iter().flat_map(BTreeMap::values) {
        ok &= optional_schema_refs(media.schema.as_ref(), out);
        for encoding in media.encoding.iter().flat_map(BTreeMap::values) {
            ok &= headers_refs(encoding.headers.as_ref(), out);
        }
    }
    ok
}

fn optional_schema_refs<'a>(schema: Option<&'a SchemaRef>, out: &mut Vec<Name<'a>>) -> bool {
    let Some(schema) = schema else {
        return true;
    };
    schema_ref_refs(schema, out)
}

fn schema_ref_refs<'a>(schema: &'a SchemaRef, out: &mut Vec<Name<'a>>) -> bool {
    let reference = match schema {
        SchemaRef::Inline(schema) => return schema_refs(schema, out),
        SchemaRef::Ref(reference) => reference,
    };
    out.extend(component(&reference.ref_path));
    true
}

/// The `$ref`s of `schema` (see the module docs); `false` when it does not
/// serialize.
///
/// Every node of the document comes by here three times, in a macro that runs
/// unoptimised, and hardly one has more than two of the members looked at: a
/// plain test for each costs a fifth of a chain of iterators over them.
fn schema_refs<'a>(schema: &'a Schema, out: &mut Vec<Name<'a>>) -> bool {
    let finite = |bound: Option<f64>| {
        let Some(bound) = bound else {
            return true;
        };
        bound.is_finite()
    };
    let mut ok = finite(schema.minimum)
        && finite(schema.maximum)
        && finite(schema.exclusive_minimum)
        && finite(schema.exclusive_maximum)
        && finite(schema.multiple_of);
    if let Some(path) = &schema.ref_path {
        let wrapped = schema.any_of.is_some() || schema.schema_type.is_some();
        ok &= !(wrapped && schema.nullable == Some(true));
        out.extend(component(path));
    }
    ok &= optional_schema_refs(schema.items.as_ref(), out);
    ok &= optional_schema_refs(schema.property_names.as_ref(), out);
    ok &= optional_schema_refs(schema.not.as_ref(), out);
    ok &= list_refs(schema.prefix_items.as_deref(), out);
    ok &= list_refs(schema.all_of.as_deref(), out);
    ok &= list_refs(schema.any_of.as_deref(), out);
    ok &= list_refs(schema.one_of.as_deref(), out);
    if let Some(properties) = &schema.properties {
        for member in properties.values() {
            ok &= schema_ref_refs(member, out);
        }
    }
    if let Some(AdditionalProperties::Schema(member)) = &schema.additional_properties {
        ok &= schema_ref_refs(member, out);
    }
    if let Some(discriminator) = &schema.discriminator
        && let Some(mapping) = &discriminator.mapping
    {
        out.extend(mapping.get("$ref").and_then(|path| component(path)));
    }
    if let Some(definitions) = &schema.defs {
        for definition in definitions.values() {
            ok &= schema_refs(definition, out);
        }
    }
    ok
}

/// The `$ref`s of the members of a composition.
fn list_refs<'a>(members: Option<&'a [SchemaRef]>, out: &mut Vec<Name<'a>>) -> bool {
    let mut ok = true;
    if let Some(members) = members {
        for member in members {
            ok &= schema_ref_refs(member, out);
        }
    }
    ok
}

/// Points every component `$ref` of `schemas` and `paths` that names a key of
/// `renames` at its value, in place: what
/// [`rewrite_schema_refs`](crate::router_codegen::rewrite_schema_refs) does to
/// the serialized document, at the places of the module docs. The plain-JSON
/// parts (response `links`, extensions) go through that rewrite themselves.
pub(super) fn rename_refs(
    schemas: &mut BTreeMap<String, Schema>,
    paths: &mut BTreeMap<String, PathItem>,
    renames: &BTreeMap<String, String>,
) {
    let rename = Rename(renames);
    for schema in schemas.values_mut() {
        rename.schema(schema);
    }
    for item in paths.values_mut() {
        rename.path_item(item);
    }
}

/// The renamed components of [`rename_refs`], old name to new.
struct Rename<'a>(&'a BTreeMap<String, String>);

/// Turns a nullable reference into the `anyOf` it is written as. That one is
/// written after the keywords beside it (`description`, `default`), a nullable
/// reference before them: a document with a renamed component was read back
/// from its JSON, so it has always had the `anyOf`. One beside a type or a
/// composition is left alone (it does not serialize, or is wrapped as a whole).
fn spell_out_nullable_ref(schema: &mut Schema) {
    let composed = schema.all_of.is_some() || schema.one_of.is_some() || schema.not.is_some();
    if schema.nullable == Some(true)
        && !composed
        && schema.any_of.is_none()
        && schema.schema_type.is_none()
        && let Some(path) = schema.ref_path.take()
    {
        schema.nullable = None;
        schema.any_of = Some(vec![
            SchemaRef::Ref(Reference::new(path)),
            SchemaRef::Inline(Box::new(Schema::new(SchemaType::Null))),
        ]);
    }
}

impl Rename<'_> {
    fn path(&self, path: &mut String) {
        let Some(name) = component(path) else { return };
        let Some(renamed) = self.0.get(&*name) else {
            return;
        };
        let suffix = split_schema_ref(path).map_or("", |(_, suffix)| suffix);
        *path = format!("{}{suffix}", Reference::schema(renamed).ref_path);
    }

    /// The values of a map of plain JSON objects (its keys are names).
    fn json(&self, objects: &mut BTreeMap<String, serde_json::Value>) {
        if !objects.is_empty() {
            let mut value: serde_json::Value = std::mem::take(objects).into_iter().collect();
            crate::router_codegen::rewrite_schema_refs(&mut value, self.0);
            if let serde_json::Value::Object(renamed) = value {
                objects.extend(renamed);
            }
        }
    }

    fn schema_ref(&self, schema: &mut SchemaRef) {
        match schema {
            SchemaRef::Ref(reference) => self.path(&mut reference.ref_path),
            SchemaRef::Inline(schema) => self.schema(schema),
        }
    }

    fn optional(&self, schema: Option<&mut SchemaRef>) {
        if let Some(schema) = schema {
            self.schema_ref(schema);
        }
    }

    fn list(&self, members: Option<&mut [SchemaRef]>) {
        if let Some(members) = members {
            for member in members {
                self.schema_ref(member);
            }
        }
    }

    /// Every place [`schema_refs`] reads, written like it.
    fn schema(&self, schema: &mut Schema) {
        if schema.ref_path.is_some() {
            spell_out_nullable_ref(schema);
        }
        if let Some(path) = &mut schema.ref_path {
            self.path(path);
        }
        self.optional(schema.items.as_mut());
        self.optional(schema.property_names.as_mut());
        self.optional(schema.not.as_mut());
        self.list(schema.prefix_items.as_deref_mut());
        self.list(schema.all_of.as_deref_mut());
        self.list(schema.any_of.as_deref_mut());
        self.list(schema.one_of.as_deref_mut());
        if let Some(properties) = &mut schema.properties {
            for member in properties.values_mut() {
                self.schema_ref(member);
            }
        }
        if let Some(AdditionalProperties::Schema(member)) = &mut schema.additional_properties {
            self.schema_ref(member);
        }
        if let Some(discriminator) = &mut schema.discriminator
            && let Some(mapping) = &mut discriminator.mapping
            && let Some(path) = mapping.get_mut("$ref")
        {
            self.path(path);
        }
        if let Some(definitions) = &mut schema.defs {
            for definition in definitions.values_mut() {
                self.schema(definition);
            }
        }
    }

    /// The `$ref`, the shared parameters, every operation and the extensions of
    /// a path item.
    fn path_item(&self, item: &mut PathItem) {
        item.ref_path.iter_mut().for_each(|path| self.path(path));
        self.parameters(item.parameters.as_mut());
        for operation in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
        ]
        .into_iter()
        .flatten()
        {
            self.operation(operation);
        }
        self.json(&mut item.extensions);
    }

    fn operation(&self, operation: &mut Operation) {
        self.parameters(operation.parameters.as_mut());
        if let Some(body) = &mut operation.request_body {
            self.content(Some(&mut body.content));
        }
        for response in operation.responses.values_mut() {
            self.headers(response.headers.as_mut());
            self.content(response.content.as_mut());
            response.links.iter_mut().for_each(|links| self.json(links));
        }
        let callbacks = operation.callbacks.iter_mut();
        for item in callbacks
            .flat_map(BTreeMap::values_mut)
            .flat_map(BTreeMap::values_mut)
        {
            self.path_item(item);
        }
        self.json(&mut operation.extensions);
    }

    fn parameters(&self, parameters: Option<&mut Vec<Parameter>>) {
        for parameter in parameters.into_iter().flatten() {
            parameter
                .schema
                .iter_mut()
                .for_each(|schema| self.schema_ref(schema));
            self.content(parameter.content.as_mut());
        }
    }

    fn headers(&self, headers: Option<&mut BTreeMap<String, Header>>) {
        for header in headers.into_iter().flat_map(BTreeMap::values_mut) {
            header
                .schema
                .iter_mut()
                .for_each(|schema| self.schema_ref(schema));
            self.content(header.content.as_mut());
        }
    }

    fn content(&self, content: Option<&mut BTreeMap<String, MediaType>>) {
        for media in content.into_iter().flat_map(BTreeMap::values_mut) {
            media
                .schema
                .iter_mut()
                .for_each(|schema| self.schema_ref(schema));
            for encoding in media.encoding.iter_mut().flat_map(BTreeMap::values_mut) {
                self.headers(encoding.headers.as_mut());
            }
        }
    }
}

#[cfg(test)]
mod tests;

/// The JSON walk this module replaces, over one serialized path item: the
/// oracle of the differential tests (`tests_literal_refs`, `refs::tests`).
#[cfg(test)]
pub(super) fn json_path_item_refs(item: &serde_json::Value, refs: &mut PathRefs<'_>) {
    const METHODS: [&str; 8] = [
        "get", "put", "post", "delete", "options", "head", "patch", "trace",
    ];
    for (key, child) in item.as_object().into_iter().flatten() {
        if key == "parameters" {
            collect_component_refs(child, &mut refs.request);
        } else if METHODS.contains(&key.as_str())
            && let Some(operation) = child.as_object()
        {
            for (op_key, op_child) in operation {
                let out = if op_key == "parameters" || op_key == "requestBody" {
                    &mut refs.request
                } else {
                    &mut refs.other
                };
                collect_refs_in(op_child, NAME_MAP_KEYS.contains(&op_key.as_str()), out);
            }
        }
    }
}
