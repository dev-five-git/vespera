//! The client of the endpoint, as the app sees it in the requests made for it.

use axum::{
    body::Body,
    extract::Request,
    http::{Extensions, HeaderMap, HeaderValue, Method, Uri, header, request::Parts},
};

/// The headers of an MCP request that tell of the client and not of this one message,
/// and its extensions (the peer address, the principal of a Java host, ...).
pub struct Client {
    headers: HeaderMap,
    extensions: Extensions,
}

impl Client {
    pub fn new(parts: &Parts) -> Self {
        let headers = parts.headers.iter();
        let headers = headers.filter(|(name, _)| !is_of_the_message(name.as_str()));
        Self {
            headers: headers
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            extensions: unrouted(&parts.extensions),
        }
    }

    /// A request of this client, for an answer a model can read.
    pub fn request(&self, method: Method, uri: Uri, body: Body) -> Request {
        let mut request = Request::new(body);
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        *request.headers_mut() = self.headers.clone();
        *request.extensions_mut() = self.extensions.clone();
        let accept = HeaderValue::from_static("application/json, text/plain;q=0.9, */*;q=0.8");
        request.headers_mut().insert(header::ACCEPT, accept);
        request
    }
}

/// Whether a header is about the MCP request alone: its body, its connection, the
/// answer it accepts and the web page it comes from (which the endpoint has checked).
fn is_of_the_message(name: &str) -> bool {
    const NAMES: [&str; 13] = [
        "accept",
        "accept-charset",
        "accept-encoding",
        "connection",
        "expect",
        "keep-alive",
        "last-event-id",
        "origin",
        "range",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    const FAMILIES: [&str; 4] = ["content-", "if-", "mcp-", "sec-"];
    NAMES.contains(&name) || FAMILIES.iter().any(|family| name.starts_with(family))
}

/// `extensions` without what axum's router noted of the path of the endpoint. It would
/// take that `MatchedPath` for the prefix the app is nested under, and leave
/// `OriginalUri` as it is.
///
/// axum has these types with a feature each, which any crate of the build may have
/// turned on. The glob, being nearer, names axum's; without it there is the stand-in.
fn unrouted(extensions: &Extensions) -> Extensions {
    #[allow(clippy::wildcard_imports, unused_imports)]
    use axum::extract::*;

    let mut extensions = extensions.clone();
    extensions.remove::<MatchedPath>();
    extensions.remove::<OriginalUri>();
    extensions
}

#[allow(dead_code)]
struct MatchedPath;
#[allow(dead_code)]
struct OriginalUri;
