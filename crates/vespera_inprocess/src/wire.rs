//! Binary wire format: request-header borrowing deserialization,
//! response-header serialization (straight from `http::HeaderMap`),
//! frame split/parse, and 422 `validation_errors` hoisting.
//!
//! The serialized byte layout is **locked** by tests/wire_contract.rs.

use std::borrow::Cow;
use std::sync::LazyLock;

use bytes::Bytes;

use crate::envelope::ResponseMetadata;
use crate::internal::{ConnectionInfo, HEADER_TOO_LARGE_MSG, ResponseParts};

/// Hand-rolled request-header parser (replacement for the `serde_json`
/// derive path: identical on known fields, stricter inside unknown values;
/// the serde version is retained as
/// `bench_serde::parse_wire_header_serde` for the criterion A/B).
mod header_pairs;
mod header_read;
pub use header_pairs::HeaderPairs;
pub use header_read::{MAX_PRINCIPAL_ENTRIES, MAX_REQUEST_HEADERS, TOO_MANY_HEADERS_MSG};
/// Hand-rolled response-header serializer (byte-identical to the
/// `serde_json` path retained as
/// `bench_serde::write_wire_header_into_slice_serde` for the criterion A/B).
mod header_write;
pub mod hoist;

/// Bench-only `serde_json` twins of the hand-rolled parser/serializer.
/// Compiled only under `test` / `bench-support`; production wire code
/// never reaches this module.
#[cfg(any(test, feature = "bench-support"))]
mod bench_serde;

/// Criterion A/B surface re-exported from [`bench_serde`] so
/// `crate::bench_support` in [`crate::lib`] finds these under
/// `crate::wire::bench_*` (unchanged public path).
#[cfg(any(test, feature = "bench-support"))]
pub use bench_serde::{
    bench_parse_hand, bench_parse_hand_repr, bench_parse_serde, bench_parse_serde_repr,
    bench_write_hand, bench_write_serde,
};
/// Serde-driven deserializer helpers used by the `#[cfg_attr(...,
/// derive(serde::Deserialize))]` on [`WireRequestHeader`] — they live in
/// [`bench_serde`] alongside the rest of the bench-only serde twin.
#[cfg(any(test, feature = "bench-support"))]
use bench_serde::{de_cow_pairs, de_opt_cow, de_opt_principal};

use header_write::JsonSink;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_flags;
#[cfg(test)]
mod tests_principal;

/// Wire format protocol version.  The JSON header's `v` field MUST
/// equal this for requests; responses always emit this value.
pub const WIRE_VERSION: u8 = 1;

// ── Wire Format Types (internal) ─────────────────────────────────────

