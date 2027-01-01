//! `mcp_events![TaskAssigned(TaskFilter), ..]`: the events of the MCP endpoint, with the
//! JSON Schemas of what they tell and of what a subscription may ask for.
//!
//! Each event is documented as a route that takes its arguments and returns it. Its
//! schemas are then the ones the OpenAPI document has for such a request and such a
//! response, by the same code: optional in the arguments is what serde reads as absent,
//! and the payload is what serde writes.

use std::collections::HashMap;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::{Value, json};
use syn::{
    parse::{Parse, ParseStream},
    punctuated::Punctuated,
};
use vespera_core::{OpenApi, schema::split_schema_ref};

use super::tools::{component, definitions, own_definitions};
use crate::{
    gather::Gather as _,
    metadata::{CollectedMetadata, RouteMetadata, StructMetadata},
    openapi_generator::try_generate_openapi_doc_with_metadata,
    route_impl::StoredRouteInfo,
    schema_macro::{call_site_module, crate_layout::call_site_file},
    vespera_impl::json as text,
};

/// The input of the macro.
pub struct EventList(Vec<Event>);

/// `TaskAssigned` or `TaskAssigned(TaskFilter)`.
struct Event {
    payload: syn::Path,
    arguments: Option<syn::Type>,
}

impl Parse for EventList {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let events = Punctuated::<Event, syn::Token![,]>::parse_terminated(input)?;
        Ok(Self(events.into_iter().into_list()))
    }
}

impl Parse for Event {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let payload = input.call(syn::Path::parse_mod_style)?;
        let mut arguments = None;
        if input.peek(syn::token::Paren) {
            let inside;
            syn::parenthesized!(inside in input);
            arguments = Some(inside.parse()?);
            if !inside.is_empty() {
                return Err(inside.error("an event has one type of arguments"));
            }
        }
        Ok(Self { payload, arguments })
    }
}

/// The `EventTypes` of `events`, by the types `schemas` of the crate.
pub fn event_types(
    events: &EventList,
    schemas: &HashMap<String, StructMetadata>,
) -> syn::Result<TokenStream> {
    let doc = document(events, schemas)?;
    let added = events.0.iter().enumerate().map(|(index, event)| {
        let table = event.table(&doc, index)?;
        let table = text::to_string(&table).map_err(crate::error::err_call_site)?;
        let payload = &event.payload;
        Ok(event.arguments.as_ref().map_or_else(
            || quote!(.plain::<#payload>(#table)),
            |arguments| quote!(.with::<#payload, #arguments>(#table)),
        ))
    });
    let added = added.collect::<syn::Result<Vec<_>>>()?;
    Ok(quote!(::vespera::mcp_events::EventTypes::new() #(#added)*))
}

/// Where the event number `index` is documented.
fn path(index: usize) -> String {
    format!("/{index}")
}

/// The document with a route for each of `events`.
fn document(events: &EventList, schemas: &HashMap<String, StructMetadata>) -> syn::Result<OpenApi> {
    let file = call_site_file();
    let file = file.map(|file| file.to_string_lossy().into_owned());
    let module = call_site_module().unwrap_or_default();
    let module = module.into_iter().skip(1).into_list().join("::");
    let mut metadata = CollectedMetadata::new();
    let mut names = schemas.keys().into_list();
    names.sort_unstable();
    metadata.structs = names
        .into_iter()
        .map(|name| schemas[name].clone())
        .into_list();
    let mut stored = Vec::new();
    for (index, event) in events.0.iter().enumerate() {
        let name = format_ident!("__vespera_mcp_event_{index}");
        let payload = &event.payload;
        let arguments = event.arguments.iter();
        let signature = quote! {
            fn #name(#(arguments: vespera::axum::Json<#arguments>)*) -> vespera::axum::Json<#payload>
        };
        stored.push(StoredRouteInfo {
            fn_name: name.to_string(),
            method: Some("post".to_owned()),
            file_path: file.clone(),
            fn_sig_str: signature.to_string(),
            ..StoredRouteInfo::default()
        });
        metadata.routes.push(RouteMetadata {
            method: "post".to_owned(),
            path: path(index),
            function_name: name.to_string(),
            module_path: module.clone(),
            file_path: file.clone().unwrap_or_default(),
            success_status: None,
            error_status: None,
            typed_responses: None,
            tags: None,
            security: None,
            headers: Vec::new(),
            operation_id: None,
            summary: None,
            request_example: None,
            response_example: None,
            deprecated: false,
            mcp: None,
            description: None,
        });
    }
    let parsed = Some(HashMap::new());
    try_generate_openapi_doc_with_metadata(None, None, None, None, &metadata, parsed, &stored)
}

impl Event {
    /// What `events/list` says of this one, but for its name, which the type has.
    fn table(&self, doc: &OpenApi, index: usize) -> syn::Result<Value> {
        let operation = doc
            .paths
            .get(&path(index))
            .and_then(|item| item.post.as_ref());
        let operation = operation.ok_or_else(|| {
            syn::Error::new_spanned(&self.payload, "mcp_events!: this event is not documented")
        })?;
        let response = operation.responses.get("200");
        let content = response.and_then(|response| response.content.as_ref());
        let payload = content.and_then(|content| content.get("application/json"));
        let payload = payload.and_then(|payload| payload.schema.as_ref());
        let payload = payload.and_then(|schema| text::to_value(schema));
        let payload = own_schema(doc, payload, &self.payload)?;
        let mut input = json!({ "type": "object", "additionalProperties": false });
        if let Some(arguments) = &self.arguments {
            let content = operation.request_body.as_ref().map(|body| &body.content);
            let schema = content.and_then(|content| content.get("application/json"));
            let schema = schema.and_then(|content| content.schema.as_ref());
            let schema = schema.and_then(|schema| text::to_value(schema));
            input = own_schema(doc, schema, arguments)?;
            // Members of an `allOf` would be unknown to it.
            if input.get("allOf").is_none() && input.get("additionalProperties").is_none() {
                input["additionalProperties"] = json!(false);
            }
        }
        Ok(json!({
            "description": payload.get("description"),
            "inputSchema": input,
            "payloadSchema": payload,
        }))
    }
}

/// `schema`, the one of `ty`, as one that stands alone: an object, with all it refers to in
/// its `$defs`.
fn own_schema(
    doc: &OpenApi,
    schema: Option<Value>,
    ty: &impl quote::ToTokens,
) -> syn::Result<Value> {
    let mut schema = schema.unwrap_or_default();
    if let Some(reference) = schema["$ref"].as_str()
        && let Some((name, _)) = split_schema_ref(reference)
    {
        schema = component(doc, &name).unwrap_or_default();
    } else if schema.get("properties").is_none() && schema.get("allOf").is_none() {
        // What the document has for a type it does not know.
        schema = Value::Null;
    }
    let is_object = schema["type"] == "object" || schema.get("allOf").is_some();
    if !is_object {
        let name = ty.to_token_stream().to_string().replace(' ', "");
        return Err(syn::Error::new_spanned(
            ty,
            format!(
                "mcp_events!: `{name}` is no struct the document knows: it needs named fields and \
                 `#[derive(vespera::Schema)]`, and the `mod` it is in has to stand above the one \
                 that calls `mcp_events!`"
            ),
        ));
    }
    schema["type"] = json!("object");
    let mut wanted = Vec::new();
    own_definitions(&mut schema, &mut wanted);
    let definitions = definitions(doc, wanted);
    if !definitions.is_empty() {
        schema["$defs"] = Value::Object(definitions);
    }
    Ok(schema)
}

#[cfg(test)]
mod tests;
