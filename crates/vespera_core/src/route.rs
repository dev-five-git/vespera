//! Route-related structure definitions
//!
//! # Reference Objects
//!
//! Only schema positions ([`SchemaRef`]), Path Item objects
//! ([`PathItem::ref_path`]) and Link Objects ([`Link`], kept as raw JSON, so
//! a referenced link round-trips) accept an OpenAPI Reference Object
//! (`{"$ref": ...}`). [`Parameter`], [`RequestBody`], [`Response`],
//! [`Header`], [`Example`] and [`SecurityScheme`](crate::schema::SecurityScheme)
//! are always inline, and so is a [`Callback`]
//! (the value of [`Operation::callbacks`] and of
//! `Components::callbacks`): vespera never emits a reference there, and a
//! document that does (e.g. an external spec with
//! `"200": {"$ref": "#/components/responses/Ok"}`, or a callback written as
//! `"onEvent": {"$ref": "#/components/callbacks/OnEvent"}`) is rejected when
//! it is deserialized, with or without siblings such as `description`: the
//! `$ref` key is refused rather than silently dropped or read as an empty
//! object.  Inline those references before loading such a document into
//! [`crate::openapi::OpenApi`]. Accepting them would need a `RefOr<T>` in
//! every such field, a breaking change of these public types.

use serde_core::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{SchemaRef, openapi::Server, record::duplicate, schema::ExternalDocumentation};

/// HTTP method
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    Trace,
}

impl HttpMethod {
    /// Every supported HTTP method, in `PathItem` field order.
    ///
    /// This array plus [`HttpMethod::as_str`] are the **single source of
    /// truth** for the supported-method set: `Display`, `FromStr` and
    /// `vespera_macro`'s `is_http_method` all read the spellings from here, so
    /// adding a variant cannot leave one stage of the pipeline behind.
    pub const ALL: [Self; 8] = [
        Self::Get,
        Self::Post,
        Self::Put,
        Self::Patch,
        Self::Delete,
        Self::Head,
        Self::Options,
        Self::Trace,
    ];

    /// The canonical uppercase wire name of this method (RFC 9110).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
        }
    }
}

impl std::fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for HttpMethod {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Deserializes through [`FromStr`](std::str::FromStr), so serde accepts the same
/// ASCII-case-insensitive spellings as the rest of the crate (`"get"`,
/// `"Get"`). Serialization stays uppercase.
impl<'de> Deserialize<'de> for HttpMethod {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde_core::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde_core::de::Error::custom)
    }
}

impl std::str::FromStr for HttpMethod {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        // Match case-insensitively without allocating an upper-cased copy
        // on the success path (HTTP method names are ASCII per RFC 9110);
        // the cold error path still reports the ASCII-uppercased value so the
        // message is byte-identical to the previous implementation.
        Self::ALL
            .iter()
            .copied()
            .find(|method| value.eq_ignore_ascii_case(method.as_str()))
            .ok_or_else(|| format!("unknown HTTP method: {}", value.to_ascii_uppercase()))
    }
}

/// The same as `value.parse()`.
impl TryFrom<&str> for HttpMethod {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Parameter location in the request
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ParameterLocation {
    #[default]
    Query,
    Header,
    Path,
    Cookie,
}

crate::record::names!(
    ParameterLocation = Query {
        Query: "query",
        Header: "header",
        Path: "path",
        Cookie: "cookie",
    }
);

/// OpenAPI parameter serialization style (`style` of a Parameter Object).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterStyle {
    Matrix,
    Label,
    Form,
    Simple,
    SpaceDelimited,
    PipeDelimited,
    DeepObject,
}

/// Parameter definition (inline only, see [Reference Objects](self#reference-objects))
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Parameter {
    /// Parameter name
    pub name: String,
    /// Parameter location
    pub r#in: ParameterLocation,
    /// Parameter description
    pub description: Option<String>,
    /// Whether the parameter is required
    pub required: Option<bool>,
    /// Schema reference or inline schema
    pub schema: Option<SchemaRef>,
    /// Example value (a JSON `null` example is `Some(Value::Null)`)
    pub example: Option<serde_json::Value>,
    /// Serialization style (e.g. `form` for repeated query keys). `None`
    /// means the location's OpenAPI default applies.
    pub style: Option<ParameterStyle>,
    /// Whether array/object values expand into one parameter per element.
    pub explode: Option<bool>,
    /// Whether the parameter is deprecated.
    pub deprecated: Option<bool>,
    /// Whether an empty value may be sent (query parameters only).
    pub allow_empty_value: Option<bool>,
    /// Whether reserved characters are sent without percent-encoding
    /// (query parameters only).
    pub allow_reserved: Option<bool>,
    /// Named examples (mutually exclusive with `example`).
    pub examples: Option<BTreeMap<String, Example>>,
    /// Media type → schema, used instead of `schema` for complex values.
    pub content: Option<BTreeMap<String, MediaType>>,
}

