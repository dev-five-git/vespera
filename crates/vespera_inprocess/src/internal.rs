//! Internal dispatch plumbing shared by every public entry point:
//! request building, router oneshot driving, and response collection.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll, ready};

use axum::body::Body;
#[cfg(feature = "connect-info")]
use axum::extract::ConnectInfo;
use axum::routing::future::RouteFuture;
use bytes::Bytes;
use http::{Method, Request, Uri, header::CONTENT_TYPE, uri::Scheme};

use crate::envelope::{HeaderValue, ResponseEnvelope, ResponseMetadata};
use crate::registry::AppRouter;

// ── Internal Helpers ─────────────────────────────────────────────────

/// Client connection facts a host forwards in the optional `remote_addr` /
/// `scheme` request wire-header fields, parsed once per request.
///
/// Dispatch inserts them as request extensions: `remote_addr` as
/// [`ConnectInfo<SocketAddr>`] (the type `axum::extract::ConnectInfo`
/// handlers extract — without it they reject with `500` in-process) and
/// `scheme` as an [`http::uri::Scheme`] (`Extension<Scheme>`).  The request
/// URI stays origin-form, exactly as a hyper HTTP/1 server hands it to axum.
/// Values that do not parse are ignored rather than rejected, so a host
/// forwarding an exotic address (e.g. an IPv6 zone name) still dispatches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub remote_addr: Option<SocketAddr>,
    pub scheme: Option<Scheme>,
    /// The trusted host's `principal` wire field, inserted as a
    /// [`crate::Principal`] request extension.
    pub principal: Option<crate::Principal>,
}

impl ConnectionInfo {
    /// Parse the raw wire values; see the type docs for the accepted forms.
    /// `principal` starts unset (the caller attaches the parsed one).
    #[must_use]
    pub fn parse(remote_addr: Option<&str>, scheme: Option<&str>) -> Self {
        Self {
            remote_addr: remote_addr.and_then(|addr| addr.trim_ascii().parse().ok()),
            scheme: scheme.and_then(parse_scheme),
            principal: None,
        }
    }

    /// Insert the parsed values as the first extensions of a request
    /// (`remote_addr` only with the `connect-info` feature).
    fn apply_to(self, extensions: &mut http::Extensions) {
        let connect_info = cfg!(feature = "connect-info") && self.remote_addr.is_some();
        let entries = usize::from(connect_info)
            + usize::from(self.scheme.is_some())
            + usize::from(self.principal.is_some())
            + AXUM_EXTENSIONS;
        if entries > NEW_EXTENSIONS_CAPACITY {
            *extensions = ROOMY_EXTENSIONS.clone();
        }
        #[cfg(feature = "connect-info")]
        if let Some(addr) = self.remote_addr {
            extensions.insert(ConnectInfo(addr));
        }
        if let Some(scheme) = self.scheme {
            extensions.insert(scheme);
        }
        if let Some(principal) = self.principal {
            extensions.insert(principal);
        }
    }
}

/// The extensions axum itself adds to a routed request: the path parameters
/// and, with `tracing` (which turns on `axum/matched-path`), the matched path.
const AXUM_EXTENSIONS: usize = 1 + cfg!(feature = "tracing") as usize;

/// Entries the map of an [`http::Extensions`] holds before it first grows: one
/// more moves it to a second, larger allocation.
const NEW_EXTENSIONS_CAPACITY: usize = 3;

/// Empty extensions whose map has room for seven entries.  `http` offers no way
/// to ask for a capacity, but `clear` and `clone` both keep the one a map has.
static ROOMY_EXTENSIONS: LazyLock<http::Extensions> = LazyLock::new(|| {
    let mut extensions = http::Extensions::new();
    extensions.insert(0_u8);
    extensions.insert(0_u16);
    extensions.insert(0_u32);
    extensions.insert(0_u64);
    extensions.clear();
    extensions
});

/// `http` / `https` (ASCII case-insensitive, surrounding ASCII whitespace
/// ignored) → [`Scheme`]; anything else is ignored.
fn parse_scheme(raw: &str) -> Option<Scheme> {
    let raw = raw.trim_ascii();
    if raw.eq_ignore_ascii_case("https") {
        Some(Scheme::HTTPS)
    } else if raw.eq_ignore_ascii_case("http") {
        Some(Scheme::HTTP)
    } else {
        None
    }
}

/// Raw response parts on the wire path.  Headers stay as the owned
/// [`http::HeaderMap`] taken from `Response::into_parts` — zero
/// per-header allocation; conversion to the public
/// `BTreeMap<String, HeaderValue>` shape happens only on the text
/// envelope path ([`collect_text_response`]).
pub type ResponseParts = (u16, http::HeaderMap, Bytes, ResponseMetadata);

