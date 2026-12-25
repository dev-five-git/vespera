//! A tool call as a request to the route, and its response as the result of the call.

use std::{borrow::Cow, fmt::Display};

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderValue, StatusCode, Uri, header},
    response::Response,
};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    client::Client,
    media_type,
    tools::{Piece, Tool},
};

/// The argument that holds the request body.
const BODY: &str = "body";
/// The largest response a call returns.
const LIMIT: usize = 16 * 1024 * 1024;

impl Tool {
    /// The request of `client` that `arguments` make, or what is wrong with them. What
    /// the types of the handler refuse is left to it: its answer says why.
    pub fn request(
        &self,
        client: &Client,
        mut arguments: Map<String, Value>,
    ) -> Result<Request, String> {
        if let Some(name) = self
            .required
            .iter()
            .find(|name| !arguments.contains_key(*name))
        {
            return Err(format!("the argument `{name}` is missing"));
        }
        let mut uri = String::new();
        for piece in &self.path {
            match piece {
                Piece::Literal(text) => uri.push_str(text),
                Piece::Parameter(name) => {
                    encode_segment(&path_value(name, &mut arguments)?, &mut uri);
                }
                Piece::Rest(name) => {
                    let value = path_value(name, &mut arguments)?;
                    for (index, segment) in value.split('/').enumerate() {
                        uri.push_str(if index == 0 { "" } else { "/" });
                        encode_segment(segment, &mut uri);
                    }
                }
            }
        }
        let mut query = String::new();
        for name in &self.query {
            if let Some(value) = arguments.remove(name) {
                encode_pairs(name, &value, &mut query);
            }
        }
        if !query.is_empty() {
            uri = format!("{uri}?{query}");
        }
        let body = self.body.as_deref();
        let body = body.and_then(|media_type| Some((media_type, arguments.remove(BODY)?)));
        if let Some(name) = arguments.keys().next() {
            return Err(format!("there is no argument `{name}`"));
        }
        let uri =
            Uri::try_from(uri).map_err(|error| format!("the arguments make no URL: {error}"))?;
        let Some((media_type, body)) = body else {
            return Ok(client.request(self.method.clone(), uri, Body::empty()));
        };
        let body = match (media_type, &body) {
            ("application/json", body) => body.to_string(),
            ("application/x-www-form-urlencoded", Value::Object(_)) => {
                let mut pairs = String::new();
                encode_pairs("", &body, &mut pairs);
                pairs
            }
            (_, body) => text(body).into_owned(),
        };
        let length = HeaderValue::from(body.len());
        let mut request = client.request(self.method.clone(), uri, Body::from(body));
        let headers = request.headers_mut();
        headers.insert(header::CONTENT_LENGTH, length);
        if let Ok(media_type) = HeaderValue::from_str(media_type) {
            headers.insert(header::CONTENT_TYPE, media_type);
        }
        Ok(request)
    }
}

/// The text of the path argument `name`. An empty one would name another route.
fn path_value(name: &str, arguments: &mut Map<String, Value>) -> Result<String, String> {
    match arguments.remove(name) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text),
        Some(value @ (Value::Number(_) | Value::Bool(_))) => Ok(value.to_string()),
        _ => Err(format!(
            "the argument `{name}` must be a number or a text that is not empty"
        )),
    }
}

/// A scalar as the text it is in a URL or a form.
fn text(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        other => Cow::Owned(other.to_string()),
    }
}

/// Appends a path segment. Its first byte is always percent-encoded: the text of a
/// parameter must not be read as that of another route (`/users/me` beside
/// `/users/{id}`), which may be no tool at all.
fn encode_segment(segment: &str, out: &mut String) {
    if let Some((first, rest)) = segment.as_bytes().split_first() {
        encode_byte(*first, out);
        encode(rest, out);
    }
}

/// Appends `name=value`: once per element of an array, and an object as one pair per
/// member (`style: form`, `explode: true`). `null` is none.
fn encode_pairs(name: &str, value: &Value, out: &mut String) {
    match value {
        Value::Null => {}
        Value::Array(values) => values
            .iter()
            .for_each(|value| encode_pairs(name, value, out)),
        Value::Object(members) => members
            .iter()
            .for_each(|(name, value)| encode_pairs(name, value, out)),
        scalar => {
            out.push_str(if out.is_empty() { "" } else { "&" });
            encode(name.as_bytes(), out);
            out.push('=');
            encode(text(scalar).as_bytes(), out);
        }
    }
}

/// Appends `text`, all but the unreserved characters of a URL percent-encoded.
fn encode(text: &[u8], out: &mut String) {
    for &byte in text {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => encode_byte(byte, out),
        }
    }
}

fn encode_byte(byte: u8, out: &mut String) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(char::from(DIGITS[usize::from(byte >> 4)]));
    out.push(char::from(DIGITS[usize::from(byte & 15)]));
}

/// The result of `tools/call`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallResult {
    content: [Content; 1],
    is_error: bool,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content {
    Text {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    Image {
        data: String,
        mime_type: String,
    },
    #[serde(rename_all = "camelCase")]
    Audio {
        data: String,
        mime_type: String,
    },
}

impl CallResult {
    /// A call that failed, in words the model can act on.
    pub fn failed(reason: String) -> Self {
        Self {
            content: [Content::Text { text: reason }],
            is_error: true,
        }
    }

    /// The body of `response`; its status as well when that is not a success.
    pub async fn of(response: Response) -> Self {
        let (parts, body) = response.into_parts();
        let status = parts.status;
        let media_type = media_type(&parts.headers);
        if media_type == "text/event-stream" {
            return Self::failed(headed(
                status,
                "an event stream, which no tool call returns",
            ));
        }
        let Ok(body) = to_bytes(body, LIMIT).await else {
            return Self::failed(headed(status, "the response broke off, or is over 16 MiB"));
        };
        let kind = media_type.split('/').next().unwrap_or_default();
        let content = match kind {
            "image" if status.is_success() => Content::Image {
                data: BASE64_STANDARD.encode(&body),
                mime_type: media_type,
            },
            "audio" if status.is_success() => Content::Audio {
                data: BASE64_STANDARD.encode(&body),
                mime_type: media_type,
            },
            _ => {
                let size = body.len();
                let text = String::from_utf8(body.into());
                let text = text.unwrap_or_else(|_| format!("{size} bytes of {media_type}"));
                let location = parts.headers.get(header::LOCATION);
                let location = location.and_then(|location| location.to_str().ok());
                Content::Text {
                    text: match location {
                        _ if status.is_success() && !text.is_empty() => text,
                        Some(location) if status.is_redirection() => headed(status, location),
                        _ => headed(status, text),
                    },
                }
            }
        };
        Self {
            content: [content],
            is_error: status.is_client_error() || status.is_server_error(),
        }
    }
}

/// `HTTP 404 Not Found`, and `text` on the lines below.
fn headed(status: StatusCode, text: impl Display) -> String {
    format!("HTTP {status}\n{text}").trim_end().to_owned()
}

#[cfg(test)]
mod tests;
