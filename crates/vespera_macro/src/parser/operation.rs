use crate::gather::entry;
use std::collections::{BTreeMap, HashMap, HashSet};

use syn::{FnArg, PatType, Type, ext::IdentExt};
use vespera_core::route::{MediaType, Operation, Parameter, ParameterLocation, Response};
use vespera_core::schema::{Reference, Schema, SchemaRef, SchemaType};

use crate::metadata::HeaderParam;
use crate::schema_macro::type_utils::option_inner;
use crate::vespera_impl::json;

use super::{
    extractors::{is_validated_type, request_extractor},
    parameters::{
        is_string_schema, parse_function_parameter, path_extractor_parameters, path_parameter,
        string_path_schema,
    },
    path::extract_path_parameters,
    request_body::parse_request_body,
    response::{Shadows, inferred_success_key, parse_return_type},
    schema::request_view::with_request_view,
    websocket::{SWITCHING_PROTOCOLS, Upgrade},
};

#[derive(Clone, Copy, Default)]
pub struct OperationRouteConfig<'a> {
    pub error_status: Option<&'a [u16]>,
    pub typed_responses: Option<&'a [(u16, String)]>,
    /// Declared non-200 success status from `status = <u16>` (validated 2xx).
    pub success_status: Option<u16>,
    pub tags: Option<&'a [String]>,
    pub security: Option<&'a [vespera_core::schema::SecurityRequirement]>,
    pub headers: Option<&'a [HeaderParam]>,
    pub operation_id: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub request_example: Option<&'a serde_json::Value>,
    pub response_example: Option<&'a serde_json::Value>,
    pub deprecated: bool,
    /// GET / HEAD: axum's `Form<T>` deserializes the query string (like
    /// `Query<T>`), so it is documented as query parameters, not a body.
    pub form_in_query: bool,
}