/// Request wire header.  In production it is built **by the hand-rolled
/// [`header_read`] parser**, which borrows every plain string straight from
/// the wire bytes (zero allocation) and owns only escaped strings.
///
/// The `serde` `Deserialize` derive (plus the `BorrowableCow` /
/// `de_cow_pairs` / `de_opt_cow` helpers in [`bench_serde`]) is compiled
/// **only under the `bench-support` feature or `cfg(test)`**, where
/// `bench_serde::parse_wire_header_serde` uses it as the criterion A/B
/// "before" arm — the production path never goes through serde, so it is
/// not part of the shipped build.
#[derive(Debug, Default)]
#[cfg_attr(any(test, feature = "bench-support"), derive(serde::Deserialize))]
pub struct WireRequestHeader<'a> {
    /// Wire protocol version; clients MUST send 1.
    #[cfg_attr(any(test, feature = "bench-support"), serde(default))]
    pub v: u8,
    #[cfg_attr(any(test, feature = "bench-support"), serde(borrow))]
    pub method: Cow<'a, str>,
    #[cfg_attr(any(test, feature = "bench-support"), serde(borrow))]
    pub path: Cow<'a, str>,
    #[cfg_attr(any(test, feature = "bench-support"), serde(default, borrow))]
    pub query: Cow<'a, str>,
    /// Request headers as a flat list (the first 16 inline, see
    /// [`HeaderPairs`]) — dispatch only ever *iterates*
    /// them (never looks one up by key), so a list skips the
    /// `HashMap` bucket allocation + per-key hashing entirely.
    /// Repeated names are forwarded as repeated request headers
    /// (valid HTTP; the previous `HashMap` silently kept the last
    /// duplicate of a degenerate duplicate-key JSON header).
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(default, borrow, deserialize_with = "de_cow_pairs")
    )]
    pub headers: HeaderPairs<'a>,
    /// Optional name of the target app for multi-app routing.  When
    /// omitted, or empty / whitespace-only after ASCII trimming, the request
    /// is dispatched to the default app registered via
    /// [`crate::register_app`].  A non-empty name is trimmed (ASCII
    /// whitespace) before lookup.  Use [`crate::register_app_named`]
    /// to register additional named apps.
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(default, borrow, deserialize_with = "de_opt_cow")
    )]
    pub app: Option<Cow<'a, str>>,
    /// Optional client socket address (`"ip:port"`, IPv6 as `"[ip]:port"`)
    /// the host saw for this request (surrounding ASCII whitespace ignored).
    /// When it parses as a
    /// [`std::net::SocketAddr`], dispatch inserts an
    /// `axum::extract::ConnectInfo<SocketAddr>` request extension, so
    /// `ConnectInfo` handlers work in-process as they do behind
    /// `into_make_service_with_connect_info`.  Unparseable values are ignored.
    /// The extension is inserted only with the `connect-info` feature (on in
    /// `vespera`, off by default for `vespera_inprocess` itself); without it
    /// the field is parsed but not applied.
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(default, borrow, deserialize_with = "de_opt_cow")
    )]
    pub remote_addr: Option<Cow<'a, str>>,
    /// Optional scheme the client used (`"http"` / `"https"`, ASCII
    /// case-insensitive, surrounding ASCII whitespace ignored).  Inserted as
    /// an [`http::uri::Scheme`] request extension (`Extension<Scheme>`); any
    /// other value (including one padded with Unicode whitespace) is ignored.
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(default, borrow, deserialize_with = "de_opt_cow")
    )]
    pub scheme: Option<Cow<'a, str>>,
    /// Optional authenticated principal set by the **trusted host** (never
    /// derived from client headers) — see [`crate::Principal`].  Inserted
    /// as a `Principal` request extension; `null` / absent → none.
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(default, deserialize_with = "de_opt_principal")
    )]
    pub principal: Option<crate::Principal>,
}

impl WireRequestHeader<'_> {
    /// Iterate the parsed request headers as `(&str, &str)` pairs — the
    /// only shape every wire dispatch entry point hands to
    /// `build_split_request` / `dispatch_response_streaming` /
    /// `dispatch_parts`.  Centralised so every call site stays a single
    /// `header.iter_str_pairs()` call instead of duplicating the same
    /// `map(|(k, v)| (k.as_ref(), v.as_ref()))` closure across six
    /// dispatch / streaming sites.  `#[inline]` keeps the generated code
    /// byte-identical to the prior inlined closures.
    #[inline]
    pub fn iter_str_pairs(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.headers.iter().map(|(k, v)| (k.as_ref(), v.as_ref()))
    }

    /// Whether the request carries a `Content-Type` header (ASCII
    /// case-insensitive, as `HeaderName` parsing lowercases it).  A caller
    /// that knows it is present passes `default_json_when_absent = false`, so
    /// the request `HeaderMap` reserves no slot for a default it never adds
    /// (`http` sizes its table in steps: 12 headers + 1 spare slot doubled
    /// the allocation).
    #[must_use]
    pub fn has_content_type(&self) -> bool {
        self.headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    }

    /// The optional `remote_addr` / `scheme` / `principal` fields, parsed
    /// into the request extensions dispatch inserts (see
    /// [`ConnectionInfo`]); the principal is cloned.
    #[must_use]
    #[cfg(test)]
    pub fn connection_info(&self) -> ConnectionInfo {
        ConnectionInfo {
            principal: self.principal.clone(),
            ..ConnectionInfo::parse(self.remote_addr.as_deref(), self.scheme.as_deref())
        }
    }

    /// The optional `remote_addr` / `scheme` / `principal` fields, parsed
    /// into the request extensions dispatch inserts (see [`ConnectionInfo`]),
    /// moving the principal out instead of cloning it (the parser already
    /// built it owned).
    #[must_use]
    pub fn take_connection_info(&mut self) -> ConnectionInfo {
        ConnectionInfo {
            principal: self.principal.take(),
            ..ConnectionInfo::parse(self.remote_addr.as_deref(), self.scheme.as_deref())
        }
    }
}

/// Minimum byte capacity reserved for a serialized response wire header
/// (the `[u32 BE header_len | header JSON]` prefix).  This is the *floor*
/// every buffered wire-header sizing site applies, via
/// [`header_capacity_with_floor`], on top of the adaptive
/// [`header_capacity_estimate`].
///
/// Typical wire headers are well under this reservation, so the
/// serializer usually writes without reallocating.
pub const WIRE_HEADER_RESERVE: usize = 192;