/// Request body definition (inline only, see [Reference Objects](self#reference-objects))
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone)]
pub struct RequestBody {
    /// Request body description
    pub description: Option<String>,
    /// Whether the request body is required
    pub required: Option<bool>,
    /// Schema per Content-Type
    pub content: BTreeMap<String, MediaType>,
}

/// Media type definition
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone)]
pub struct MediaType {
    /// Schema reference or inline schema
    pub schema: Option<SchemaRef>,
    /// Example (a JSON `null` example is `Some(Value::Null)`)
    pub example: Option<serde_json::Value>,
    /// Examples
    pub examples: Option<BTreeMap<String, Example>>,
    /// Per-property serialization for `multipart` / form request bodies,
    /// keyed by property name.
    ///
    /// `vespera!` leaves this unset: OpenAPI 3.1 already defaults a
    /// `type: string, format: binary` part (the schema of `FieldData` /
    /// `NamedTempFile` fields) to `application/octet-stream`, so emitting it
    /// would only restate the default. Set it when post-processing the
    /// document to narrow a part's media type (e.g. `image/png`).
    pub encoding: Option<BTreeMap<String, Encoding>>,
}

/// Encoding of a single `multipart` / form request-body property
/// (OpenAPI 3.1 Encoding Object).
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Encoding {
    /// Content-Type of the part, e.g. `image/png` or `image/png, image/jpeg`
    pub content_type: Option<String>,
    /// Additional part headers (`Content-Type` is described by
    /// `content_type` and ignored here)
    pub headers: Option<BTreeMap<String, Header>>,
    /// Serialization style (`application/x-www-form-urlencoded` only)
    pub style: Option<String>,
    /// Whether array/object values generate separate parameters
    pub explode: Option<bool>,
    /// Whether reserved characters are sent without percent-encoding
    pub allow_reserved: Option<bool>,
}

/// Example definition (inline only, see [Reference Objects](self#reference-objects))
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Example {
    /// Example summary
    pub summary: Option<String>,
    /// Example description
    pub description: Option<String>,
    /// Example value (a JSON `null` value is `Some(Value::Null)`)
    pub value: Option<serde_json::Value>,
    /// URL of an external example (mutually exclusive with `value`).
    pub external_value: Option<String>,
}

/// A JSON value read the way a [record](crate::record) reads an object: a
/// repeated key is an error (`duplicate field`), at every depth. A plain
/// `serde_json::Value` keeps the last duplicate silently, which let
/// `{"summary":"a","summary":"b"}` load where the record refuses it.
/// The one exception is `$ref`, kept as the last value as `SchemaRef` reads
/// it (round 46). The visitor cannot tell a schema from other data, so the
/// exemption applies to EVERY object it buffers: a repeated `$ref` loads
/// under `components` and under an operation alike, and equally inside an
/// `example` / `default` payload of an inline-only type (`Parameter`,
/// `Header`, `Example`), where the first of two `$ref` values is dropped
/// silently. A repeated `x-*` or unknown key is still refused here, unlike in
/// `SchemaRef`: this visitor cannot tell an object's unknown key from a map
/// key (callback names, paths, responses), whose repeats the readers of the
/// document's own maps refuse ([`Rule::Paths`](crate::record::Rule),
/// `Rule::Once`), not the plain map reader.
/// Limiting the `$ref` exemption to schema positions needs a type-directed
/// read, which this buffered read does not have.
///
/// Every other input yields the same `Value` `serde_json::Value` would.
pub(crate) struct StrictValue(pub(crate) serde_json::Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictValueVisitor).map(Self)
    }
}

struct StrictValueVisitor;

impl<'de> serde_core::de::Visitor<'de> for StrictValueVisitor {
    type Value = serde_json::Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_some<D: serde_core::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        StrictValue::deserialize(deserializer).map(|value| value.0)
    }

    fn visit_seq<A: serde_core::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> Result<Self::Value, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(StrictValue(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(serde_json::Value::Array(items))
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        use serde_json::map::Entry;

        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let StrictValue(value) = map.next_value()?;
            match object.entry(key) {
                Entry::Vacant(entry) => _ = entry.insert(value),
                Entry::Occupied(mut entry) if entry.key() == "$ref" => _ = entry.insert(value),
                Entry::Occupied(entry) => return Err(duplicate(entry.key())),
            }
        }
        Ok(serde_json::Value::Object(object))
    }
}