/// `input` with its `Form<T>` (also inside `Validated<..>` / `Result<..>`)
/// rewritten to `Query<T>`; `None` for any other argument. (`Option<Form<T>>`
/// does not compile with axum 0.8 — `Form` has no `OptionalFromRequest` impl —
/// it is still rewritten to an optional `Option<Query<T>>`, which is harmless.)
fn form_as_query(input: &FnArg) -> Option<FnArg> {
    let FnArg::Typed(pat_type) = input else {
        return None;
    };
    let extractor = request_extractor(pat_type.ty.as_ref());
    let (extractor, optional) = option_inner(extractor)
        .map_or((extractor, false), |inner| (request_extractor(inner), true));
    let Type::Path(type_path) = extractor else {
        return None;
    };
    let mut query = type_path.clone();
    let segment = query.path.segments.last_mut()?;
    if segment.ident.unraw() != "Form" {
        return None;
    }
    segment.ident = syn::Ident::new("Query", segment.ident.span());
    let query = Type::Path(query);
    let ty: Type = if optional {
        syn::parse_quote!(Option<#query>)
    } else {
        query
    };
    Some(FnArg::Typed(PatType {
        ty: Box::new(ty),
        ..pat_type.clone()
    }))
}

/// The extractor an argument documents, seen through an `Option<..>`.
fn path_candidate(ty: &Type) -> &Type {
    let extractor = request_extractor(ty);
    option_inner(extractor).map_or(extractor, request_extractor)
}

/// Build Operation from function signature
#[allow(clippy::too_many_lines)]
pub fn build_operation_from_function(
    sig: &syn::Signature,
    path: &str,
    known_schemas: &HashSet<&str>,
    struct_definitions: &std::collections::HashMap<&str, &str>,
    config: OperationRouteConfig<'_>,
) -> Operation {
    let path_params = extract_path_parameters(path);
    let mut parameters = Vec::new();
    let mut request_body = None;
    // A `Validated<_>` / `ValidatedWith<_, _>` argument, direct or behind
    // `Cached`, documents the `422` validation-error response wherever it sits
    // in the signature. `Result<Validated<..>, R>` and `WithRejection<Validated<..>, R>`
    // hand the rejection to the handler instead, so they document no `422`.
    let has_validated_extractor = sig
        .inputs
        .iter()
        .any(|input| matches!(input, FnArg::Typed(PatType { ty, .. }) if is_validated_type(ty)));

    // First pass: every Path<T> extractor (`Option<Path<T>>` too — axum 0.8's
    // `OptionalFromRequestParts`) and its type. axum deserializes each one
    // from the same route parameters, so each documents them; duplicates are
    // dropped by `deduplicate_parameters` (the first one wins).
    let mut path_extractor_types: Vec<Type> = Vec::new();
    for input in &sig.inputs {
        if let FnArg::Typed(PatType { ty, .. }) = input
            && let Type::Path(type_path) = path_candidate(ty)
            // A segment-less path names no extractor: skip it instead of panicking.
            && let Some(segment) = type_path.path.segments.last()
            && segment.ident.unraw() == "Path"
            && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
            && let Some(syn::GenericArgument::Type(inner_ty)) = args.args.first()
        {
            path_extractor_types.push(inner_ty.clone());
        }
    }

    // Generate path parameters from path string (not from function signature)
    // This is the primary source of truth for path parameters
    let mut placeholder_path_params = 0;
    if path_extractor_types.is_empty() {
        // No Path extractor found, but path has parameters - use String as
        // default (placeholders a bare `name: T` argument below may type).
        parameters.extend(
            path_params
                .iter()
                .map(|name| path_parameter(name, string_path_schema())),
        );
        placeholder_path_params = path_params.len();
    }
    // Parameters are deserialized: they document the request view.
    let extracted = path_extractor_types.iter().map(|ty| {
        with_request_view(|| {
            path_extractor_parameters(ty, &path_params, known_schemas, struct_definitions)
        })
    });
    parameters.extend(merge_path_extractor_parameters(extracted));

    // Build HashSet once for O(1) path-param membership tests in parse_function_parameter
    let path_param_set: HashSet<&str> = path_params.iter().map(String::as_str).collect();

    // Parse function parameters (skip Path extractor as we already handled it)
    for input in &sig.inputs {
        let query_form = if config.form_in_query {
            form_as_query(input)
        } else {
            None
        };
        let input = query_form.as_ref().unwrap_or(input);
        // Check if it's a request body (Json<T>)
        if let Some(body) = parse_request_body(input, known_schemas, struct_definitions) {
            request_body = Some(body);
        } else {
            // Skip Path extractor - we already handled path parameters above
            let is_path_extractor = if let FnArg::Typed(PatType { ty, .. }) = input
                && let Type::Path(type_path) = path_candidate(ty)
                && let Some(segment) = type_path.path.segments.last()
            {
                segment.ident.unraw() == "Path"
            } else {
                false
            };

            if !is_path_extractor
                && let Some(params) = with_request_view(|| {
                    parse_function_parameter(
                        input,
                        &path_params,
                        &path_param_set,
                        known_schemas,
                        struct_definitions,
                    )
                })
            {
                parameters.extend(params);
            }
        }
    }

    if let Some(headers) = config.headers {
        parameters.extend(headers.iter().map(header_parameter));
    }
    deduplicate_parameters(&mut parameters, placeholder_path_params);

    // Parse return type - may return multiple responses (for Result types)
    let mut responses = parse_return_type(&sig.output, known_schemas, struct_definitions);
    let shadows = Shadows {
        known_schemas,
        struct_definitions,
    };
    if let Some((upgrade, _)) = Upgrade::of(sig, shadows) {
        upgrade.document(&mut responses);
    }

    // Feature 2: re-key the inferred success response under the declared
    // non-200 status (`status = <u16>`, validated 2xx) BEFORE any declared
    // entry is added: an explicit `responses = [(200, T)]` is another
    // response, never the one moved. `responses = [(N, T)]` still documents
    // `N` explicitly (inserted below). No-body success statuses (204 No
    // Content, 205 Reset Content) must not carry a response body.
    let success_key = config
        .success_status
        .filter(|success| *success != 200)
        .map_or_else(|| "200".to_string(), |success| success.to_string());
    if success_key != "200"
        && let Some(mut response) = responses.remove("200")
    {
        if success_key.parse().is_ok_and(status_forbids_body) {
            response.content = None;
        }
        responses.entry(success_key.clone()).or_insert(response);
    }

    if let Some(example) = config.request_example
        && let Some(body) = request_body.as_mut()
    {
        for media in body.content.values_mut() {
            media.example = Some(example.clone());
        }
    }

    // Add additional error status codes from error_status attribute
    if let Some(status_codes) = config.error_status {
        // Clone the existing error response's media (its content-type AND schema)
        // for each extra status code — the content-type may be `text/plain` when
        // the error body is a bare `String`, not always `application/json`.
        let error_media = responses
            .iter()
            // The first error entry: success keys (`200`, `204` for
            // `NoContent`, `3XX` for `Redirect`) are skipped.
            .find(|(code, _)| !code.starts_with(['1', '2', '3']))
            .and_then(|(_, resp)| resp.content.as_ref()?.iter().next())
            .map(|(content_type, media)| (content_type.clone(), media.schema.clone()));

        for &status_code in status_codes {
            // Only add if not already present. When the error type carries no
            // body (`Result<_, StatusCode>`, plain non-`Result` returns) the
            // declared status is still documented — description only, like
            // a status that cannot carry a body (1xx, 204, 205, 304).
            let media = error_media
                .as_ref()
                .filter(|_| !status_forbids_body(status_code));
            responses
                .entry(status_code.to_string())
                .or_insert_with(|| Response {
                    description: response_description_for_status(status_code),
                    headers: None,
                    content: media.map(|(content_type, schema)| {
                        let media = MediaType {
                            schema: schema.clone(),
                            example: None,
                            examples: None,
                            encoding: None,
                        };
                        entry(content_type.clone(), media)
                    }),
                    ..Default::default()
                });
        }
    }

    // Add typed error responses from `responses = [(404, NotFoundError)]`.
    // These intentionally overwrite `error_status` entries for the same code.
    if let Some(typed_responses) = config.typed_responses {
        for (status_code, schema_name) in typed_responses {
            let mut response = typed_response(
                schema_name,
                response_description_for_status(*status_code),
                known_schemas,
                struct_definitions,
            );
            // 1xx / 204 / 205 / 304 cannot carry a body (RFC 9110): the
            // status is documented by description only.
            if status_forbids_body(*status_code) {
                response.content = None;
            }
            responses.insert(status_code.to_string(), response);
        }
    }

    // Feature 1: explicit error declarations are authoritative. When a route
    // declares any explicit error response (via `responses` and/or
    // `error_status`), drop the auto-default `400` that `parse_return_type`
    // infers for `Result<_, E>` — unless `400` is itself among the declared
    // codes. The inferred success (200) response is unaffected.
    // Only error codes (`>= 400`) count: a `responses = [(202, T)]` entry
    // declares another success, not the route's errors.
    let declares_errors = config
        .typed_responses
        .is_some_and(|typed| typed.iter().any(|(code, _)| *code >= 400))
        || config
            .error_status
            .is_some_and(|codes| codes.iter().any(|code| *code >= 400));
    if declares_errors {
        let declares_400 = config
            .typed_responses
            .is_some_and(|typed| typed.iter().any(|(code, _)| *code == 400))
            || config
                .error_status
                .is_some_and(|codes| codes.contains(&400));
        if !declares_400 {
            responses.remove("400");
        }
    }

    if has_validated_extractor {
        // The `Validated` rejection always answers `422` with its envelope:
        // a `422` the handler's error also documents (`error_status = [422]`)
        // carries both bodies. Only `responses = [(422, T)]` overrides it.
        let typed_422 = config
            .typed_responses
            .is_some_and(|typed| typed.iter().any(|(code, _)| *code == 422));
        match responses.entry("422".to_string()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(validation_error_response());
            }
            std::collections::btree_map::Entry::Occupied(mut entry) if !typed_422 => {
                merge_validation_envelope(entry.get_mut());
            }
            std::collections::btree_map::Entry::Occupied(_) => {}
        }
    }

    if let Some(example) = config.response_example
        && let Some(response) = responses.get_mut(&success_key)
        && let Some(content) = response.content.as_mut()
    {
        for media in content.values_mut() {
            media.example = Some(example.clone());
        }
    }

    Operation {
        operation_id: config
            .operation_id
            .map(str::to_owned)
            // `fn r#match` → operationId `match`, not `r#match`.
            .or_else(|| Some(syn::ext::IdentExt::unraw(&sig.ident).to_string())),
        tags: config.tags.map(<[std::string::String]>::to_vec),
        summary: config.summary.map(str::to_owned),
        description: None,
        parameters: if parameters.is_empty() {
            None
        } else {
            Some(parameters)
        },
        request_body,
        responses,
        security: config.security.map(<[_]>::to_vec),
        deprecated: config.deprecated.then_some(true),
        // OpenAPI 3.1 Operation Object members vespera does not populate from
        // `#[route]` (no DSL for externalDocs / callbacks / operation-level
        // servers): `None` so they are skip-serialized — output is unchanged.
        external_docs: None,
        callbacks: None,
        servers: None,
        ..Default::default()
    }
}