/// Header-name sort stack-buffer capacity — shared by the production
/// `header_write::write_headers` serializer and the bench-only serde
/// twin `bench_serde::WireHeaders::serialize`.  Both arms of the same-run
/// `wire_header_serde` criterion A/B must size their stack buffer
/// identically (the bench's invariant is "same code, different
/// serializer" — diverging caps would silently compare unequal
/// stack/heap fallback behaviour).  Declaring this once here makes the
/// invariant impossible to break by editing only one site.
const STACK_CAP: usize = 32;

/// Cheap upper-ish estimate of the serialized response wire-header JSON
/// byte length (excluding the 4-byte length prefix), so the response
/// `Vec` can be sized to serialize a header-heavy response **without
/// reallocating**.  Counts the fixed JSON scaffolding + version string +
/// each header's `"name":"value",` rendering (a repeated name is counted
/// once per value — a safe over-estimate).  Escape-heavy values can still
/// exceed it (rare → one growth); this only sets capacity, never the
/// emitted bytes.  Always combined with a [`WIRE_HEADER_RESERVE`] floor by
/// callers, so a small-header response never reserves less than before.
pub fn header_capacity_estimate(headers: &http::HeaderMap, metadata: &ResponseMetadata) -> usize {
    // `{"v":1,"status":NNN,"headers":{},"metadata":{"version":""}}` scaffold —
    // self-documenting via `str::len()` of the literal so a future scaffold
    // edit (new metadata field, renamed key, …) auto-recomputes the floor
    // instead of silently desynchronising a hand-counted constant.  The 3
    // `NNN` status bytes are baked into the literal: `http::StatusCode` is
    // constrained to 100..=999, so the serialized status is *always* exactly
    // 3 digits.  `str::len()` has been `const` since Rust 1.39, so this
    // still evaluates at compile time (== 59 bytes, byte-identical capacity).
    const SCAFFOLD: usize =
        "{\"v\":1,\"status\":NNN,\"headers\":{},\"metadata\":{\"version\":\"\"}}".len();
    let mut est = SCAFFOLD + metadata.version.len();
    for (name, value) in headers {
        est += name.as_str().len() + value.len() + 8;
    }
    est
}

/// Adaptive response wire-header capacity estimate, floored at
/// [`WIRE_HEADER_RESERVE`] so small-header responses never reserve less
/// than before. Locks the floor invariant in one place — every buffered
/// wire-header sizing site goes through this helper, so a future sizing
/// site cannot accidentally forget the `.max(WIRE_HEADER_RESERVE)` call.
///
/// `#[inline]` so the codegen at each call site matches the prior inlined
/// `header_capacity_estimate(...).max(WIRE_HEADER_RESERVE)` expression
/// byte-for-byte.
#[inline]
pub fn header_capacity_with_floor(headers: &http::HeaderMap, metadata: &ResponseMetadata) -> usize {
    header_capacity_estimate(headers, metadata).max(WIRE_HEADER_RESERVE)
}

