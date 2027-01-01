//! The MCP (Model Context Protocol) endpoint: the routes flagged `#[route(.., mcp)]`
//! are its tools.
//!
//! A tool call is a request to the route itself (`call.rs`), through the finished
//! app: every layer, extractor and handler does what it does for an HTTP client. The
//! tools come the same way. The generated router hands them over on [`TOOLS_PATH`],
//! behind the layers of the app, so a client those refuse learns nothing of it.
//!
//! The two requests run one after the other, never one inside the other: a layer that
//! limits concurrency cannot end up waiting for itself.

mod call;
mod client;
#[cfg(feature = "mcp-events")]
pub mod events;
mod protocol;
mod tools;

use std::sync::{Arc, OnceLock};

use axum::{
    Extension, Router,
    body::{Body, Bytes},
    extract::{FromRequest as _, Request},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse as _, Response, Result},
    routing::{MethodRouter, get, post},
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tower_service::Service as _;

use self::{
    call::CallResult,
    client::Client,
    protocol::{Era, LEGACY, MODERN, Message, Refusal},
    tools::Tools,
};

/// Where a generated router hands its tools over, to the endpoint alone.
pub const TOOLS_PATH: &str = "/__vespera/mcp";

/// Serves the routes flagged `mcp` as the tools of an MCP server, beside the REST API
/// they already are.
///
/// ```ignore
/// /// Get a user by ID
/// #[vespera::route(get, path = "/{id}", mcp)]
/// pub async fn get_user(Path(id): Path<u32>) -> Json<User> { /* ... */ }
///
/// let app = vespera!(title = "My API").with_state(state).layer(auth);
/// let app = vespera::mcp(app, "/mcp");
/// ```
///
/// An AI client given the URL of `/mcp` (Streamable HTTP) then has a tool `get_user`
/// with the argument `id`. The tool is made of the route's part of the OpenAPI
/// document: its name is the operationId (or the one of `mcp = "name"`), its
/// description the doc comment, and its arguments are the path and query parameters
/// and, as `body`, the request body.
///
/// # A call is a request
///
/// Calling a tool sends the request an HTTP client would send, through `app` as it
/// was given: with its state and all its layers. So call `mcp` **last**, after
/// `with_state` and `layer` (and before the router is nested in another one). What
/// authenticates and limits the API then does the same for its tools:
///
/// - The headers of the MCP request (`Authorization`, `Cookie`, `X-Forwarded-For`, ...)
///   and its extensions (`ConnectInfo`, ...) are those of the call. A header or cookie
///   parameter is therefore no argument of the tool: the client sets it, not the
///   model.
/// - A `401`, or a `403` with `WWW-Authenticate`, is the answer to the MCP request
///   itself, so that the client can sign in. Every other failure is told to the model
///   as the result of its call.
/// - Before each message the layers see a `GET /__vespera/mcp` with these headers, which
///   fetches the tools; what they answer instead is the answer to the client.
///
/// A rule on paths in front of the app (nginx, Spring Security) sees `/mcp` alone.
///
/// # Protocol
///
/// The endpoint keeps no session and answers in plain JSON. It speaks the revisions
/// `2026-07-28`, `2025-11-25`, `2025-06-18` and `2025-03-26` (without its batches).
/// A request with an `Origin` header, which is one of a web page, is refused unless
/// [`McpConfig::allow_origin`] names it.
///
/// # Panics
///
/// If the path does not begin with `/`, has a parameter, or is a `POST` route already.
pub fn mcp(app: Router, config: impl Into<McpConfig>) -> Router {
    let config = config.into();
    let path = config.path;
    assert!(
        !path.contains(['{', '}']),
        "the path of an MCP endpoint has no parameters: `{path}`"
    );
    let endpoint = Endpoint {
        app: app.clone(),
        origins: config.origins.into(),
        #[cfg(feature = "mcp-events")]
        events: config.events,
    };
    app.route(&path, post(move |request| endpoint.clone().serve(request)))
}

/// The path of an MCP endpoint and the web pages that may use it, for
/// [`mcp`](fn@mcp). A path alone (`"/mcp"`) is one too.
#[derive(Clone, Debug)]
pub struct McpConfig {
    path: String,
    origins: Vec<String>,
    #[cfg(feature = "mcp-events")]
    events: Option<events::Events>,
}