/// Canonical 500-fallback message emitted when a response body stream
/// errors mid-drain (a truncated body must never be reported as a clean
/// success).  Used by every wire / direct-write / streaming finisher —
/// declared once here so the seven previous copies cannot drift.  Was
/// previously inlined as `"response body stream error"`; the byte sequence
/// is identical, so wire output stays byte-for-byte the same.
pub const BODY_STREAM_ERROR_MSG: &str = "response body stream error";

/// Canonical 500-fallback message emitted when the response body sink
/// (e.g. the host's `OutputStream`) stops accepting chunks before the
/// stream finishes — same truncation-vs-clean-success invariant as
/// [`BODY_STREAM_ERROR_MSG`].  Declared once here so the previous two
/// copies cannot drift.
pub const BODY_SINK_STOPPED_MSG: &str = "response body sink stopped before completion";

/// Canonical 500-fallback message emitted when the serialized response-
/// header JSON would exceed the wire's `u32 BE` length prefix
/// (`u32::MAX` bytes — 4 GiB).  Unreachable for any real `HeaderMap`, but
/// `write_wire_header_into` (wire.rs) reports the overflow instead of
/// panicking, and `write_wire_header_into_slice` leaves the length prefix
/// zeroed.  Declared once here so the two sites that turn the
/// overflow into a `500` (dispatch.rs `finish_buffered_wire` and wire.rs
/// `finish_header_vec`, which serves `to_wire_bytes` /
/// `build_wire_header_bytes` / `build_wire_header_bytes_hoisting`) cannot
/// drift in their error wording — same single-source-of-truth pattern as
/// [`BODY_STREAM_ERROR_MSG`] / [`BODY_SINK_STOPPED_MSG`].  The string
/// literal is unchanged, so wire output stays byte-for-byte the same.
pub const HEADER_TOO_LARGE_MSG: &str = "response header exceeds u32::MAX bytes";

/// The request [`Body`] for a buffered body: [`Body::empty`] when it is empty
/// (`http_body_util::Empty` is zero-sized, so axum's `Body` box allocates
/// nothing), else a `Full` over `bytes`.  `Body::from(Bytes::new())` boxed a
/// `Full` even for the bodyless request.  Both report an exact size of 0 and
/// end at once, so a handler sees no difference.
#[inline]
pub fn body_from_bytes(bytes: Bytes) -> Body {
    if bytes.is_empty() {
        Body::empty()
    } else {
        Body::from(bytes)
    }
}

/// Parse the wire `method` string into an [`http::Method`], surfacing the
/// invalid-method failure as the canonical `405 Method Not Allowed` wire
/// error.  The two owned-wire entry points
/// ([`build_request_from_bytes`] and [`build_split_request`]) used to inline
/// this exact 6-line block; a single-site edit to the error string would
/// have silently drifted the other path — see the prior
/// `tests/method_validation.rs` golden, which exercises BOTH paths.
/// `#[inline]` so the helper folds back into each caller, keeping codegen
/// byte-identical to the prior copy-pasted shape.
#[inline]
fn parse_method_or_405(method_str: &str) -> Result<Method, (u16, String)> {
    method_str
        .parse::<Method>()
        .map_err(|_| (405, method_not_allowed_msg(method_str)))
}

/// `405` message naming the offending method, echoed through the shared
/// [`crate::bounded::echo_prefix`] cap (the `405` body and the WARN event's
/// `detail` never repeat more than a 64-byte prefix of client text).
#[cold]
fn method_not_allowed_msg(method_str: &str) -> String {
    let shown = crate::bounded::echo_prefix(method_str);
    format!("Method Not Allowed: '{shown}' is not a valid HTTP method")
}

/// Canonical `(400, "invalid request: <error>")` mapping for any
/// `Display` error from URI / header-name / header-value parsing.
///
/// The same closure shape used to be inlined at four production call
/// sites (`build_uri`, `build_axum_request_inner` header name + value,
/// `build_split_request` shared-bytes URI); a single-site edit to the
/// wording would have silently drifted the wire `400` body between
/// paths.  Locks the wording in one place — same single-source-of-truth
/// pattern as [`parse_method_or_405`] / [`BODY_STREAM_ERROR_MSG`] /
/// [`HEADER_TOO_LARGE_MSG`].
///
/// `#[inline]` keeps codegen byte-identical to the prior copy-pasted
/// closures: at each `.map_err(invalid_request_err)` call site the
/// helper collapses to the same `format!` the closure compiled to.
/// The bench-only `_old` twin
/// ([`build_request_from_bytes_builder_old`]) intentionally keeps the
/// inlined closure shape so the `request_build_ab` criterion A/B arm
/// stays byte-identical to the prior production shape.
#[inline]
fn invalid_request_err<E: std::fmt::Display>(e: E) -> (u16, String) {
    (400, format!("invalid request: {e}"))
}

