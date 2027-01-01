//! JSON-RPC, and what the MCP revisions ask of a request before it is answered.

use std::borrow::Cow;

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::tools::{Server, Tools};

/// The revision whose requests say all about themselves.
pub const MODERN: &str = "2026-07-28";
/// The revisions that begin with `initialize`, the newest first.
pub const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;
const HEADER_MISMATCH: i32 = -32020;
const UNSUPPORTED_VERSION: i32 = -32022;

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

/// The rules a request is answered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    Modern,
    Legacy,
}

/// A JSON-RPC request.
#[derive(Debug)]
pub struct Message {
    id: Value,
    pub method: String,
    pub params: Map<String, Value>,
}

impl Message {
    /// The request in `body`; `None` for a notification, which gets no answer.
    pub fn read(body: &[u8]) -> Result<Option<Self>, Refusal> {
        let invalid = |reason: &'static str| Refusal::invalid(StatusCode::BAD_REQUEST, reason);
        let message = serde_json::from_slice(body)
            .map_err(|error| Refusal::new(PARSE_ERROR, format!("Parse error: {error}")))?;
        let Value::Object(mut message) = message else {
            return Err(invalid("the body must be one JSON-RPC message"));
        };
        if message
            .get("jsonrpc")
            .is_none_or(|version| version != "2.0")
        {
            return Err(invalid("`jsonrpc` must be \"2.0\""));
        }
        let Some(Value::String(method)) = message.remove("method") else {
            return Err(invalid("`method` must be a string"));
        };
        let id = match message.remove("id") {
            None => return Ok(None),
            Some(id) if id.is_string() || id.is_number() => id,
            Some(_) => return Err(invalid("`id` must be a string or a number")),
        };
        let params = message.remove("params");
        let mut message = Self {
            id,
            method,
            params: Map::new(),
        };
        match params {
            None => {}
            Some(Value::Object(params)) => message.params = params,
            Some(_) => return Err(message.refused(INVALID_PARAMS, "`params` must be an object")),
        }
        Ok(Some(message))
    }

    /// The rules of the revision the request names, once it keeps them.
    pub fn era(&self, headers: &HeaderMap) -> Result<Era, Refusal> {
        let meta = self.params.get("_meta");
        let named = meta.and_then(|meta| meta.get(META_VERSION)?.as_str());
        let header = headers.get("mcp-protocol-version");
        let header = header.map(|value| value.to_str().unwrap_or_default());
        match (named, header) {
            (Some(version), _) if !LEGACY.contains(&version) => {
                self.check_modern(version, headers)?;
                Ok(Era::Modern)
            }
            // The handshake negotiates the version; a client older than the header
            // sends none.
            _ if self.method == "initialize" => Ok(Era::Legacy),
            (_, None) => Ok(Era::Legacy),
            (_, Some(version)) if LEGACY.contains(&version) => Ok(Era::Legacy),
            (_, Some(MODERN)) => {
                let reason = format!("`params._meta` must have `{META_VERSION}`");
                Err(self.refused(INVALID_PARAMS, reason))
            }
            (_, Some(version)) => Err(self.unsupported(version)),
        }
    }

    fn check_modern(&self, version: &str, headers: &HeaderMap) -> Result<(), Refusal> {
        self.check_header(headers, "MCP-Protocol-Version", version)?;
        if version != MODERN {
            return Err(self.unsupported(version));
        }
        self.check_header(headers, "Mcp-Method", &self.method)?;
        if self.method == "tools/call" {
            let name = self.params.get("name").and_then(Value::as_str);
            self.check_header(headers, "Mcp-Name", name.unwrap_or_default())?;
        }
        let capabilities = self.params["_meta"].get(META_CAPABILITIES);
        if capabilities.is_some_and(Value::is_object) {
            return Ok(());
        }
        let reason = format!("`params._meta` must have `{META_CAPABILITIES}`");
        Err(self.refused(INVALID_PARAMS, reason))
    }

    /// Proxies route by the headers, the endpoint by the body: they must agree.
    pub fn check_header(
        &self,
        headers: &HeaderMap,
        name: &str,
        value: &str,
    ) -> Result<(), Refusal> {
        let header = headers
            .get(name)
            .map(|header| header.to_str().unwrap_or_default());
        let reason = match header.map(decoded) {
            Some(header) if header == value => return Ok(()),
            Some(header) => format!(
                "Header mismatch: {name} header value '{header}' does not match body value \
                 '{value}'"
            ),
            None => format!("Header mismatch: the {name} header is missing"),
        };
        Err(self.refused(HEADER_MISMATCH, reason))
    }