/// Cheap estimate of the serialized `validation_errors` JSON array byte
/// length, added to the response-`Vec` capacity **only on the 422 path**
/// (`validation_errors` is `None` for every other status, so the hot success
/// path pays nothing).  Each item renders as
/// `{"path":"…","code":"…","message":"…"},` inside the
/// `,"validation_errors":[…]` wrapper — count the field bytes plus a fixed
/// per-item scaffold.  Absent `code`/`message` only shrink the real output,
/// but escape-heavy values (quotes, backslashes, control characters, which
/// grow when escaped) can exceed the estimate (rare → one growth); this only
/// sets capacity, never the emitted bytes.
fn validation_errors_capacity_estimate(items: &[ValidationErrorItem<'_>]) -> usize {
    // `,"validation_errors":[]` wrapper, plus per item the
    // `{"path":"","code":"","message":""},` scaffold — both sized via
    // `str::len()` of the literals they document so a future shape change
    // (renamed field, extra field) auto-recomputes the floor instead of
    // silently desynchronising a hand-counted constant.  The literals'
    // empty values are themselves the worst case: absent `code`/`message`
    // only shrink the rendered output, so this stays a safe upper bound.
    const WRAPPER: usize = ",\"validation_errors\":[]".len();
    const ITEM_SCAFFOLD: usize = "{\"path\":\"\",\"code\":\"\",\"message\":\"\"},".len();
    let mut est = WRAPPER;
    for item in items {
        est += ITEM_SCAFFOLD
            + item.path.len()
            + item.code.as_deref().map_or(0, str::len)
            + item.message.as_deref().map_or(0, str::len);
    }
    est
}

/// Append `[u32 BE header_len | header JSON]` to `out`.  Returns `false`
/// when the serialized header JSON exceeds `u32::MAX` bytes — unreachable for
/// any real `HeaderMap` (4 GiB of header JSON), so callers map it to a `500`
/// wire response instead of panicking on the response path.
#[must_use]
fn write_wire_header_into(
    out: &mut Vec<u8>,
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
    validation_errors: Option<&[ValidationErrorItem<'_>]>,
) -> bool {
    out.extend_from_slice(&[0u8; 4]);
    let start = out.len();
    header_write::write_response_header(out, status, headers, metadata, validation_errors);
    // A serialized response header never approaches `u32::MAX` (4 GiB of
    // header JSON is unreachable for any real `HeaderMap`); on the impossible
    // overflow report `false` so the caller emits a `500` rather than
    // panicking on the response path.
    u32::try_from(out.len() - start)
        .is_ok_and(|header_len| finish_wire_header(out, start, header_len))
}

/// Backfills a representable header length without changing the emitted bytes.
#[inline]
fn finish_wire_header(out: &mut [u8], start: usize, header_len: u32) -> bool {
    out[start - 4..start].copy_from_slice(&header_len.to_be_bytes());
    true
}

/// Allocate a response `Vec` sized for `[u32 BE header_len | header JSON]`
/// (plus `body_reserve` bytes of body the caller appends afterwards) and
/// serialize the wire header into it.  The `Err` arm carries the already
/// built `error_wire(500, HEADER_TOO_LARGE_MSG)` wire response for the
/// unreachable `u32` header-length overflow, so callers recover with
/// `unwrap_or_else(|wire| wire)` (or an early `return wire`) instead of each
/// repeating the same `500` recovery.
///
/// Single home for the sizing rule [`to_wire_bytes`],
/// [`build_wire_header_bytes`] and [`build_wire_header_bytes_hoisting`]
/// each used to spell out verbatim: [`header_capacity_with_floor`] plus,
/// on the 422 path only, [`validation_errors_capacity_estimate`].
/// `#[inline]` keeps each call site's codegen identical to the block it
/// replaced (`body_reserve` is a constant `0` at two of the three), so
/// reserved capacity and emitted bytes are unchanged.
#[inline]
fn build_header_vec(
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
    validation_errors: Option<&[ValidationErrorItem<'_>]>,
    body_reserve: usize,
) -> Result<Vec<u8>, Vec<u8>> {
    let header_cap = header_capacity_with_floor(headers, metadata)
        + validation_errors.map_or(0, validation_errors_capacity_estimate);
    // `4 + header_cap + body_reserve` cannot overflow `usize` on a 64-bit
    // target (it would require a multi-exabyte body); plain `+` is used so
    // the hot response path keeps its exact arithmetic — a `saturating_add`
    // variant was benchmarked and cost ~2-3% on the small
    // `wire_path`/`request_headers_path` cases for zero real-world benefit.
    // The `validation_errors` term is `0` for every non-422 response (the hot
    // success path is byte-for-byte unchanged); on the 422 path it sizes the
    // `Vec` to serialise the hoisted errors without the mid-write realloc a
    // hoist-blind estimate paid (locked by tests/alloc_budget.rs case F).
    let mut out = Vec::with_capacity(4 + header_cap + body_reserve);
    let header_written =
        write_wire_header_into(&mut out, status, headers, metadata, validation_errors);
    finish_header_vec(out, header_written)
}

/// Converts the impossible 4 GiB header overflow into the canonical 500 wire.
#[inline]
fn finish_header_vec(out: Vec<u8>, header_written: bool) -> Result<Vec<u8>, Vec<u8>> {
    if header_written {
        Ok(out)
    } else {
        Err(error_wire(500, HEADER_TOO_LARGE_MSG))
    }
}

/// Append `[u32 BE header_len | header JSON]` (no `validation_errors`)
/// straight into `out` — the `Vec`-appending sibling of
/// [`write_wire_header_into_slice`], used by the buffered direct-streaming
/// response assembler (`dispatch::finish_buffered_wire`).  Wraps the
/// private [`write_wire_header_into`] so the internal [`ValidationErrorItem`]
/// type stays out of the crate-visible surface.
#[must_use]
pub fn write_wire_header_into_vec(
    out: &mut Vec<u8>,
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> bool {
    write_wire_header_into(out, status, headers, metadata, None)
}

/// One entry in the wire header's `validation_errors` array.  Fields
/// are best-effort: missing values in the source body become `None`. String
/// fields borrow from the 422 body on the strict parse path (every field a
/// plain, escape-free string), so hoisting allocates nothing per error in
/// that common case; the lenient fallback (an escape, a wrong-typed field, a
/// duplicate key, a non-object element) owns every field.
/// The `Serialize` derive is **bench-only** — production serializes these
/// fields with the hand-rolled `header_write` writer, never via serde.
#[derive(Debug)]
#[cfg_attr(any(test, feature = "bench-support"), derive(serde::Serialize))]
struct ValidationErrorItem<'a> {
    path: Cow<'a, str>,
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(skip_serializing_if = "Option::is_none")
    )]
    code: Option<Cow<'a, str>>,
    #[cfg_attr(
        any(test, feature = "bench-support"),
        serde(skip_serializing_if = "Option::is_none")
    )]
    message: Option<Cow<'a, str>>,
}

