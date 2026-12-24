//! The second spelling of a route path.
//!
//! axum compares a route with the path of a request as it was sent, and a URL
//! client percent-encodes some characters before it sends one: every browser
//! asks for `/%ED%95%9C`, never for `/한`, and for `/%7Bx%7D`, never for `/{x}`
//! (`path = "/{{x}}"`). Such a route was documented and answered `404` to all of
//! them, so it is mounted under both spellings: as it is written and as
//! clients send it.

use std::{collections::HashMap, fmt::Write as _};

use crate::{metadata::CollectedMetadata, openapi_generator::RouteClaims};

/// The second spelling of the routes that have one, by method and path.
pub(super) type Spellings<'a> = HashMap<(&'a str, &'a str), String>;

/// The [`Spellings`] of the routes in `metadata` (none in the usual app). One
/// that another route or a documentation route (`doc_urls`) serves, or would
/// clash with, is left out: axum panics on the pair when the router is built.
pub(super) fn second_spellings<'a>(
    metadata: &'a CollectedMetadata,
    doc_urls: [Option<&'a str>; 3],
) -> Spellings<'a> {
    let ungated = metadata
        .routes
        .iter()
        .map(|route| (&route.method, &route.path));
    let gated = metadata
        .cfg_routes
        .iter()
        .map(|route| (&route.method, &route.path));
    let routes = ungated
        .chain(gated)
        .map(|(method, path)| (method.as_str(), path.as_str()));
    let mut spellings = Spellings::new();
    let mut claims = None;
    for (method, path) in routes.clone() {
        let Some(sent) = sent_spelling(path) else {
            continue;
        };
        let claims = claims.get_or_insert_with(|| {
            let documentation = doc_urls.into_iter().flatten().map(|url| ("get", url));
            claims_as_written(routes.clone().chain(documentation))
        });
        // `contains_key`: one route under two exclusive gates claims it once.
        if !spellings.contains_key(&(method, path)) && claims.claim(method, &sent, path).is_ok() {
            spellings.insert((method, path), sent);
        }
    }
    spellings
}

/// Every path the router mounts as written. [`RouteClaims`] reads `{{` as the
/// `%7B` of the other spelling, so a literal brace is another character here.
fn claims_as_written<'a>(routes: impl Iterator<Item = (&'a str, &'a str)>) -> RouteClaims {
    let mut claims = RouteClaims::default();
    for (method, path) in routes {
        let path = path.replace("{{", "\u{e000}").replace("}}", "\u{e001}");
        // Two routes that clash as written are an error of their own.
        let _ = claims.claim(method, &path, "");
    }
    claims
}

/// `path` as a URL client sends it, when that is another text: outside the
/// parameters, a literal brace and every character of the URL standard's path
/// percent-encode set but `?` and `#` (they end a path) are percent-encoded.
fn sent_spelling(path: &str) -> Option<String> {
    let as_written = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '<' | '>' | '^' | '`');
    if path.chars().all(as_written) && !path.contains("{{") && !path.contains("}}") {
        return None;
    }
    let mut sent = String::new();
    let mut in_parameter = false;
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        let keep = match c {
            '{' | '}' if !in_parameter && chars.next_if_eq(&c).is_some() => false,
            '{' | '}' => {
                in_parameter = c == '{';
                true
            }
            c => in_parameter || as_written(c),
        };
        if keep {
            sent.push(c);
            continue;
        }
        for byte in c.encode_utf8(&mut [0; 4]).bytes() {
            let _ = write!(sent, "%{byte:02X}");
        }
    }
    (sent != path).then_some(sent)
}