/// Refuses a declared `status = N` the success response cannot carry. axum
/// answers a `NoContent` with `204`, a `Redirect` with a `3XX` and the handshake of
/// a WebSocket with `101` whatever the handler declares, so documenting `N` would
/// describe a status the route never returns. When the inferred success key is
/// `200` (the default, which `N`
/// re-keys) any `N` is allowed; otherwise only `N` equal to the inferred key
/// is (`status = 204` for `NoContent`), so `status = 200` on `NoContent` is
/// refused.
pub fn check_declared_success_status(
    sig: &syn::Signature,
    success_status: Option<u16>,
    known_schemas: &HashSet<&str>,
    struct_definitions: &HashMap<&str, &str>,
) -> syn::Result<()> {
    let Some(declared) = success_status else {
        return Ok(());
    };
    let shadows = Shadows {
        known_schemas,
        struct_definitions,
    };
    let inferred = match Upgrade::of(sig, shadows) {
        Some((Upgrade::Always, _)) => SWITCHING_PROTOCOLS,
        _ => inferred_success_key(&sig.output, known_schemas, struct_definitions),
    };
    if inferred == "200" || inferred == declared.to_string() {
        return Ok(());
    }
    Err(syn::Error::new_spanned(
        &sig.output,
        format!(
            "`status = {declared}` cannot be documented for this handler: its success \
             response is always `{inferred}` (`NoContent` answers 204, `Redirect` a 3xx, a \
             WebSocket 101). Remove `status`, or return a type whose status it describes."
        ),
    ))
}