/// The fixed, single-entry header map every [`error_wire`] response
/// carries.  It is a compile-time constant in everything but name, so it
/// is built **once** instead of re-allocating a `HeaderMap` table and
/// re-hashing `content-type` on every error response (400/404/405/413/500
/// plus every JNI panic and setup fallback).
static ERROR_WIRE_HEADERS: LazyLock<http::HeaderMap> = LazyLock::new(|| {
    let mut headers = http::HeaderMap::with_capacity(1);
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers
});

/// Build a wire-format error response with a plain-text body.
///
/// Used by every dispatch entry point for its synthesised failures
/// (malformed input, limits, deadline, …) and by the JNI bridge / C ABI for
/// their setup failures (a caught panic uses [`panic_error_wire`]).  The
/// response always carries `content-type: text/plain; charset=utf-8`.  A
/// `status` outside `100..=999` (not a three-digit HTTP status) is answered
/// as `500`, so the header is always valid JSON the host decoders accept.
#[must_use]
pub fn error_wire(status: u16, msg: &str) -> Vec<u8> {
    #[cfg(feature = "tracing")]
    crate::obs::error_response(error_status(status), msg);
    error_wire_untraced(status, msg)
}

/// A `status` outside `100..=999` becomes `500` (see [`error_wire`]).
const fn error_status(status: u16) -> u16 {
    if matches!(status, 100..=999) {
        status
    } else {
        500
    }
}

/// [`error_wire`] without the `tracing` hook: for a wire whose failure was
/// already reported inside its dispatch span (a truncated stream, see
/// `StreamOutcome::error_wire`).
#[must_use]
pub fn error_wire_untraced(status: u16, msg: &str) -> Vec<u8> {
    let status = error_status(status);
    let headers = &*ERROR_WIRE_HEADERS;
    let metadata = ResponseMetadata::current();
    // Write the header + plain-text body straight into one buffer.  An error
    // body is never JSON, so it never participates in 422 `validation_errors`
    // hoisting — routing through `to_wire_bytes` would only add an
    // intermediate `Bytes::copy_from_slice(msg)` allocation plus a second copy
    // of the same bytes into the final `Vec`.  The error header is a single
    // `content-type`, so it can never approach `u32::MAX`; the
    // `write_wire_header_into` overflow signal is unreachable here and ignored.
    let body = msg.as_bytes();
    // The fixed single `content-type: text/plain; charset=utf-8` header plus
    // the SemVer version field stays well under `WIRE_HEADER_RESERVE` (192
    // bytes): `SCAFFOLD(59) + version.len() + (12 + 25 + 8) = 104 +
    // version.len()`.  Even a pathological 80-byte SemVer still fits, so the
    // `.max(WIRE_HEADER_RESERVE)` floor of the prior
    // `header_capacity_estimate(...).max(WIRE_HEADER_RESERVE)` call ALWAYS
    // won — the estimate call and its `HeaderMap` iteration were pure wasted
    // work on every error response (called from every malformed-wire /
    // wrong-version / unknown-app / panic-fallback path).  The debug-assert
    // below locks the invariant: if a future change (a longer SemVer, a
    // second baked-in header) ever pushes the estimate over the floor, debug
    // builds fail loudly so the floor can be revisited.
    debug_assert!(
        header_capacity_estimate(headers, &metadata) <= WIRE_HEADER_RESERVE,
        "error_wire header estimate must fit WIRE_HEADER_RESERVE"
    );
    let header_cap = WIRE_HEADER_RESERVE;
    let mut out = Vec::with_capacity(4 + header_cap + body.len());
    let _ = write_wire_header_into(&mut out, status, headers, &metadata, None);
    out.extend_from_slice(body);
    out
}