impl McpConfig {
    /// An endpoint at `path` that no web page may use.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            origins: Vec::new(),
            #[cfg(feature = "mcp-events")]
            events: None,
        }
    }

    /// Lets clients subscribe to `events` at the endpoint, see
    /// [`mcp_events`](mod@crate::mcp_events).
    #[cfg(feature = "mcp-events")]
    #[cfg_attr(docsrs, doc(cfg(feature = "mcp-events")))]
    #[must_use]
    pub fn events(mut self, events: events::Events) -> Self {
        self.events = Some(events);
        self
    }

    /// Lets the web pages of `origin` (`https://app.example.com`) use the endpoint.
    ///
    /// Only an MCP client that runs in a browser needs it, and a CORS layer around the
    /// router [`mcp`](fn@mcp) returns as well.
    #[must_use]
    pub fn allow_origin(mut self, origin: impl Into<String>) -> Self {
        self.origins.push(origin.into());
        self
    }
}

impl From<&str> for McpConfig {
    fn from(path: &str) -> Self {
        Self::new(path)
    }
}

impl From<String> for McpConfig {
    fn from(path: String) -> Self {
        Self::new(path)
    }
}

/// Carries the tools from the generated router out to the endpoint.
#[derive(Clone, Default)]
struct Slot(Arc<OnceLock<Arc<Tools>>>);

/// The route of a generated router that hands the tools of `tables` over; `None` when
/// they have none.
pub fn tools_route<S>(tables: &[&str]) -> Option<MethodRouter<S>>
where
    S: Clone + Send + Sync + 'static,
{
    let tools = Arc::new(Tools::read(tables)?);
    Some(get(move |slot: Option<Extension<Slot>>| {
        let tools = Arc::clone(&tools);
        async move {
            let Some(Extension(Slot(slot))) = slot else {
                return StatusCode::NOT_FOUND;
            };
            let _ = slot.set(tools);
            StatusCode::NO_CONTENT
        }
    }))
}

#[derive(Clone)]
struct Endpoint {
    app: Router,
    origins: Arc<[String]>,
    #[cfg(feature = "mcp-events")]
    events: Option<events::Events>,
}

impl Endpoint {
    async fn serve(self, request: Request) -> Result<Response> {
        let (mut parts, body) = request.into_parts();
        self.admit(&parts.headers)?;
        let client = Client::new(&parts);
        let tools = self.tools(&client).await?;
        let headers = std::mem::take(&mut parts.headers);
        let body = Bytes::from_request(Request::from_parts(parts, body), &()).await?;
        let Some(message) = Message::read(&body)? else {
            return Ok(StatusCode::ACCEPTED.into_response());
        };
        let era = message.era(&headers)?;
        #[cfg(feature = "mcp-events")]
        if let Some(events) = &self.events
            && message.method.starts_with("events/")
        {
            let answer = self.answer_events(events, message, era, &headers, &tools, &client);
            return answer.await;
        }
        self.answer(message, era, &tools, &client).await
    }

    /// Refuses a web page nobody allowed (DNS rebinding makes any site one of the
    /// server's own), and a body that is not JSON.
    fn admit(&self, headers: &HeaderMap) -> std::result::Result<(), Refusal> {
        if let Some(origin) = headers.get(header::ORIGIN)
            && !self.origins.iter().any(|allowed| origin == allowed)
        {
            let reason = format!("Origin {origin:?} may not use this MCP server");
            return Err(Refusal::invalid(StatusCode::FORBIDDEN, reason));
        }
        if media_type(headers) != "application/json" {
            let reason = "Content-Type must be application/json";
            return Err(Refusal::invalid(StatusCode::UNSUPPORTED_MEDIA_TYPE, reason));
        }
        Ok(())
    }

    /// The tools of the app, or what its layers answer this client.
    async fn tools(&self, client: &Client) -> Result<Arc<Tools>> {
        let slot = Slot::default();
        let mut request = client.request(Method::GET, Uri::from_static(TOOLS_PATH), Body::empty());
        request.extensions_mut().insert(slot.clone());
        let response = self.ask(request).await;
        let status = response.status();
        match slot.0.get() {
            Some(tools) if status.is_success() => Ok(Arc::clone(tools)),
            None if status.is_success()
                || status == StatusCode::NOT_FOUND
                || status == StatusCode::METHOD_NOT_ALLOWED =>
            {
                Err(Refusal::no_tools().into())
            }
            _ => Err(response.into()),
        }
    }