/// An `in: header` parameter declared by `#[route(headers = [...])]`.
///
/// Unlike the `TypedHeader` path (which drops `Accept` / `Content-Type` /
/// `Authorization` via `is_reserved_header_name`), an explicit declaration
/// is emitted as written, even for those names: it is the user's own
/// documentation, and existing routes rely on it. OpenAPI 3.1 (Parameter
/// Object, `in: header`) says tools SHALL ignore such parameters, so
/// document authentication through `security = [...]` and media types
/// through the request body / responses instead.
fn header_parameter(header: &HeaderParam) -> Parameter {
    Parameter {
        name: header.name.clone(),
        r#in: ParameterLocation::Header,
        description: header.description.clone(),
        required: Some(header.required),
        schema: Some(SchemaRef::Inline(Box::new(Schema {
            schema_type: Some(SchemaType::String),
            ..Schema::default()
        }))),
        example: None,
        style: None,
        explode: None,
        ..Default::default()
    }
}

/// A status whose response never carries content (RFC 9110 sections 15.2,
/// 15.3.5, 15.3.6 and 15.4.5): 1xx, `204 No Content`, `205 Reset Content`
/// and `304 Not Modified`.
fn status_forbids_body(status_code: u16) -> bool {
    matches!(status_code, 100..=199 | 204 | 205 | 304)
}