/// Build an [`http::HeaderValue`] from a wire-borrowed value string,
/// sharing bytes with the request's owning `header_bytes` when the value
/// lies inside it.
///
/// `HeaderValue::from_maybe_shared` specializes on `Bytes` via the http
/// crate's `if_downcast_into!(T, Bytes, ...)` and stores the slice with
/// **zero copy** when the input is a [`bytes::Bytes`]; the byte-range
/// validation of an ASCII value is the one [`http::HeaderValue::from_str`]
/// applies, so an invalid ASCII value still yields the same
/// `InvalidHeaderValue` error (the 400 wire-response path is preserved).
/// A non-ASCII value follows the Latin-1 wire contract instead (see
/// [`crate::header_latin1`]): it owns the mapped bytes, so `from_str` is not
/// its reference and it is never shared with `owner`. When `owner` is `None`,
/// or when an ASCII `value` does not lie inside `owner` (an escaped
/// `Cow::Owned`, an envelope-path header on the non-wire dispatch, …), this
/// falls back to the copying `from_str`: the same bytes and errors as before.
/// A common value (`application/json`, `no-cache`, …) is neither shared nor
/// copied: [`crate::known_headers`] holds it prebuilt.
///
/// `slice_from_owner` already guards provenance: a returned `Some(bytes)`
/// is the exact sub-`Bytes` of `owner` covering `value`, so the
/// constructed `HeaderValue` shares the wire allocation and the
/// allocation stays alive via `Bytes`' refcount for the request's
/// lifetime (axum drops the request, the `HeaderValue`s drop, the
/// refcount falls to zero, the wire buffer is freed — exactly as today).
#[inline]
fn header_value_from_owner(
    value: &str,
    owner: Option<&Bytes>,
) -> Result<http::HeaderValue, http::header::InvalidHeaderValue> {
    if let Some(known) = crate::known_headers::known_header_value(value) {
        return Ok(known);
    }
    // Shared only when ASCII: `from_maybe_shared` accepts `obs-text` bytes,
    // but a non-ASCII value follows the Latin-1 contract below instead.
    if let Some(owner) = owner
        && value.is_ascii()
        && let Some(slice) = crate::dispatch::slice_from_owner(owner, value)
    {
        return http::HeaderValue::from_maybe_shared(slice);
    }
    // One validating pass for the (common) visible-ASCII value: `from_str`
    // rejects any byte `>= 0x80` before copying.  Only then does a value
    // take the wire's Latin-1 contract (see `crate::header_latin1`): the
    // servlet's ISO-8859-1 view of the raw request bytes maps back to those
    // bytes, wider chars keep UTF-8.  An invalid ASCII value maps to itself
    // and fails again with the same `InvalidHeaderValue`.
    http::HeaderValue::from_str(value).or_else(|_| {
        let bytes = crate::header_latin1::header_value_wire_bytes(value);
        http::HeaderValue::from_maybe_shared(Bytes::from(bytes.into_owned()))
    })
}

/// Route `request` through `app` now; the returned future awaits the
/// response.
///
/// `app.call` runs routing synchronously and returns axum's `'static` route
/// future, so the dispatch future holds only that (no router + request pair
/// waiting for a first poll, as `tower::ServiceExt::oneshot` held).  Used by
/// the text envelope API directly and by the wire one through
/// [`oneshot_and_split`].
#[inline]
pub fn route(app: AppRouter, request: Request<Body>) -> Routed {
    Routed(app.call(request))
}

/// Response future of [`route`]: axum's route future, held once (an `async`
/// block that awaited a captured future kept a second copy of it,
/// rust-lang/rust#62958) and mapped to its response.  Carries the axum
/// `Service<_, Error = Infallible>` contract once: the `Err` variant is
/// uninhabited, so `let Ok(response)` is irrefutable and emits **no
/// panic/unwind site on this FFI-adjacent hot path**.
pub struct Routed(RouteFuture<Infallible>);

// `Routed` polls the route future through `Pin::new`, which needs it `Unpin`
// (its parts are a boxed service, a boxed-body request and plain fields).
const _: fn() = || {
    fn unpin<T: Unpin>() {}
    unpin::<RouteFuture<Infallible>>();
};

impl Future for Routed {
    type Output = axum::response::Response;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // `Infallible` has no values: the `Ok` pattern is irrefutable.
        let Ok(response) = ready!(Pin::new(&mut self.0).poll(cx));
        Poll::Ready(response)
    }
}

/// Start a request builder with method + URI.  When `query` is empty
/// the borrowed `path` feeds `Uri` parsing directly — no intermediate
/// `String`; otherwise a single exact-capacity join is allocated.
#[cfg(any(test, feature = "bench-support"))]
fn request_builder(method: Method, path: &str, query: &str) -> http::request::Builder {
    let builder = Request::builder().method(method);
    if query.is_empty() {
        builder.uri(path)
    } else {
        builder.uri(compose_path_query(path, query))
    }
}