    /// What the app answers, as to any other client.
    async fn ask(&self, request: Request) -> Response {
        let answer = self.app.clone().call(request).await;
        answer.unwrap_or_else(|never| match never {})
    }

    async fn answer(
        &self,
        message: Message,
        era: Era,
        tools: &Tools,
        client: &Client,
    ) -> Result<Response> {
        let cache = (era == Era::Modern).then_some(Cache {
            ttl_ms: 300_000,
            cache_scope: "private",
        });
        #[allow(unused_mut)] // without the events
        let mut capabilities = json!({ "tools": {} });
        #[cfg(feature = "mcp-events")]
        if self.events.is_some() {
            events::announce(&mut capabilities);
        }
        let instructions = tools.instructions.as_deref();
        Ok(match (message.method.as_str(), era) {
            ("tools/call", _) => return self.call(message, era, tools, client).await,
            ("tools/list", _) => {
                let tools_shown = tools.shown().collect();
                message.reply(
                    era,
                    tools,
                    ToolList {
                        tools: tools_shown,
                        cache,
                    },
                )
            }
            ("server/discover", Era::Modern) => {
                let supported_versions = std::iter::once(MODERN).chain(LEGACY).collect();
                let about = About {
                    supported_versions,
                    capabilities,
                    instructions,
                    cache,
                };
                message.reply(era, tools, about)
            }
            ("initialize", Era::Legacy) => {
                let asked = message
                    .params
                    .get("protocolVersion")
                    .and_then(Value::as_str);
                let protocol_version = LEGACY.into_iter().find(|version| asked == Some(version));
                let welcome = Welcome {
                    protocol_version: protocol_version.unwrap_or(LEGACY[0]),
                    capabilities,
                    server_info: &tools.server,
                    instructions,
                };
                message.reply(era, tools, welcome)
            }
            ("ping", Era::Legacy) => message.reply(era, tools, Map::new()),
            _ => return Err(message.unknown_method(era).into()),
        })
    }

    async fn call(
        &self,
        mut message: Message,
        era: Era,
        tools: &Tools,
        client: &Client,
    ) -> Result<Response> {
        let arguments = match message.params.remove("arguments") {
            None => Map::new(),
            Some(Value::Object(arguments)) => arguments,
            Some(_) => {
                return Err(message
                    .invalid_params("`arguments` must be an object")
                    .into());
            }
        };
        let Some(Value::String(name)) = message.params.get("name") else {
            return Err(message
                .invalid_params("`name` must be the name of a tool")
                .into());
        };
        let Some(tool) = tools.get(name) else {
            return Err(message
                .invalid_params(format!("Unknown tool: {name}"))
                .into());
        };
        let result = match tool.request(client, arguments) {
            Err(mistake) => CallResult::failed(mistake),
            Ok(request) => {
                let response = self.ask(request).await;
                if asks_to_sign_in(&response) {
                    return Ok(response);
                }
                CallResult::of(response).await
            }
        };
        Ok(message.reply(era, tools, result))
    }
}

/// Whether the HTTP client, not the model, has to do something about `response`.
fn asks_to_sign_in(response: &Response) -> bool {
    let status = response.status();
    let challenges = response.headers().contains_key(header::WWW_AUTHENTICATE);
    status == StatusCode::UNAUTHORIZED || (status == StatusCode::FORBIDDEN && challenges)
}

/// The media type of the body, in lower case and without its parameters.
fn media_type(headers: &HeaderMap) -> String {
    let value = headers.get(header::CONTENT_TYPE);
    let value = value
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let essence = value.split(';').next().unwrap_or_default();
    essence.trim().to_ascii_lowercase()
}

/// The result of `tools/list`.
#[derive(Serialize)]
struct ToolList<'a> {
    tools: Vec<&'a Value>,
    #[serde(flatten)]
    cache: Option<Cache>,
}

/// The result of `server/discover`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct About<'a> {
    supported_versions: Vec<&'static str>,
    capabilities: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    #[serde(flatten)]
    cache: Option<Cache>,
}

/// The result of `initialize`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Welcome<'a> {
    protocol_version: &'static str,
    capabilities: Value,
    server_info: &'a tools::Server,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
}

/// How long a client may keep what the endpoint says of itself. It changes with a new
/// version of the app only; the layers may show it to some clients and not to others.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cache {
    ttl_ms: u32,
    cache_scope: &'static str,
}

#[cfg(test)]
mod tests;