fn error_response_description() -> String {
    "Error response".to_string()
}

fn response_description_for_status(status_code: u16) -> String {
    match status_code {
        100..=199 => "Informational response".to_string(),
        200..=299 => "Successful response".to_string(),
        // Labelled like an inferred `Redirect` (`3XX`).
        300..=399 => "Redirect".to_string(),
        _ => error_response_description(),
    }
}

/// The path parameters of every `Path<T>` extractor, one per segment name. The
/// first extractor's parameter wins, unless it is a string schema (the
/// placeholder a struct / tuple that does not type the segment leaves behind,
/// or a `Path<String>`) and a later extractor's non-string parameter names the
/// same segment: axum deserializes every extractor from the same route
/// segments, so that later, stricter type documents the segment.
fn merge_path_extractor_parameters(
    extracted: impl IntoIterator<Item = Vec<Parameter>>,
) -> Vec<Parameter> {
    let placeholder =
        |parameter: &Parameter| parameter.schema.as_ref().is_some_and(is_string_schema);
    let mut merged: Vec<Parameter> = Vec::new();
    for parameter in extracted.into_iter().flatten() {
        match merged.iter().position(|seen| seen.name == parameter.name) {
            Some(slot) if placeholder(&merged[slot]) && !placeholder(&parameter) => {
                merged[slot] = parameter;
            }
            Some(_) => {}
            None => merged.push(parameter),
        }
    }
    merged
}

/// Header parameters can be declared from both typed extractors and route-site
/// `headers = [...]`. Keep the first occurrence (signature-derived parameters
/// are appended before route-site headers and usually carry the richer schema)
/// and drop later duplicates using HTTP's case-insensitive header-name rules.
/// OpenAPI forbids two parameters with the same `(name, in)` (header names
/// compare case-insensitively). The first occurrence wins and keeps its
/// position, except that one of the leading `placeholders` `{type: string}`
/// path entries (emitted when no `Path<T>` extractor types the route's
/// segments) is replaced by the first later entry for the same segment, e.g. a
/// bare `user_id: u64` argument named like `{user_id}`.
fn deduplicate_parameters(parameters: &mut Vec<Parameter>, placeholders: usize) {
    let same = |a: &Parameter, b: &Parameter| {
        a.r#in == b.r#in
            && if a.r#in == ParameterLocation::Header {
                a.name.eq_ignore_ascii_case(&b.name)
            } else {
                a.name == b.name
            }
    };
    let mut kept: Vec<Parameter> = Vec::with_capacity(parameters.len());
    let mut retyped: HashSet<usize> = HashSet::new();
    for parameter in std::mem::take(parameters) {
        match kept.iter().position(|seen| same(seen, &parameter)) {
            Some(slot) if slot < placeholders && retyped.insert(slot) => kept[slot] = parameter,
            Some(_) => {}
            None => kept.push(parameter),
        }
    }
    *parameters = kept;
}