/// Join `path` + separator + `query` into a single exact-capacity `String`.
///
/// The separator is `?`, unless `path` already carries a query of its own
/// (the Java bridge embeds it there, `/users?page=1`): then the two are joined
/// with `&` (`/items?page=2` + `limit=10` -> `/items?page=2&limit=10`), or with
/// nothing when `path` ends in `?` / `&`.  Always appending `?` produced
/// `/items?page=2?limit=10`, which `http::Uri` accepts but `Query<..>` decodes
/// as `page = "2?limit=10"` with no `limit` at all.  A fragment of `path` is cut
/// first: `http::Uri` drops everything from `#` on, the joined query included.
/// Shared between the production [`build_uri`] parser and the bench-only
/// [`request_builder`] twin so any future edit to the URI-composition
/// invariant (e.g. percent-encoding a stray fragment) touches ONE spot —
/// the same drift-hazard discipline `invalid_request_err` /
/// `parse_method_or_405` / `BODY_STREAM_ERROR_MSG` already document
/// elsewhere in this file.  `#[inline]` keeps the release codegen
/// byte-identical to the previous inline `String::with_capacity` sites.
#[inline]
fn compose_path_query(path: &str, query: &str) -> String {
    let path = path.split_once('#').map_or(path, |(path, _)| path);
    let separator = if !path.contains('?') {
        "?"
    } else if path.ends_with(['?', '&']) {
        ""
    } else {
        "&"
    };
    [path, separator, query].concat()
}

/// Parse the request [`Uri`] from `path` (+ optional `query`), mirroring
/// [`request_builder`]'s borrowed-path optimization: an empty query parses
/// `path` directly (no intermediate `String`); otherwise a single
/// exact-capacity join is allocated.  The bare `/` is `Uri::default()`, which
/// is what parsing it answers, after a copy it throws away.  A malformed
/// path/query that `http` rejects becomes `Err((400, _))`, upholding the
/// "every failure returns a wire response" contract.
fn build_uri(path: &str, query: &str) -> Result<Uri, (u16, String)> {
    let parsed = match (path, query) {
        ("/", "") => return Ok(Uri::default()),
        (_, "") => Uri::try_from(path),
        _ => Uri::try_from(compose_path_query(path, query)),
    };
    parsed.map_err(invalid_request_err)
}

