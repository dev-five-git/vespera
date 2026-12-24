//! Binary wire format: request-header borrowing deserialization,
//! response-header serialization (straight from `http::HeaderMap`),
//! frame split/parse, and 422 `validation_errors` hoisting.
//!
//! The serialized byte layout is **locked** by tests/wire_contract.rs.

use std::borrow::Cow;
use std::cell::Cell;

use bytes::{Buf, Bytes};

use crate::envelope::ResponseMetadata;
use crate::internal::{ConnectionInfo, HEADER_TOO_LARGE_MSG, ResponseParts};

/// The JSON text of the text envelope API.
mod envelope_text;
pub use envelope_text::envelope_text;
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
/// String scan shared by the parser, the hoist and the serializer.
mod scan;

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

use header_write::JsonSink;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_flags;
#[cfg(test)]
pub mod tests_oracle;
#[cfg(test)]
mod tests_principal;

/// Wire format protocol version.  The JSON header's `v` field MUST
/// equal this for requests; responses always emit this value.
pub const WIRE_VERSION: u8 = 1;

// ── Wire Format Types (internal) ─────────────────────────────────────

/// Request wire header, built **by the hand-rolled [`header_read`] parser**,
/// which borrows every plain string straight from the wire bytes (zero
/// allocation) and owns only escaped strings.  Its serde twin is
/// `bench_serde::SerdeRequestHeader`.
#[derive(Debug, Default)]
pub struct WireRequestHeader<'a> {
    /// Wire protocol version; clients MUST send 1.
    pub v: u8,
    pub method: Cow<'a, str>,
    pub path: Cow<'a, str>,
    pub query: Cow<'a, str>,
    /// Request headers as a flat list of ranges of the header JSON (see
    /// [`HeaderPairs`]) — dispatch only ever *iterates*
    /// them (never looks one up by key), so a list skips the
    /// `HashMap` bucket allocation + per-key hashing entirely.
    /// Repeated names are forwarded as repeated request headers
    /// (valid HTTP; the previous `HashMap` silently kept the last
    /// duplicate of a degenerate duplicate-key JSON header).
    pub headers: HeaderPairs<'a>,
    /// Optional name of the target app for multi-app routing.  When
    /// omitted, or empty / whitespace-only after ASCII trimming, the request
    /// is dispatched to the default app registered via
    /// [`crate::register_app`].  A non-empty name is trimmed (ASCII
    /// whitespace) before lookup.  Use [`crate::register_app_named`]
    /// to register additional named apps.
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
    pub remote_addr: Option<Cow<'a, str>>,
    /// Optional scheme the client used (`"http"` / `"https"`, ASCII
    /// case-insensitive, surrounding ASCII whitespace ignored).  Inserted as
    /// an [`http::uri::Scheme`] request extension (`Extension<Scheme>`); any
    /// other value (including one padded with Unicode whitespace) is ignored.
    pub scheme: Option<Cow<'a, str>>,
    /// Optional authenticated principal set by the **trusted host** (never
    /// derived from client headers) — see [`crate::Principal`].  Inserted
    /// as a `Principal` request extension; `null` / absent → none.
    pub principal: Option<crate::Principal>,
}