/// `responses = [(404, NotFound)]` entry. `#[route]` asserts the type is
/// `Schema` at compile time; a type known to this crate goes through the
/// regular type conversion (so a `#[schema(name = "...")]` rename is honoured),
/// one defined elsewhere (e.g. a merged child app) keeps a plain `$ref`.
fn typed_response(
    schema_name: &str,
    description: String,
    known_schemas: &HashSet<&str>,
    struct_definitions: &std::collections::HashMap<&str, &str>,
) -> Response {
    // `schema_name` is the path as written (`errors::NotFound`): resolve it
    // like any other type reference, so a module-qualified name picks the
    // right one of two same-named renamed types (`definition_key`).
    let ty = syn::parse_str::<Type>(schema_name).ok();
    let key = match &ty {
        Some(Type::Path(type_path)) => {
            super::schema::definition_key(&type_path.path, |key| known_schemas.contains(key))
        }
        _ => None,
    }
    // No known match: a dangling `$ref` to the last segment, never one with
    // `::` in it (an invalid component key) or the space after one.
    .unwrap_or_else(|| {
        let ident = schema_name.rsplit("::").next().unwrap_or(schema_name);
        ident.trim().to_owned()
    });
    let schema = match ty {
        Some(ty) if known_schemas.contains(key.as_str()) => {
            super::schema::parse_type_to_schema_ref(&ty, known_schemas, struct_definitions)
        }
        _ => SchemaRef::Ref(Reference::schema(&key)),
    };
    let mut content = BTreeMap::new();
    content.insert(
        "application/json".to_string(),
        MediaType {
            schema: Some(schema),
            example: None,
            examples: None,
            encoding: None,
        },
    );

    Response {
        description,
        headers: None,
        content: Some(content),
        ..Default::default()
    }
}

/// Add the `Validated` envelope to a `422` the handler's error documents: a
/// new media type, or `anyOf` both schemas when they share one.
fn merge_validation_envelope(response: &mut Response) {
    let envelope = validation_error_response().content.unwrap_or_default();
    let content = response.content.get_or_insert_with(BTreeMap::new);
    for (content_type, media) in envelope {
        let Some(existing) = content.get_mut(&content_type) else {
            content.insert(content_type, media);
            continue;
        };
        existing.schema = match (existing.schema.take(), media.schema) {
            (Some(current), Some(envelope))
                if json::to_value(&current) != json::to_value(&envelope) =>
            {
                Some(SchemaRef::Inline(Box::new(Schema {
                    any_of: Some(vec![current, envelope]),
                    ..Schema::default()
                })))
            }
            (current, envelope) => envelope.or(current),
        };
    }
}

fn validation_error_response() -> Response {
    let mut error_properties = BTreeMap::new();
    error_properties.insert(
        "path".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );
    error_properties.insert(
        "message".to_string(),
        SchemaRef::Inline(Box::new(Schema::string())),
    );

    let error_item = SchemaRef::Inline(Box::new(Schema {
        schema_type: Some(SchemaType::Object),
        properties: Some(error_properties),
        required: Some(vec!["path".to_string(), "message".to_string()]),
        ..Schema::default()
    }));

    let mut response_properties = BTreeMap::new();
    response_properties.insert(
        "errors".to_string(),
        SchemaRef::Inline(Box::new(Schema {
            schema_type: Some(SchemaType::Array),
            items: Some(error_item),
            ..Schema::default()
        })),
    );

    let mut content = BTreeMap::new();
    content.insert(
        "application/json".to_string(),
        MediaType {
            schema: Some(SchemaRef::Inline(Box::new(Schema {
                schema_type: Some(SchemaType::Object),
                properties: Some(response_properties),
                required: Some(vec!["errors".to_string()]),
                ..Schema::default()
            }))),
            example: None,
            examples: None,
            encoding: None,
        },
    );

    Response {
        description: "Validation failed".to_string(),
        headers: None,
        content: Some(content),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_bare_path;
#[cfg(test)]
mod tests_extractor_wrappers;
#[cfg(test)]
mod tests_form_query;
#[cfg(test)]
mod tests_path_extractors;
#[cfg(test)]
mod tests_request_shapes;
#[cfg(test)]
mod tests_status;
#[cfg(test)]
mod tests_validated;