/// Shared inner request build for [`build_request_from_bytes`] (the text
/// envelope path) and [`build_split_request`] (the response-streaming
/// / wire / direct-write paths).  Both call sites used to inline the same
/// `Request::new(body)` → `method_mut()` / `uri_mut()` → `headers.reserve` →
/// single-pass header insert with case-insensitive `Content-Type` detection →
/// default-`application/json` sequence; this helper carries that sequence once.
///
/// Constructs the [`Request`] **directly** — `Request::new(body)` then
/// in-place method / URI / header assignment — instead of threading the
/// `http::request::Builder` state machine, which re-checks an internal
/// `Result<Parts>` and is moved by value on every `.method`/`.uri`/`.header`
/// call.  The `HeaderMap` is pre-reserved from the header `size_hint().0`
/// plus the possible default-content-type slot, so header insertion never
/// triggers an incremental grow; a bodyless, headerless request without a
/// default reserves `0` and never allocates a bucket (preserving the
/// DIRECT-`GET` zero-allocation sweet spot).  Header names/values are parsed
/// with `known_headers::parse_header_name` (`HeaderName::from_bytes`, minus
/// the parse of common names) / `header_value_from_owner` (the same parsers
/// each call site used) and are `append`ed (not `insert`ed), preserving
/// duplicate-name multi-value semantics byte-for-byte.  Case-insensitive
/// `Content-Type` detection (RFC 7230 §3.2) is tracked inside the single
/// insertion pass — `HeaderName::from_bytes` already ASCII-lowercased the
/// name, so the `== CONTENT_TYPE` standard-header comparison is the same
/// cheap discriminant compare each site already used.  `default_json_when_absent`
/// requests the `application/json` default when no `Content-Type` was seen;
/// it applies only while [`crate::default_json_content_type`] is `true` (the
/// default — `set_default_json_content_type(false)` /
/// `VESPERA_DEFAULT_JSON_CONTENT_TYPE=false` turn it off process-wide).
///
/// **Security (CSRF):** the default makes axum's `Json<T>` accept a body that
/// arrived with no `Content-Type` at all.  A browser can send such a body
/// cross-origin as a CORS "simple" request (e.g. `fetch` with an untyped
/// `Blob`), without a preflight and with the victim's cookies, so `Json<T>`'s
/// content-type check is no CSRF defence behind the in-process bridge.  Rely
/// on the host's CSRF protection (Spring Security `CsrfFilter` /
/// `CsrfWebFilter`), `SameSite` session cookies, or an `Origin` /
/// `Sec-Fetch-Site` / custom-header check.  A handler-side `Content-Type`
/// check does not help: the handler sees the defaulted value.  Browser-facing
/// apps should turn the default off, so `Json<T>` answers such a body `415`.
/// `connection` becomes the request's first extensions.
/// Returns `Err((400, _))` for a malformed header, upholding the "every
/// failure returns a wire response" contract.  `#[inline]` so both call sites
/// keep the same inlined codegen as the prior copy-pasted shape.
#[inline]
fn build_axum_request_inner<'h>(
    http_method: Method,
    uri: Uri,
    body: Body,
    headers: impl Iterator<Item = (&'h str, &'h str)>,
    header_bytes_owner: Option<&Bytes>,
    default_json_when_absent: bool,
    connection: ConnectionInfo,
) -> Result<Request<Body>, (u16, String)> {
    // The process-wide knob (`set_default_json_content_type`) is read on
    // every build — not only when the caller asks for the default — so the
    // first dispatch fixes it, like the other dispatch knobs.
    let default_json_when_absent =
        crate::config::default_json_content_type() & default_json_when_absent;
    let mut request = Request::new(body);
    *request.method_mut() = http_method;
    *request.uri_mut() = uri;

    let reserve = headers
        .size_hint()
        .0
        .saturating_add(usize::from(default_json_when_absent));
    let header_map = request.headers_mut();
    if reserve > 0 {
        header_map.reserve(reserve);
    }

    let mut has_content_type = false;
    for (name, value) in headers {
        let header_name =
            crate::known_headers::parse_header_name(name).map_err(invalid_request_err)?;
        let header_value =
            header_value_from_owner(value, header_bytes_owner).map_err(invalid_request_err)?;
        has_content_type = has_content_type || header_name == CONTENT_TYPE;
        header_map.append(header_name, header_value);
    }
    if default_json_when_absent && !has_content_type {
        header_map.append(
            CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
    }
    connection.apply_to(request.extensions_mut());
    Ok(request)
}

/// The request body length `headers` declare: `Some(n)` when there is at
/// least one `Content-Length`, every one is a plain decimal number (optional
/// surrounding spaces / tabs, no sign) and they all agree; `None` otherwise
/// (absent, malformed, conflicting, or too large for a `u64`).
///
/// The bidirectional path cannot see its streamed body up front, so this
/// steers its two defaults: the `application/json` content type is skipped
/// for a declared `0` (an EMPTY body, matching the buffered paths, which
/// never default an empty body; a body without `Content-Length` — chunked —
/// still defaults), and the inline-pull budget follows the length
/// ([`crate::streaming_inline_pulls`]).  It never decides how many bytes are
/// read: the streamed body ends when the host source ends.
pub fn declared_body_len<'h>(headers: impl Iterator<Item = (&'h str, &'h str)>) -> Option<u64> {
    let mut declared = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            let value = value.trim_matches([' ', '\t']);
            if value.is_empty() || value.bytes().any(|b| !b.is_ascii_digit()) {
                return None;
            }
            let len = value.parse::<u64>().ok()?;
            if declared.is_some_and(|seen| seen != len) {
                return None;
            }
            declared = Some(len);
        }
    }
    declared
}

/// Build the axum request for the text envelope path, which
/// takes a fully-buffered [`Bytes`] body and defaults a missing
/// `Content-Type` when the body is non-empty.  Parses the method (`Err((405, _))` on failure) and
/// the URI (`Err((400, _))` on failure), then delegates the in-place
/// `Request` construction to [`build_axum_request_inner`], which answers
/// `Err((400, _))` for an invalid header name / value.  The strings belong to
/// the caller (no wire `Bytes` to share), so each header value is copied.
/// `#[inline]` so the two call sites keep inlined codegen.
#[inline]
pub fn build_request_from_bytes<'h>(
    method_str: &str,
    path: &str,
    query: &str,
    headers: impl Iterator<Item = (&'h str, &'h str)> + Clone,
    body_bytes: Bytes,
) -> Result<Request<Body>, (u16, String)> {
    let http_method = parse_method_or_405(method_str)?;
    let uri = build_uri(path, query)?;
    // A present `Content-Type` needs no slot for the default: one entry more
    // than the headers can double the map (http sizes it 1, 2, 3, 6, 12, ...).
    let default_json_when_absent = !body_bytes.is_empty()
        && !headers
            .clone()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    build_axum_request_inner(
        http_method,
        uri,
        body_from_bytes(body_bytes),
        headers,
        None,
        default_json_when_absent,
        ConnectionInfo::default(),
    )
}