crate::record::names!(
    ParameterStyle = Matrix {
        Matrix: "matrix",
        Label: "label",
        Form: "form",
        Simple: "simple",
        SpaceDelimited: "spaceDelimited",
        PipeDelimited: "pipeDelimited",
        DeepObject: "deepObject",
    }
);

// The `inline` types refuse a Reference Object by name: it must not be read as
// the type's own fields, nor reported as a missing required field.

crate::record!(Parameter inline {
    name: "name" required,
    r#in: "in" required,
    description: "description" some,
    required: "required" some,
    schema: "schema" some,
    example: "example" some by Present,
    style: "style" some,
    explode: "explode" some,
    deprecated: "deprecated" some,
    allow_empty_value: "allowEmptyValue" some,
    allow_reserved: "allowReserved" some,
    examples: "examples" some,
    content: "content" some,
});

crate::record!(RequestBody inline {
    description: "description" some,
    required: "required" some,
    content: "content" required,
});

crate::record!(MediaType inline {
    schema: "schema" some,
    example: "example" some by Present,
    examples: "examples" some,
    encoding: "encoding" some,
});

crate::record!(Encoding inline {
    content_type: "contentType" some,
    headers: "headers" some,
    style: "style" some,
    explode: "explode" some,
    allow_reserved: "allowReserved" some,
});

crate::record!(Example inline {
    summary: "summary" some,
    description: "description" some,
    value: "value" some by Present,
    external_value: "externalValue" some,
});

crate::record!(Response inline {
    description: "description" required,
    headers: "headers" some,
    content: "content" some,
    links: "links" some,
});

crate::record!(Header inline {
    description: "description" some,
    required: "required" some,
    deprecated: "deprecated" some,
    schema: "schema" some,
    style: "style" some,
    explode: "explode" some,
    example: "example" some by Present,
    examples: "examples" some,
    content: "content" some,
});

crate::record!(Operation inline open {
    operation_id: "operationId" some,
    tags: "tags" some,
    summary: "summary" some,
    description: "description" some,
    parameters: "parameters" some,
    request_body: "requestBody" some,
    responses: "responses" filled by Paths,
    security: "security" some,
    deprecated: "deprecated" some,
    external_docs: "externalDocs" some,
    callbacks: "callbacks" some by Callbacks,
    servers: "servers" some,
} plus { extensions: crate::Extensions::new(), });

crate::record!(PathItem open {
    ref_path: "$ref" some,
    get: "get" some,
    post: "post" some,
    put: "put" some,
    patch: "patch" some,
    delete: "delete" some,
    head: "head" some,
    options: "options" some,
    trace: "trace" some,
    parameters: "parameters" some,
    summary: "summary" some,
    description: "description" some,
    servers: "servers" some,
} plus { extensions: crate::Extensions::new(), });

crate::record::serde!(
    Parameter RequestBody MediaType Encoding Example Response Header Operation PathItem
);

/// A Link Object (or a Reference Object to one), kept as raw JSON:
/// vespera never generates links, it only preserves them on round trip.
pub type Link = serde_json::Value;

/// Response definition (inline only, see [Reference Objects](self#reference-objects))
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Response {
    /// Response description
    pub description: String,
    /// Header definitions
    pub headers: Option<BTreeMap<String, Header>>,
    /// Schema per Content-Type
    pub content: Option<BTreeMap<String, MediaType>>,
    /// Operation links reachable from this response, keyed by name.
    pub links: Option<BTreeMap<String, Link>>,
}

/// Header definition (inline only, see [Reference Objects](self#reference-objects))
///
/// `x-*` extension keys are dropped on load (see the `extensions` module docs).
#[derive(Debug, Clone, Default)]
pub struct Header {
    /// Header description
    pub description: Option<String>,
    /// Whether the header is required
    pub required: Option<bool>,
    /// Whether the header is deprecated
    pub deprecated: Option<bool>,
    /// Schema reference or inline schema
    pub schema: Option<SchemaRef>,
    /// Serialization style (headers only allow `simple`)
    pub style: Option<ParameterStyle>,
    /// Whether array/object values expand
    pub explode: Option<bool>,
    /// Example value (a JSON `null` example is `Some(Value::Null)`)
    pub example: Option<serde_json::Value>,
    /// Named examples (mutually exclusive with `example`)
    pub examples: Option<BTreeMap<String, Example>>,
    /// Media type → schema, used instead of `schema` for complex values
    pub content: Option<BTreeMap<String, MediaType>>,
}

