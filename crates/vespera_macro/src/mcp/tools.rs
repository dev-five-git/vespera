//! The MCP tools of the flagged routes, made of their operations in the OpenAPI
//! document.
//!
//! [`table`] writes them as one JSON text, which the router embeds and the
//! runtime (`crates/vespera/src/mcp/tools.rs`) reads when the router is built. Per
//! tool it holds what `tools/list` shows of it, and how a call becomes a request.

use std::collections::HashMap;

use proc_macro2::TokenStream;
use quote::quote;
use serde_json::{Map, Value, json};
use vespera_core::{
    OpenApi,
    route::{HttpMethod, Operation, ParameterLocation, RequestBody},
    schema::{escape_schema_name, split_schema_ref},
};

use crate::{
    error::{MacroResult, err_call_site},
    gather::Gather as _,
    metadata::{CollectedMetadata, RouteMetadata},
    parser::openapi_path_template,
    router_codegen::walk_schemas,
    vespera_impl::json,
};

/// The request bodies a call can send, the preferred one first.
const BODIES: [&str; 3] = [
    "application/json",
    "application/x-www-form-urlencoded",
    "text/plain",
];

/// The argument that holds the request body.
const BODY: &str = "body";

/// The rest of `mcp` / `mcp = "tool_name"`: the name, empty without one.
pub fn parse_flag(input: syn::parse::ParseStream, _: &syn::Ident) -> syn::Result<String> {
    if !input.peek(syn::Token![=]) {
        return Ok(String::new());
    }
    input.parse::<syn::Token![=]>()?;
    let name: syn::LitStr = input.parse()?;
    if is_tool_name(&name.value()) {
        return Ok(name.value());
    }
    Err(syn::Error::new(
        name.span(),
        format!("#[route] `mcp`: `{}` is not {TOOL_NAME}", name.value()),
    ))
}

/// What the specification asks of a tool name.
const TOOL_NAME: &str = "a tool name (1 to 128 ASCII letters, digits, `_`, `-` and `.`)";

fn is_tool_name(name: &str) -> bool {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.');
    (1..=128).contains(&name.len()) && name.bytes().all(allowed)
}