/// **Bench-only** `http::request::Builder` twin of
/// [`build_request_from_bytes`], retained solely as the "before" arm of the
/// `request_build_ab` criterion A/B (same-run, noise-robust — mirroring the
/// `wire_header_serde` group's hand-vs-`serde_json` twin).  Routes the request
/// through the builder state machine the production path replaced; produces a
/// byte-identical request.  Not used on any production path.
#[cfg(any(test, feature = "bench-support"))]
fn build_request_from_bytes_builder_old<'h>(
    method_str: &str,
    path: &str,
    query: &str,
    headers: impl Iterator<Item = (&'h str, &'h str)>,
    body_bytes: Bytes,
) -> Result<Request<Body>, (u16, String)> {
    build_request_from_bytes_builder_old_with(
        method_str,
        path,
        query,
        headers,
        body_bytes,
        crate::config::default_json_content_type(),
    )
}

/// [`build_request_from_bytes_builder_old`] with the process-wide
/// `default_json_content_type` decision passed explicitly, so the knob-off
/// and knob-on shapes can both be checked in one process (the knob itself is
/// first-wins and cannot be flipped back).
#[cfg(any(test, feature = "bench-support"))]
fn build_request_from_bytes_builder_old_with<'h>(
    method_str: &str,
    path: &str,
    query: &str,
    headers: impl Iterator<Item = (&'h str, &'h str)>,
    body_bytes: Bytes,
    default_json_when_absent: bool,
) -> Result<Request<Body>, (u16, String)> {
    let Ok(http_method) = method_str.parse::<Method>() else {
        return Err((405, method_not_allowed_msg(method_str)));
    };
    let mut builder = request_builder(http_method, path, query);
    let mut has_content_type = false;
    for (name, value) in headers {
        has_content_type = has_content_type || name.eq_ignore_ascii_case("content-type");
        // Same Latin-1 value bytes as `header_value_from_owner` (non-ASCII
        // chars map to one byte each), so the twin stays byte-identical.
        builder = builder.header(name, &*crate::header_latin1::header_value_wire_bytes(value));
    }
    // Gated on the same knob as `build_axum_request_inner` (read on every
    // build), so the twin and production agree whatever the knob is.
    if default_json_when_absent && !body_bytes.is_empty() && !has_content_type {
        builder = builder.header("content-type", "application/json");
    }
    builder
        .body(Body::from(body_bytes))
        .map_err(|e| (400, format!("invalid request: {e}")))
}

/// Sum a built request's method / path / query / header byte lengths so the
/// `request_build_ab` A/B cannot be optimised down to a partial build.
/// Bench-only.
#[cfg(any(test, feature = "bench-support"))]
fn request_field_len_sum(req: &Request<Body>) -> usize {
    let mut acc = req.method().as_str().len() + req.uri().path().len();
    if let Some(query) = req.uri().query() {
        acc += query.len();
    }
    for (name, value) in req.headers() {
        acc += name.as_str().len() + value.len();
    }
    acc
}