impl WireRequestHeader<'_> {
    /// Iterate the parsed request headers as `(&str, &str)` pairs — the
    /// shape every wire dispatch entry point hands to `build_split_request`.
    #[inline]
    pub fn iter_str_pairs(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.headers.iter()
    }

    /// Whether the request carries a `Content-Type` header (ASCII
    /// case-insensitive, as `HeaderName` parsing lowercases it).  A caller
    /// that knows it is present passes `default_json_when_absent = false`, so
    /// the request `HeaderMap` reserves no slot for a default it never adds
    /// (`http` sizes its table in steps: 12 headers + 1 spare slot doubled
    /// the allocation).
    #[must_use]
    pub fn has_content_type(&self) -> bool {
        self.headers.contains("content-type")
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

/// Header-name sort stack-buffer capacity — shared by the production
/// `header_write::write_headers` serializer and the bench-only serde
/// twin `bench_serde::WireHeaders::serialize`.  Both arms of the same-run
/// `wire_header_serde` criterion A/B must size their stack buffer
/// identically (the bench's invariant is "same code, different
/// serializer" — diverging caps would silently compare unequal
/// stack/heap fallback behaviour).  Declaring this once here makes the
/// invariant impossible to break by editing only one site.
const STACK_CAP: usize = 32;

thread_local! {
    /// What this thread writes wire headers in, kept from one response to the
    /// next.  A header is out of it while it is lent ([`with_wire_header`]).
    static HEADER: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Room for nearly every header, made at once by a thread's first one.
const USUAL_HEADER_BYTES: usize = 512;

/// The most memory a thread keeps for its next header.
const KEPT_HEADER_BYTES: usize = 8 * 1024;

/// Write the wire header of a response, `[u32 BE header_len | JSON header]`, and
/// lend it to `take`.  `body` matters for a `422` only: the errors of a small
/// JSON validation envelope go into the header (see [`hoist`]).
///
/// A header is as long as it is written: the length of its JSON depends on every
/// byte of the values (a quote takes two, so does a non-ASCII byte).  So it is
/// written first, into memory of the thread, and the response is then allocated
/// to the byte.  Measuring it before writing it reads all values twice.
///
/// `take` gets the `500` to answer instead when the JSON is longer than the
/// length prefix can say (4 GiB; no real `HeaderMap`).
pub fn with_wire_header<R>(
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
    body: &[u8],
    take: impl FnOnce(Result<&[u8], Vec<u8>>) -> R,
) -> R {
    // Taken out, not borrowed: `take` may call the host, which may dispatch
    // again on this thread.
    let mut header = HEADER.try_with(Cell::take).unwrap_or_default();
    header.clear();
    header.reserve(USUAL_HEADER_BYTES);
    header.extend_from_slice(&[0; 4]);
    header_write::write_response_header(&mut header, status, headers, metadata);
    if status == 422
        && let Some(body) = hoist::hoistable(headers, body)
    {
        // The errors are the last member: they go before the closing brace.
        header.pop();
        hoist::append_validation_errors(&mut header, body);
        header.push(b'}');
    }
    let taken = take(length_prefix(header.len() - 4).map(|prefix| {
        header[..4].copy_from_slice(&prefix);
        &header[..]
    }));
    if header.capacity() <= KEPT_HEADER_BYTES {
        let _ = HEADER.try_with(|kept| kept.set(header));
    }
    taken
}

/// The prefix of a header whose JSON takes `len` bytes, or the `500` to answer
/// when it cannot say that.
fn length_prefix(len: usize) -> Result<[u8; 4], Vec<u8>> {
    u32::try_from(len)
        .map(u32::to_be_bytes)
        .map_err(|_| error_wire(500, HEADER_TOO_LARGE_MSG))
}

/// The header JSON of an error wire: constant but for the status digits, which
/// [`constant_error_wire`] fills in.  `$flag` is appended to its metadata, as a
/// JSON **string** member (not a boolean) so that it stays inside the
/// documented `metadata` `string -> string` shape that every existing decoder
/// (e.g. the Java `WireHeaderDecoder.readStringMap`) already accepts — an
/// older decoder simply sees one more metadata entry.
macro_rules! error_header {
    ($flag:literal) => {
        concat!(
            "{\"v\":1,\"status\":000,",
            "\"headers\":{\"content-type\":\"text/plain; charset=utf-8\"},",
            "\"metadata\":{\"version\":\"",
            env!("CARGO_PKG_VERSION"),
            "\"",
            $flag,
            "}}"
        )
    };
}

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
    constant_error_wire(error_header!(""), status, msg)
}

/// Build the `500` wire response a host returns for a **caught panic**
/// (e.g. the JNI bridge's `catch_unwind` guards): the same plain-text shape
/// as [`error_wire`], plus `"panicked":"true"` in the response `metadata`, so
/// the host can tell an engine panic from an ordinary handler `500` (the
/// Java proxy logs it at WARN and reports it to its `DispatchObserver`s).
#[must_use]
pub fn panic_error_wire(msg: &str) -> Vec<u8> {
    constant_error_wire(error_header!(",\"panicked\":\"true\""), 500, msg)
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
    constant_error_wire(error_header!(",\"handler_ran\":\"true\""), status, msg)
}

/// `[u32 BE header_len | header | msg]` in one allocation of that exact size,
/// for a constant `header` ([`error_header`]) with `status` (`500` when it is
/// not a three-digit one) written into it.
fn constant_error_wire(header: &str, status: u16, msg: &str) -> Vec<u8> {
    const STATUS_AT: usize = 4 + header_write::STATUS_AT;
    let mut out = Vec::with_capacity(4 + header.len() + msg.len());
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(header.as_bytes());
    out[STATUS_AT..STATUS_AT + 3]
        .copy_from_slice(&header_write::status_digits(error_status(status)));
    // A header of a hundred bytes: its length always fits in `u32`.
    let header_len = u32::try_from(header.len()).unwrap_or(u32::MAX);
    out[..4].copy_from_slice(&header_len.to_be_bytes());
    out.extend_from_slice(msg.as_bytes());
    out
}

/// Adapter: response parts → wire-format bytes.  Layout:
/// `[u32 BE header_len | JSON header | raw body]`.
///
/// **Reached only for a small `422`** — from the 422 branch of
/// `crate::dispatch::finish_buffered_wire` (buffered / direct-write) and of
/// [`crate::direct::write_response`] (DIRECT): such a response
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
    let (status, headers, body, metadata) = parts;
    with_wire_header(status, &headers, &metadata, &body, |header| {
        header.map_or_else(|wire| wire, |header| [header, &body[..]].concat())
    })
}

/// Build wire-format header bytes (`[u32 BE header_len | JSON header]`)
/// without a body, in one allocation of their size.
pub fn build_wire_header_bytes(
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) -> Vec<u8> {
    with_wire_header(status, headers, metadata, &[], |header| {
        header.map_or_else(|wire| wire, <[u8]>::to_vec)
    })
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
/// undefined (per the direct-write `Overflow` contract) but the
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
        header_write::write_response_header(&mut sink, status, headers, metadata);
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
    let mut header_json = Bytes::from(input);
    // O(1): both views share the original allocation, and stepping over the
    // length prefix only moves the first one's start (a `slice` would take
    // another reference and release this one).
    let body = header_json.split_off(total_header_end);
    header_json.advance(4);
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
        .map_err(|reason| format!("wire header JSON parse error: {reason}"))
}