/// Build the `500` wire response a host returns for a **caught panic**
/// (e.g. the JNI bridge's `catch_unwind` guards): the same plain-text shape
/// as [`error_wire`], plus `"panicked":"true"` in the response `metadata`, so
/// the host can tell an engine panic from an ordinary handler `500` (the
/// Java proxy logs it at WARN and reports it to its `DispatchObserver`s).
#[must_use]
pub fn panic_error_wire(msg: &str) -> Vec<u8> {
    flagged_error_wire(500, msg, header_write::ErrorFlag::Panicked)
}

/// Build an error wire for a request whose **handler already ran** but whose
/// response could not be delivered (the JNI DIRECT overflow stash refusing a
/// finished response): the same plain-text shape as [`error_wire`], plus
/// `"handler_ran":"true"` in the response `metadata`, so a host can tell the
/// caller that the side effects happened and the request must not be retried
/// blindly.  A `status` outside `100..=999` is answered as `500`.
#[must_use]
pub fn handler_ran_error_wire(status: u16, msg: &str) -> Vec<u8> {
    #[cfg(feature = "tracing")]
    crate::obs::error_response(error_status(status), msg);
    flagged_error_wire(
        error_status(status),
        msg,
        header_write::ErrorFlag::HandlerRan,
    )
}

/// [`error_wire`]'s shape with a metadata flag (`status` already valid).
fn flagged_error_wire(status: u16, msg: &str, flag: header_write::ErrorFlag) -> Vec<u8> {
    let body = msg.as_bytes();
    let mut out = Vec::with_capacity(4 + WIRE_HEADER_RESERVE + body.len());
    out.extend_from_slice(&[0u8; 4]);
    header_write::write_flagged_response_header(&mut out, status, &ERROR_WIRE_HEADERS, flag);
    // A single `content-type` header: the length always fits in `u32`.
    let header_len = u32::try_from(out.len() - 4).unwrap_or(u32::MAX);
    finish_wire_header(&mut out, 4, header_len);
    out.extend_from_slice(body);
    out
}

/// Adapter: response parts → wire-format bytes.  Layout:
/// `[u32 BE header_len | JSON header | raw body]`.
///
/// **Reached only for a small `422`** — from the 422 branch of
/// `crate::dispatch::finish_buffered_wire` (buffered / direct-write) and of
/// [`crate::direct::finish_resumable`] (resumable DIRECT): such a response
/// must materialise the whole wire tail into an intermediate
/// `Vec` so its JSON body can be inspected and, on a best-effort basis,
/// any `{"errors": [...]}` payload hoisted into the wire header's
/// `validation_errors` field.  Java decoders can then read validation
/// failures with a single header parse while the original body is
/// preserved verbatim for clients that still rely on it.
///
/// Every non-422 status **bypasses this adapter entirely**: the buffered
/// and direct-write dispatchers stream response frames straight into the
/// destination buffer (the non-422 branches of the same two functions),
/// avoiding the intermediate
/// `Vec` copy this helper is only worth on the cold 422 path.  Kept `pub`
/// (not `pub(crate)`) because `alloc_budget.rs` case F asserts the 422
/// materialise path allocates a known-bounded number of buffers and its
/// docstring anchors to this symbol.
pub fn to_wire_bytes(parts: ResponseParts) -> Vec<u8> {
    let (status, headers, body_bytes, metadata) = parts;
    let validation_errors = if status == 422 {
        hoist::try_hoist_validation_errors(&headers, &body_bytes)
    } else {
        None
    };
    build_header_vec(
        status,
        &headers,
        &metadata,
        validation_errors.as_deref(),
        body_bytes.len(),
    )
    .map_or_else(|wire| wire, |out| append_wire_body(out, &body_bytes))
}

/// Appends the preserved 422 body after a successfully length-prefixed header.
#[inline]
fn append_wire_body(mut out: Vec<u8>, body: &[u8]) -> Vec<u8> {
    out.extend_from_slice(body);
    out
}