    fn unsupported(&self, version: &str) -> Refusal {
        let mut supported = vec![MODERN];
        supported.extend(LEGACY);
        let mut refusal = self.refused(UNSUPPORTED_VERSION, "Unsupported protocol version");
        refusal.data = Some(json!({ "supported": supported, "requested": version }));
        refusal
    }

    pub fn unknown_method(&self, era: Era) -> Refusal {
        let reason = format!("Method not found: {}", self.method);
        let mut refusal = self.refused(METHOD_NOT_FOUND, reason);
        refusal.status = match era {
            Era::Modern => StatusCode::NOT_FOUND,
            Era::Legacy => StatusCode::OK,
        };
        refusal
    }

    /// A request that was understood and cannot be done.
    pub fn invalid_params(&self, reason: impl Into<Cow<'static, str>>) -> Refusal {
        let mut refusal = self.refused(INVALID_PARAMS, reason);
        refusal.status = StatusCode::OK;
        refusal
    }

    /// The same, in the words of the events extension.
    #[cfg(feature = "mcp-events")]
    pub fn refuse(&self, code: i32, reason: &'static str, data: Option<Value>) -> Refusal {
        let mut refusal = self.refused(code, reason);
        refusal.status = StatusCode::OK;
        refusal.data = data;
        refusal
    }

    fn refused(&self, code: i32, reason: impl Into<Cow<'static, str>>) -> Refusal {
        let mut refusal = Refusal::new(code, reason);
        refusal.id = Some(self.id.clone());
        refusal
    }

    /// `result` as the answer.
    pub fn reply(&self, era: Era, tools: &Tools, result: impl Serialize) -> Response {
        let modern = era == Era::Modern;
        let result = Complete {
            result_type: modern.then_some("complete"),
            result,
            meta: modern.then_some(Meta {
                server: &tools.server,
            }),
        };
        Json(Answer {
            jsonrpc: "2.0",
            id: Some(&self.id),
            outcome: Outcome::Result(result),
        })
        .into_response()
    }
}

/// A header value as the text it stands for (`=?base64?..?=` for one that is not
/// plain ASCII).
fn decoded(value: &str) -> Cow<'_, str> {
    let encoded = value.strip_prefix("=?base64?");
    let encoded = encoded.and_then(|value| value.strip_suffix("?="));
    let bytes = encoded.and_then(|encoded| BASE64_STANDARD.decode(encoded).ok());
    let text = bytes.and_then(|bytes| String::from_utf8(bytes).ok());
    text.map_or(Cow::Borrowed(value), Cow::Owned)
}

/// A JSON-RPC error, and the HTTP status that carries it.
#[derive(Debug)]
pub struct Refusal {
    status: StatusCode,
    id: Option<Value>,
    code: i32,
    message: Cow<'static, str>,
    data: Option<Value>,
}

impl Refusal {
    fn new(code: i32, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            id: None,
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Of a body or a client that gets no further.
    pub fn invalid(status: StatusCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            status,
            ..Self::new(INVALID_REQUEST, message)
        }
    }

    /// Of an endpoint around a router that has no tools.
    pub fn no_tools() -> Self {
        let message = "this app has no MCP tools: flag a route with `#[vespera::route(.., mcp)]`, \
                       and give `vespera::mcp` the router of `vespera!` itself, not one it is \
                       nested in";
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            ..Self::new(INTERNAL_ERROR, message)
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let error = Failure {
            code: self.code,
            message: &self.message,
            data: self.data,
        };
        let answer = Answer::<()> {
            jsonrpc: "2.0",
            id: self.id.as_ref(),
            outcome: Outcome::Error(error),
        };
        (self.status, Json(answer)).into_response()
    }
}

/// A JSON-RPC response.
#[derive(Serialize)]
struct Answer<'a, T> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a Value>,
    #[serde(flatten)]
    outcome: Outcome<'a, T>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome<'a, T> {
    Result(Complete<'a, T>),
    Error(Failure<'a>),
}

#[derive(Serialize)]
struct Failure<'a> {
    code: i32,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

/// A result, with what [`Era::Modern`] adds to each.
#[derive(Serialize)]
struct Complete<'a, T> {
    #[serde(rename = "resultType", skip_serializing_if = "Option::is_none")]
    result_type: Option<&'static str>,
    #[serde(flatten)]
    result: T,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    meta: Option<Meta<'a>>,
}

#[derive(Serialize)]
struct Meta<'a> {
    #[serde(rename = "io.modelcontextprotocol/serverInfo")]
    server: &'a Server,
}
