//! Runtime half of the `docs_url` / `redoc_url` / `spec_url` routes that
//! `vespera!` emits (private: only generated code names it).
//!
//! Each route keeps its document in a `static` [`CachedDocument`](crate::__docs::CachedDocument): built on
//! the first request (the Swagger UI / ReDoc page rendered from the spec, or
//! the spec itself), then served for the rest of the process as a
//! `&'static str` body with a strong `ETag`. A request whose `If-None-Match`
//! names that tag (or `*`) gets `304 Not Modified` and no body, so a browser
//! re-fetching an unchanged spec or page transfers no document bytes.

use std::{borrow::Cow, sync::OnceLock};

use axum::{
    body::Body,
    extract::Request,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CONTENT_TYPE, ETAG, IF_NONE_MATCH},
    },
    response::Response,
};

/// A document served by one generated docs route (see the module docs).
pub struct CachedDocument {
    entry: OnceLock<Entry>,
}

struct Entry {
    body: Cow<'static, str>,
    /// `"<fnv1a-64 of the body, 16 hex digits>-<length, hex>"`.
    etag: HeaderValue,
}

impl Entry {
    fn new(body: Cow<'static, str>) -> Self {
        let etag = format!("\"{:016x}-{:x}\"", fnv1a64(body.as_bytes()), body.len());
        Self {
            etag: HeaderValue::try_from(etag)
                .expect("hex digits and quotes are a valid header value"),
            body,
        }
    }
}

impl CachedDocument {
    /// An empty slot; the document is built by the first [`Self::respond`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entry: OnceLock::new(),
        }
    }

    /// The response to `request`: `200` with the document (built by `build`
    /// on the first call) as `content_type`, or `304` without a body when
    /// `If-None-Match` matches. Both carry the `ETag`.
    ///
    /// Takes the request by reference (the route's `Request` extractor moves
    /// it, so no header map is cloned) and allocates no more than a plain
    /// `(headers, &'static str)` response does: the body and both header
    /// values are shared, never copied.
    pub fn respond(
        &'static self,
        request: &Request,
        content_type: &'static str,
        build: fn() -> Cow<'static, str>,
    ) -> Response {
        let entry: &'static Entry = self.entry.get_or_init(|| Entry::new(build()));
        let mut response = if if_none_match(request.headers(), &entry.etag) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
        } else {
            let body: &'static str = &entry.body;
            let mut response = Response::new(Body::from(body));
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        };
        response.headers_mut().insert(ETAG, entry.etag.clone());
        response
    }
}

impl Default for CachedDocument {
    fn default() -> Self {
        Self::new()
    }
}

/// 64-bit FNV-1a: stable across Rust releases and platforms, so the tag of an
/// unchanged document survives a rebuild (a client keeps its cached copy).
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Whether any `If-None-Match` field matches `etag` (RFC 9110 §13.1.2): `*`,
/// or a listed entity tag whose opaque part equals ours under the weak
/// comparison (`W/"x"` matches `"x"`). A malformed list matches nothing from
/// the first malformed element on, so the full document is sent.
fn if_none_match(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let ours = etag.as_bytes();
    let opaque = &ours[1..ours.len() - 1];
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .any(|value| list_matches(value.as_bytes(), opaque))
}

fn list_matches(mut list: &[u8], opaque: &[u8]) -> bool {
    loop {
        let start = list
            .iter()
            .position(|byte| !matches!(byte, b' ' | b'\t' | b','))
            .unwrap_or(list.len());
        list = &list[start..];
        let Some(&first) = list.first() else {
            return false;
        };
        if first == b'*' {
            return true;
        }
        let tag = list.strip_prefix(b"W/").unwrap_or(list);
        let Some(quoted) = tag.strip_prefix(b"\"") else {
            return false;
        };
        let Some(end) = quoted.iter().position(|&byte| byte == b'"') else {
            return false;
        };
        if &quoted[..end] == opaque {
            return true;
        }
        list = &quoted[end + 1..];
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{fnv1a64, list_matches};

    #[rstest]
    #[case::exact(r#""abc""#, true)]
    #[case::weak(r#"W/"abc""#, true)]
    #[case::star("*", true)]
    #[case::listed_later(r#""x", W/"y" ,"abc""#, true)]
    #[case::padded(" \t\"abc\" ", true)]
    #[case::other(r#""abd""#, false)]
    #[case::prefix_only(r#""ab""#, false)]
    #[case::empty("", false)]
    #[case::separators_only(" , ,", false)]
    #[case::unquoted("abc", false)]
    #[case::weak_unquoted("W/abc", false)]
    #[case::unterminated(r#""abc"#, false)]
    #[case::malformed_before_match(r#"abc, "abc""#, false)]
    fn if_none_match_lists(#[case] list: &str, #[case] matches: bool) {
        assert_eq!(list_matches(list.as_bytes(), b"abc"), matches);
    }

    /// The published FNV-1a 64 test vectors.
    #[test]
    fn fnv1a64_matches_the_reference_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }
}