/// Build wire-format header bytes (`[u32 BE header_len | JSON header]`)
/// without a body — used by the `*_with_header` callback variants.
///
/// Sizes the buffer with the adaptive [`header_capacity_estimate`] (floored
/// at [`WIRE_HEADER_RESERVE`] so small-header responses never reserve less
/// than before), matching [`to_wire_bytes`] / `finish_buffered_wire`: a
/// many-header streaming response now serializes its header without the
/// mid-write reallocation the flat `WIRE_HEADER_RESERVE` reserve forced.
pub fn build_wire_header_bytes(
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> Vec<u8> {
    build_header_vec(status, headers, metadata, None, 0).unwrap_or_else(|wire| wire)
}

/// Build wire-format header bytes (`[u32 BE header_len | JSON header]`) for the
/// header-first streaming paths, **hoisting 422 `validation_errors`** from
/// `body` into the header — the same contract the buffered [`to_wire_bytes`]
/// upholds.  Java/FFI decoders can then read validation failures from the wire
/// header in EVERY dispatch mode (not just buffered / direct); the caller still
/// delivers the original body verbatim through its chunk sink.
///
/// For any non-422 status `body` is ignored and the output is byte-identical to
/// [`build_wire_header_bytes`] (the hot success path pays nothing).
pub fn build_wire_header_bytes_hoisting(
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
    body: &Bytes,
) -> Vec<u8> {
    if status != 422 {
        return build_wire_header_bytes(status, headers, metadata);
    }
    let validation_errors = hoist::try_hoist_validation_errors(headers, body);
    build_header_vec(status, headers, metadata, validation_errors.as_deref(), 0)
        .unwrap_or_else(|wire| wire)
}

/// Write `[u32 BE header_len | JSON header]` **straight into `out`**
/// with the hand-rolled [`header_write`] serializer, returning the exact
/// total header byte count regardless of whether it fit.  The
/// direct-write sibling of [`build_wire_header_bytes`] — no intermediate
/// `Vec`, byte-identical output to the previous `serde_json` path
/// (retained as `bench_serde::write_wire_header_into_slice_serde` for
/// the criterion A/B).
///
/// When the header fits (`returned <= out.len()`) `out[0..returned]`
/// holds the complete header.  When it does not fit, `out`'s contents are
/// partial/undefined (per the direct-write `Overflow` contract) but the
/// returned count is still exact, so the caller can report the precise
/// required size.
pub fn write_wire_header_into_slice(
    out: &mut [u8],
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> usize {
    let header_total = {
        let mut sink = header_write::SliceSink::new(out);
        // Reserve the 4-byte length prefix, then serialize the JSON body
        // straight after it; backfilled below once the length is known.
        sink.put(&[0u8; 4]);
        header_write::write_response_header(&mut sink, status, headers, metadata, None);
        sink.pos
    };
    if header_total <= out.len()
        && let Ok(json_len) = u32::try_from(header_total - 4)
    {
        // `json_len` only overflows `u32` when the header JSON exceeds 4 GiB,
        // which requires `out` itself to exceed 4 GiB — unreachable for any
        // real buffer.  Leave the length prefix zeroed in that impossible
        // case rather than panicking; the exact `header_total` is still
        // returned so the caller reports the precise required size.
        out[0..4].copy_from_slice(&json_len.to_be_bytes());
    }
    header_total
}

/// Hard upper bound on the wire header-JSON region, enforced **before**
/// any parse or allocation work.  The header carries method/path/query
/// plus the request headers as JSON; a legitimate header set is at most a
/// few tens of KiB, so 1 MiB is generous headroom while bounding the parse
/// work + header-vector allocation an attacker-controlled `header_len` can
/// force on a direct FFI caller (the Spring proxy is already
/// servlet-header-capped upstream).  An oversized header is rejected with a
/// wire `400` rather than parsed.
const MAX_WIRE_HEADER_BYTES: usize = 1024 * 1024;

/// Reject a decoded `header_len` that exceeds [`MAX_WIRE_HEADER_BYTES`]
/// before the header region is sliced or parsed.
fn check_header_len(header_len: usize) -> Result<(), String> {
    if header_len > MAX_WIRE_HEADER_BYTES {
        return Err(format!(
            "wire header_len ({header_len}) exceeds maximum of {MAX_WIRE_HEADER_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Validate the wire frame prefix and return the absolute byte offset at
/// which the request body region begins (= `4 + header_len`).  Shared by
/// [`split_wire_request`] (owned) and [`split_wire_borrowed`] (borrowed) —
/// the two used to inline the same prefix/length/range validation;
/// centralising it removes the duplicate logic and guarantees the two
/// paths can never drift in their error messages (the existing
/// `tests/wire_contract.rs` and `tests/wire_robustness.rs` integration
/// behavioural goldens stay byte-identical because the validation bytes
/// are the same).
///
/// `#[inline]` so both callers inline the helper exactly as before the
/// extraction — the helper has one branch per error site, so the inlined
/// codegen at the call site matches the pre-refactor codegen.
#[inline]
fn parse_wire_header_len(input: &[u8]) -> Result<usize, String> {
    if input.len() < 4 {
        return Err(format!(
            "wire input too short: {} bytes, need at least 4",
            input.len()
        ));
    }
    // `try_into()` cannot fail: the `input.len() < 4` guard above proves the
    // slice is exactly four bytes long.  The `.expect` is structural
    // documentation of that invariant, never reached at runtime.  Byte-identical
    // codegen to the prior `let mut + copy_from_slice` triplet (LLVM lowers both
    // to the same `bswap`-style instruction) — the wire-contract goldens and
    // the hand-vs-serde round-trip property test lock the byte behaviour.
    let header_len =
        u32::from_be_bytes(input[..4].try_into().expect("bounds checked above")) as usize;
    check_header_len(header_len)?;
    let total_header_end = 4usize.saturating_add(header_len);
    if total_header_end > input.len() {
        return Err(format!(
            "wire header_len ({header_len}) exceeds remaining input ({} bytes)",
            input.len() - 4
        ));
    }
    Ok(total_header_end)
}

/// Split a wire-format request into its header-JSON region and body —
/// both true zero-copy O(1) refcount views of the input allocation
/// (unlike `Vec::split_off`, which allocates a new vector and memcpys
/// the tail).
///
/// Two-phase with [`parse_wire_header`] so the deserialized header
/// can **borrow** its strings from the returned header bytes (the
/// caller keeps them alive on its stack frame).
pub fn split_wire_request(input: Vec<u8>) -> Result<(Bytes, Bytes), String> {
    let total_header_end = parse_wire_header_len(&input)?;
    // `Bytes::from(Vec<u8>)` is O(1) (Arc wrap, no copy), so the order of
    // validation vs Bytes wrap has no runtime effect.
    let mut input = Bytes::from(input);
    // O(1) splits: all views share the original allocation.
    let body = input.split_off(total_header_end);
    let header_json = input.slice(4..);
    Ok((header_json, body))
}

/// Borrowing sibling of [`split_wire_request`]: returns the header-JSON
/// region and body region as **sub-slices of `input`** — zero allocation,
/// zero refcount (unlike [`split_wire_request`], which wraps the input in
/// a `Bytes`).  The caller MUST keep `input` alive for as long as the
/// returned slices — and anything borrowing from them — are used.
pub fn split_wire_borrowed(input: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let total_header_end = parse_wire_header_len(input)?;
    Ok((&input[4..total_header_end], &input[total_header_end..]))
}

/// Deserialize the wire request header, borrowing every string from
/// `header_json` where possible (see [`WireRequestHeader`]).
///
/// Uses the hand-rolled [`header_read`] parser. On known fields it accepts
/// and rejects exactly what the previous `serde_json` derive path did
/// (retained as `bench_serde::parse_wire_header_serde` for the criterion
/// A/B): any key order, unknown keys ignored, plain strings borrowed /
/// escaped strings owned. Inside the value of an unknown key it is stricter
/// (it validates UTF-8 and `\u` surrogate pairs, which `IgnoredAny` skips).
#[cfg(any(test, feature = "bench-support"))]
#[inline]
pub fn parse_wire_header(header_json: &[u8]) -> Result<WireRequestHeader<'_>, String> {
    let mut header = WireRequestHeader::default();
    parse_wire_header_into(header_json, &mut header)?;
    Ok(header)
}

/// Parse the wire request header (as described above) into a caller-owned `out` (a fresh
/// [`WireRequestHeader::default`]), so the ~1 KB header is never copied
/// through a return; `out` is partly filled on `Err` and must be discarded.
#[inline]
pub fn parse_wire_header_into<'a>(
    header_json: &'a [u8],
    out: &mut WireRequestHeader<'a>,
) -> Result<(), String> {
    header_read::parse_into(header_json, out)
        .map_err(|e| format!("wire header JSON parse error: {e}"))
}