/// `.mcp(&[..])`: the router has the tools of its own routes, `tools` (the text
/// of a [`table`]), and those of the apps merged into it at hand for
/// `vespera::mcp`. `None` when there can be none.
pub fn mount(tools: &str, merge_apps: &[syn::Path]) -> Option<TokenStream> {
    let mut tables = Vec::new();
    if !tools.is_empty() {
        tables.push(quote!(#tools));
    }
    for app in merge_apps {
        tables.push(quote!(#app::__VESPERA_MCP));
    }
    (!tables.is_empty()).then(|| quote!(.mcp(&[#(#tables),*])))
}

/// The constant of an exported app a parent's [`mount`] reads.
pub fn export(tools: &str) -> TokenStream {
    quote! {
        /// The MCP tools of this app, served by the app that merges it.
        #[doc(hidden)]
        pub const __VESPERA_MCP: &'static str = #tools;
    }
}

/// The name, version and purpose of the app `doc` describes and its tools, as
/// JSON text: one tool per flagged route of `metadata` in `doc`, in their order.
/// Empty without one, unless the tools of merged apps can join it (`merges`).
pub fn table(doc: &OpenApi, metadata: &CollectedMetadata, merges: bool) -> MacroResult<String> {
    let mut tools = Vec::new();
    let mut handlers: HashMap<String, String> = HashMap::new();
    for route in metadata.routes.iter().filter(|route| route.mcp.is_some()) {
        let Some(tool) = Tool::of(doc, route) else { continue };
        let name = tool.name()?;
        if let Some(other) = handlers.insert(name.clone(), tool.handler()) {
            return Err(tool.refused(&format!(
                "`{other}` is an MCP tool named `{name}` too; name one of them with `mcp = \"...\"`"
            )));
        }
        tools.push(tool.entry(&name)?);
    }
    if tools.is_empty() && !merges {
        return Ok(String::new());
    }
    let app = json!({
        "name": doc.info.title,
        "version": doc.info.version,
        "instructions": doc.info.description,
        "tools": tools,
    });
    json::to_string(&app).map_err(err_call_site)
}

/// A flagged route and its operation.
struct Tool<'a> {
    doc: &'a OpenApi,
    route: &'a RouteMetadata,
    method: HttpMethod,
    operation: &'a Operation,
}

/// The arguments of a tool: the root of its `inputSchema`.
#[derive(Default)]
struct Arguments {
    properties: Map<String, Value>,
    required: Vec<String>,
    /// The components the properties refer to, not looked up yet.
    wanted: Vec<String>,
}

impl<'a> Tool<'a> {
    /// `None` for a route the document does not describe.
    fn of(doc: &'a OpenApi, route: &'a RouteMetadata) -> Option<Self> {
        let method = HttpMethod::try_from(route.method.as_str()).ok()?;
        let item = doc.paths.get(&openapi_path_template(&route.path))?;
        let (_, operation) = item.operations().find(|(served, _)| *served == method)?;
        Some(Self {
            doc,
            route,
            method,
            operation,
        })
    }

    /// `module::path::handler`.
    fn handler(&self) -> String {
        let module = &self.route.module_path;
        let separator = if module.is_empty() { "" } else { "::" };
        format!("{module}{separator}{}", self.route.function_name)
    }

    fn refused(&self, reason: &str) -> syn::Error {
        err_call_site(format!(
            "#[route(.., mcp)] on `{}` (`{} {}`): {reason}",
            self.handler(),
            self.method,
            self.route.path,
        ))
    }

    /// The name the flag gives, else the operationId.
    fn name(&self) -> MacroResult<String> {
        let given = self.route.mcp.as_deref().unwrap_or_default();
        if !given.is_empty() {
            return Ok(given.to_owned());
        }
        let id = self.operation.operation_id.clone().unwrap_or_default();
        if is_tool_name(&id) {
            return Ok(id);
        }
        Err(self.refused(&format!(
            "its operationId `{id}` is not {TOOL_NAME}; name the tool with `mcp = \"...\"`"
        )))
    }

    /// What the runtime reads of this tool.
    fn entry(&self, name: &str) -> MacroResult<Value> {
        let mut media_types = self.operation.responses.values();
        if media_types.any(|response| {
            let content = response.content.as_ref();
            content.is_some_and(|content| content.contains_key("text/event-stream"))
        }) {
            return Err(self.refused("an MCP tool cannot answer with an event stream; drop `mcp`"));
        }
        let mut arguments = Arguments::default();
        let mut query = Vec::new();
        for parameter in self.operation.parameters.iter().flatten() {
            match parameter.r#in {
                ParameterLocation::Path => {}
                ParameterLocation::Query => query.push(parameter.name.clone()),
                // Set by the client or a proxy, never by the model: a call has the
                // headers of the MCP request.
                ParameterLocation::Header | ParameterLocation::Cookie => continue,
            }
            let schema = parameter.schema.as_ref();
            let schema = schema.and_then(|schema| json::to_value(schema));
            let description = parameter.description.as_deref();
            let required = parameter.required == Some(true);
            self.add(&mut arguments, &parameter.name, schema, description, required)?;
        }
        let mut body = None;
        if let Some(request_body) = &self.operation.request_body {
            let (media_type, schema) = self.body(request_body)?;
            let description = request_body.description.as_deref();
            let required = request_body.required == Some(true);
            self.add(&mut arguments, BODY, schema, description, required)?;
            body = Some(media_type);
        }
        let mut shown = json!({
            "name": name,
            "description": self.description(),
            "inputSchema": self.input_schema(arguments),
            "annotations": self.annotations(),
        });
        // A summary alone is the description already, and may be a long one.
        if let (Some(summary), Some(_)) = (&self.operation.summary, &self.operation.description) {
            shown["title"] = json!(summary);
        }
        Ok(json!({
            "method": self.method.as_str(),
            "path": self.route.path,
            "query": query,
            "body": body,
            "tool": shown,
        }))
    }

    /// The media type a call sends of `body`, and its schema.
    fn body(&self, body: &RequestBody) -> MacroResult<(&'static str, Option<Value>)> {
        for media_type in BODIES {
            if let Some(content) = body.content.get(media_type) {
                let schema = content.schema.as_ref();
                return Ok((media_type, schema.and_then(|schema| json::to_value(schema))));
            }
        }
        let media_types = body.content.keys().cloned().into_list().join("`, `");
        Err(self.refused(&format!(
            "an MCP tool cannot send a `{media_types}` body (only JSON, a form or plain text); \
             drop `mcp`"
        )))
    }

    fn add(
        &self,
        arguments: &mut Arguments,
        name: &str,
        schema: Option<Value>,
        description: Option<&str>,
        required: bool,
    ) -> MacroResult<()> {
        let mut schema = schema.unwrap_or_else(|| json!({}));
        own_definitions(&mut schema, &mut arguments.wanted);
        if let (Value::Object(schema), Some(description)) = (&mut schema, description) {
            schema.insert("description".to_owned(), json!(description));
        }
        if required {
            arguments.required.push(name.to_owned());
        }
        if arguments.properties.insert(name.to_owned(), schema).is_none() {
            return Ok(());
        }
        Err(self.refused(&format!(
            "two of its arguments are named `{name}` (path and query parameters and the request \
             body, `{BODY}`, are the arguments of one MCP tool); rename one or drop `mcp`"
        )))
    }

    /// The JSON Schema of the arguments, with every component they refer to.
    fn input_schema(&self, arguments: Arguments) -> Value {
        let Arguments {
            properties,
            required,
            mut wanted,
        } = arguments;
        let components = self.doc.components.as_ref();
        let components = components.and_then(|components| components.schemas.as_ref());
        let mut definitions = Map::new();
        while let Some(name) = wanted.pop() {
            if definitions.contains_key(&name) {
                continue;
            }
            let component = components.and_then(|components| components.get(&name));
            let component = component.and_then(|component| json::to_value(component));
            let mut component = component.unwrap_or(Value::Bool(true));
            own_definitions(&mut component, &mut wanted);
            definitions.insert(name, component);
        }
        let mut schema = json!({ "type": "object", "additionalProperties": false });
        if !properties.is_empty() {
            schema["properties"] = Value::Object(properties);
        }
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        if !definitions.is_empty() {
            schema["$defs"] = Value::Object(definitions);
        }
        schema
    }

    /// The doc comment of the handler, or its method and path.
    fn description(&self) -> String {
        let operation = self.operation;
        let texts = [operation.summary.as_deref(), operation.description.as_deref()];
        let texts = texts.into_iter().flatten().into_list();
        if texts.is_empty() {
            return format!("{} {}", self.method, self.route.path);
        }
        texts.join("\n\n")
    }

    /// What the method says of the effects of a call.
    fn annotations(&self) -> Value {
        match self.method {
            HttpMethod::Get | HttpMethod::Head | HttpMethod::Options | HttpMethod::Trace => {
                json!({ "readOnlyHint": true })
            }
            HttpMethod::Put | HttpMethod::Delete => {
                json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true })
            }
            HttpMethod::Post | HttpMethod::Patch => {
                json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false })
            }
        }
    }
}

/// Points the references of `schema` to components at the `$defs` of the tool, and
/// adds the components to `wanted`.
fn own_definitions(schema: &mut Value, wanted: &mut Vec<String>) {
    walk_schemas(schema, false, &mut |object| {
        // Not a keyword of JSON Schema, and its `mapping` is references too.
        object.remove("discriminator");
        if let Some(Value::String(reference)) = object.get_mut("$ref")
            && let Some((name, suffix)) = split_schema_ref(reference)
        {
            *reference = format!("#/$defs/{}{suffix}", escape_schema_name(&name));
            wanted.push(name);
        }
    });
}

#[cfg(test)]
mod tests;