/// Bench A/B: production direct-construction request build cost.  Returns a
/// summed length so the optimiser cannot elide the build.  Bench-only.
#[cfg(any(test, feature = "bench-support"))]
#[doc(hidden)]
#[must_use]
pub fn bench_build_request_new(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> usize {
    // Bench A/B: no wire-owning `Bytes` is plumbed through this surface
    // (the bench measures the request-build cost in isolation, not the
    // wire prelude), so the helper takes the same `from_str` copy path the
    // old shape used, keeping the A/B fair.
    build_request_from_bytes(method, path, query, headers.iter().copied(), body)
        .map_or(usize::MAX, |req| request_field_len_sum(&req))
}

/// Bench A/B: previous `http::request::Builder` request build cost.
/// Bench-only.
#[cfg(any(test, feature = "bench-support"))]
#[doc(hidden)]
#[must_use]
pub fn bench_build_request_old(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    body: Bytes,
) -> usize {
    build_request_from_bytes_builder_old(method, path, query, headers.iter().copied(), body)
        .map_or(usize::MAX, |req| request_field_len_sum(&req))
}

/// Header values render through the same Latin-1 contract on the
/// text-envelope path as on the wire path
/// (`super::wire::header_write::write_header_value_string`): visible ASCII
/// verbatim, each `obs-text` byte as the `char` with the same code point.
/// Declared once here so the three conversions inside
/// [`collect_header_map`] (single-valued fast path, first value and later
/// values of a repeated name) cannot silently drift from each other.
#[inline]
fn header_value_to_owned(v: &http::HeaderValue) -> String {
    crate::header_latin1::header_value_latin1(v).into_owned()
}

/// Collapse an [`http::HeaderMap`] into the wire's name → value map.
/// Headers with repeated names (e.g. `set-cookie`) are preserved as
/// [`HeaderValue::Multi`] so their semantics survive the conversion.
///
/// Two paths, mirroring the wire-side response serializer
/// (`crate::wire::header_write::write_headers`) so the two
/// header-collapse sites stay in lockstep:
///
/// - **Fast path** — `headers.len()` counts VALUES while `keys_len()` counts
///   distinct NAMES, so `len() == keys_len()` is an exact, documented-API test
///   for "no name is repeated" (the same `all_single` test
///   `header_write::write_headers` already applies).  `headers.iter()` then
///   yields every `(&HeaderName, &HeaderValue)` pair exactly once, so the
///   per-name `get_all(name)` `HeaderName` hash + table probe disappears for
///   every response header.
/// - **General path** — repeated names (the `set-cookie` case) keep the
///   unchanged `keys()` / `get_all()` fan-out.
///
/// Output is byte-identical either way: the result is a [`BTreeMap`] ordered
/// by key, and with no repeated name every entry the general path would build
/// is a [`HeaderValue::Single`] over the same
/// [`header_value_to_owned`] conversion.
///
/// The `keys()` / `get_all()` general path itself replaced an older
/// `for (name, value) in headers` shape that yielded ONE iteration per
/// (name, value) pair, paid an `O(log M)` `BTreeMap::get_mut` traversal on
/// each, and on the Single→Multi upgrade did a `mem::take` plus slot
/// overwrite — it is now a single `insert` per distinct name with an
/// exact-sized `Vec` for the rare-but-not-zero multi-valued case.
fn collect_header_map(headers: &http::HeaderMap) -> BTreeMap<String, HeaderValue> {
    let mut resp_headers: BTreeMap<String, HeaderValue> = BTreeMap::new();
    if headers.len() == headers.keys_len() {
        for (name, value) in headers {
            resp_headers.insert(
                name.as_str().to_owned(),
                HeaderValue::Single(header_value_to_owned(value)),
            );
        }
        return resp_headers;
    }
    for name in headers.keys() {
        let mut values = headers.get_all(name).iter();
        // `keys()` only yields present names, but stay panic-free anyway:
        // skip the impossible `None` instead of `expect`-ing.
        let Some(first) = values.next() else { continue };
        let first_str = header_value_to_owned(first);
        let value = match values.next() {
            // Single value: emit the scalar string (overwhelmingly common).
            None => HeaderValue::Single(first_str),
            // Multiple values: pre-size the `Vec` for the remaining slots
            // (`size_hint().0` is exact for `get_all`'s `ValueIter`) and
            // push them in insertion order, matching `HeaderMap`'s
            // repeated-name semantics.
            Some(second) => {
                let remaining = values.size_hint().0;
                let mut multi = Vec::with_capacity(2 + remaining);
                multi.push(first_str);
                multi.push(header_value_to_owned(second));
                for v in values {
                    multi.push(header_value_to_owned(v));
                }
                HeaderValue::Multi(multi)
            }
        };
        resp_headers.insert(name.as_str().to_owned(), value);
    }
    resp_headers
}

/// Collect an axum response into the text envelope.  Headers with repeated
/// names are collapsed into [`HeaderValue::Multi`] so semantics (e.g.
/// `set-cookie`) are preserved, and a body that is not UTF-8 becomes the
/// empty string.
///
/// A body-stream error while collecting returns `Err((500, _))` instead
/// of silently yielding an empty body — a truncated/failed response must
/// never be reported as a clean success.  This mirrors the
/// response-streaming paths, which
/// already surfaces mid-stream body errors as a 500.  So does a body above
/// [`crate::max_buffered_response_bytes`].  Router/handler errors cannot occur
/// because axum routers are `Service<_, Error = Infallible>` (a handler's own
/// error is a response).
pub fn collect_text_response(
    response: axum::response::Response,
) -> impl Future<Output = Result<ResponseEnvelope, (u16, String)>> {
    // Taken apart before the future exists, which would store it twice.
    let (parts, body) = response.into_parts();
    async move {
        // Capped at `max_buffered_response_bytes` (500 naming the limit) and
        // grown fallibly — the text-envelope path materialises the whole body.
        let max = crate::config::max_buffered_response_bytes();
        let body = crate::bounded::collect_capped(body, max).await?;
        Ok(ResponseEnvelope {
            status: parts.status.as_u16(),
            headers: collect_header_map(&parts.headers),
            // `Vec::from(Bytes)` reuses the underlying buffer when the `Bytes`
            // is uniquely owned (the common case for a collected response
            // body), copying only for a shared/static slice — unlike
            // `to_vec()`, which always allocates and copies.
            body: String::from_utf8(Vec::from(body)).unwrap_or_default(),
            metadata: ResponseMetadata::current(),
        })
    }
}

/// Response parts of a dispatched request: `(status, headers, metadata,
/// body)` with the body still unread.
pub type SplitResponse = (u16, http::HeaderMap, ResponseMetadata, Body);

/// Build the axum request for a wire dispatch whose response is then
/// driven by [`oneshot_and_split`] — exposing `axum::body::Body` so callers
/// can stream it themselves (vs. collecting it eagerly).
///
/// Synchronous on purpose: the wire callers parse a `WireRequestHeader`
/// (inline header slots, principal vectors, borrowed `Cow`s) and keep the
/// header `Bytes` only to build the request, so building it before the
/// router is awaited — in a scope that ends there — keeps all of them out
/// of the dispatch future's state for the whole handler run (locked by
/// `dispatch_futures_do_not_carry_the_parsed_header` in `internal_tests.rs`).
///
/// `default_json_when_absent` requests `content-type: application/json`
/// defaulting (mirroring [`build_request_from_bytes`]'s defaulting).  This function
/// detects whether the caller's `headers` already carry a `Content-Type`
/// **during its single header-insertion pass** and appends the default
/// only when the flag is set AND none was present — folding in the
/// content-type detection each caller used to run as a separate pre-scan.
/// Callers that know the body is non-empty pass `!body.is_empty()`;
/// the bidirectional caller, whose body emptiness is unknowable up front,
/// passes `declared_body_len(headers) != Some(0)`.
// 9 params: the request line (method / path / query / path_bytes /
// header_bytes_owner), the borrowed header iterator, the body, the
// content-type-default flag and the connection facts are each distinct
// per-request inputs.  Bundling
// them into a struct would add indirection on this hot path without removing
// any genuinely-needed data.
#[expect(
    clippy::too_many_arguments,
    reason = "the 9 params are distinct per-request inputs; bundling them into a \
              struct would add indirection on this hot path"
)]
pub fn build_split_request<'h>(
    method_str: &str,
    path: &str,
    query: &str,
    path_bytes: Option<Bytes>,
    headers: impl Iterator<Item = (&'h str, &'h str)>,
    header_bytes_owner: Option<&Bytes>,
    body: Body,
    default_json_when_absent: bool,
    connection: ConnectionInfo,
) -> Result<Request<Body>, (u16, String)> {
    let http_method = parse_method_or_405(method_str)?;
    // Same contract as build_request_from_bytes: a malformed path/header must surface as
    // a 400 wire response, not a panic.
    //
    // `path_bytes` is `Some` only on the OWNED wire path with an empty query
    // and a path whose bytes already live in the request's owning `Bytes`
    // (a borrowed `Cow` sliced from the wire header — see `slice_from_owner`).
    // Building the `Uri` by SHARING those bytes skips the `Bytes::copy_from_slice`
    // that `Uri::try_from(&str)` performs — one fewer per-request allocation.
    // The parsed URI is byte-identical (same origin-form/absolute parse as
    // `build_uri`); any owned/escaped path or non-empty query passes `None` and
    // falls back to the copying join.
    let uri = match path_bytes {
        Some(bytes) => Uri::from_maybe_shared(bytes).map_err(invalid_request_err)?,
        None => build_uri(path, query)?,
    };

    // Delegate the in-place `Request` construction / `HeaderMap` reserve /
    // single-pass header insert + case-insensitive `Content-Type` detection +
    // optional `application/json` default to the shared helper.  The body is
    // opaque here (already-built `Body`, not a `Bytes` we can probe for
    // emptiness), so content-type defaulting follows the caller's
    // `default_json_when_absent` flag rather than body-emptiness detection.
    build_axum_request_inner(
        http_method,
        uri,
        body,
        headers,
        header_bytes_owner,
        default_json_when_absent,
        connection,
    )
}

/// Route a request from [`build_split_request`] through `app` and split the
/// response into [`SplitResponse`] parts.
///
/// Routing runs when this is called (inside the caller's poll, as the first
/// poll of a `oneshot` did); the returned future awaits the handler.
pub fn oneshot_and_split(app: impl Into<AppRouter>, request: Request<Body>) -> Split {
    Split(route(app.into(), request))
}

/// Future of [`oneshot_and_split`] (a plain struct for the reason
/// [`Routed`] is one).
pub struct Split(Routed);

impl Future for Split {
    type Output = SplitResponse;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<SplitResponse> {
        let (parts, body) = ready!(Pin::new(&mut self.0).poll(cx)).into_parts();
        #[cfg(feature = "tracing")]
        crate::obs::record_status(parts.status.as_u16());
        Poll::Ready((
            parts.status.as_u16(),
            parts.headers,
            ResponseMetadata::current(),
            body,
        ))
    }
}

#[cfg(test)]
#[path = "internal_tests.rs"]
mod tests;