/// `OpenAPI` Callback Object: runtime expression (e.g.
/// `{$request.body#/callbackUrl}`) → the Path Item describing the request
/// the API sends to that URL.
pub type Callback = BTreeMap<String, PathItem>;

/// `OpenAPI` Operation definition
#[derive(Debug, Clone, Default)]
pub struct Operation {
    /// Operation ID (unique identifier)
    pub operation_id: Option<String>,
    /// List of tags
    pub tags: Option<Vec<String>>,
    /// Summary
    pub summary: Option<String>,
    /// Description
    pub description: Option<String>,
    /// List of parameters
    pub parameters: Option<Vec<Parameter>>,
    /// Request body
    pub request_body: Option<RequestBody>,
    /// Response definitions (status code -> Response)
    /// (optional in 3.1 — e.g. a webhook or callback operation may omit it;
    /// omitted when empty: a Responses Object must hold at least one
    /// response, so `{}` would be invalid; the Responses Object's `x-*`
    /// extension keys are skipped on deserialize, never read as statuses)
    pub responses: BTreeMap<String, Response>,
    /// Security requirements
    pub security: Option<Vec<crate::schema::SecurityRequirement>>,
    /// Whether this operation is deprecated
    pub deprecated: Option<bool>,
    /// External documentation for this operation.
    pub external_docs: Option<ExternalDocumentation>,
    /// Callback definitions: callback name → [`Callback`] (runtime
    /// expression → Path Item), per the OpenAPI 3.1 Callback Object (whose
    /// `x-*` extension keys are skipped on deserialize).
    pub callbacks: Option<BTreeMap<String, Callback>>,
    /// Alternative servers for this operation.
    pub servers: Option<Vec<Server>>,
    /// Specification extensions (`x-*` keys only).
    pub extensions: crate::Extensions,
}

/// Path Item definition (all HTTP methods for a specific path)
#[derive(Debug, Clone, Default)]
pub struct PathItem {
    /// Reference to another path item.
    pub ref_path: Option<String>,
    /// GET method
    pub get: Option<Operation>,
    /// POST method
    pub post: Option<Operation>,
    /// PUT method
    pub put: Option<Operation>,
    /// PATCH method
    pub patch: Option<Operation>,
    /// DELETE method
    pub delete: Option<Operation>,
    /// HEAD method
    pub head: Option<Operation>,
    /// OPTIONS method
    pub options: Option<Operation>,
    /// TRACE method
    pub trace: Option<Operation>,
    /// Path parameters
    pub parameters: Option<Vec<Parameter>>,
    /// Summary
    pub summary: Option<String>,
    /// Description
    pub description: Option<String>,
    /// Alternative servers for all operations in this path.
    pub servers: Option<Vec<Server>>,
    /// Specification extensions (`x-*` keys only).
    pub extensions: crate::Extensions,
}

impl PathItem {
    /// Try to set an operation for a specific HTTP method.
    ///
    /// Returns the operation that was already present, if this call replaced one.
    #[must_use]
    pub fn try_set_operation(
        &mut self,
        method: HttpMethod,
        operation: Operation,
    ) -> Option<Operation> {
        match method {
            HttpMethod::Get => self.get.replace(operation),
            HttpMethod::Post => self.post.replace(operation),
            HttpMethod::Put => self.put.replace(operation),
            HttpMethod::Patch => self.patch.replace(operation),
            HttpMethod::Delete => self.delete.replace(operation),
            HttpMethod::Head => self.head.replace(operation),
            HttpMethod::Options => self.options.replace(operation),
            HttpMethod::Trace => self.trace.replace(operation),
        }
    }

    /// Set an operation for a specific HTTP method, discarding any replaced operation.
    pub fn set_operation(&mut self, method: HttpMethod, operation: Operation) {
        let _ = self.try_set_operation(method, operation);
    }

    /// Iterate the operations present on this path item, in a fixed method
    /// order (GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS, TRACE).
    pub fn operations(&self) -> impl Iterator<Item = (HttpMethod, &Operation)> {
        [
            (HttpMethod::Get, self.get.as_ref()),
            (HttpMethod::Post, self.post.as_ref()),
            (HttpMethod::Put, self.put.as_ref()),
            (HttpMethod::Patch, self.patch.as_ref()),
            (HttpMethod::Delete, self.delete.as_ref()),
            (HttpMethod::Head, self.head.as_ref()),
            (HttpMethod::Options, self.options.as_ref()),
            (HttpMethod::Trace, self.trace.as_ref()),
        ]
        .into_iter()
        .filter_map(|(method, op)| op.map(|op| (method, op)))
    }
}

#[cfg(test)]
mod tests;
