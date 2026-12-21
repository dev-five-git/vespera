//! Hand-rolled serializer for the **fixed-schema response wire header**
//! — the byte-for-byte replacement for the `serde_json::to_writer` path
//! that used to render `bench_serde::WireResponseHeader`.
//!
//! Output is **byte-identical** to `serde_json`'s compact serialization
//! (locked by `tests/wire_contract.rs` and the in-crate round-trip
//! property test in `wire.rs`):
//!
//! ```text
//! {"v":1,"status":<u16>,"headers":<sorted map>,
//!  "metadata":{"version":"<v>"}[,"validation_errors":[...]]}
//! ```
//!
//! The string escaper reproduces exactly the set `serde_json` (and the
//! Java `VesperaWireCodec.writeJsonString`) emit: only `"`, `\`, and the
//! C0 controls (`\b \t \n \f \r`, else `\u00XX` in lowercase hex) are
//! escaped; `/` and 0x7F pass through, and every byte `>= 0x80` of a UTF-8
//! string is copied through verbatim (raw UTF-8).  Header **values** are the
//! one deliberate exception: they are byte strings rendered under the
//! Latin-1 contract (each byte `>= 0x80` becomes the `char` `U+0080..=U+00FF`,
//! see [`crate::header_latin1`]) — identical to `serde_json` for ASCII.

use crate::envelope::ResponseMetadata;

use super::{STACK_CAP, ValidationErrorItem, WIRE_VERSION};

/// Byte sink abstraction so one serializer serves both the growable
/// `Vec<u8>` path ([`super::write_wire_header_into`]) and the fixed
/// `&mut [u8]` direct-write path ([`super::write_wire_header_into_slice`],
/// which copies the prefix that fits and counts the overflow).
pub(super) trait JsonSink {
    fn put(&mut self, data: &[u8]);
}

impl JsonSink for Vec<u8> {
    #[inline]
    fn put(&mut self, data: &[u8]) {
        self.extend_from_slice(data);
    }
}

/// Fixed-slice sink: copies the prefix that fits into `buf` and *counts*
/// the rest, so the caller can report the exact size needed on overflow
/// without allocating or panicking.  `pos` is the running total of bytes
/// the serializer asked to write (it may exceed `buf.len()`) — the
/// direct-write `Overflow` contract.
pub(super) struct SliceSink<'a> {
    buf: &'a mut [u8],
    pub(super) pos: usize,
}

impl<'a> SliceSink<'a> {
    pub(super) fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl JsonSink for SliceSink<'_> {
    #[inline]
    fn put(&mut self, data: &[u8]) {
        if self.pos < self.buf.len() {
            let n = data.len().min(self.buf.len() - self.pos);
            self.buf[self.pos..self.pos + n].copy_from_slice(&data[..n]);
        }
        self.pos += data.len();
    }
}

/// `io::Write` adapter so the bench-only `serde_json::to_writer` arm in
/// `bench_serde::write_wire_header_into_slice_serde` can drive the same
/// overflow-counting sink the production hand-rolled path uses — locking
/// `SliceSink` as the single source of truth and removing the structurally
/// identical `SliceWriter` duplicate that used to live in `wire.rs`.
///
/// Gated on `test` / `bench-support` because that A/B twin is the only
/// caller; production reaches `SliceSink` through [`JsonSink`].
#[cfg(any(test, feature = "bench-support"))]
impl std::io::Write for SliceSink<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        JsonSink::put(self, data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ── serde_json-exact string escaping ─────────────────────────────────
//
// Reproduces `serde_json`'s `ESCAPE` lookup table + `write_char_escape`
// byte-for-byte: index by source byte, `0` means "copy verbatim",
// anything else selects an escape.  Identical to the table the Java
// `writeJsonString` encodes by hand.

const BB: u8 = b'b'; // \x08 -> \b
const TT: u8 = b't'; // \x09 -> \t
const NN: u8 = b'n'; // \x0A -> \n
const FF: u8 = b'f'; // \x0C -> \f
const RR: u8 = b'r'; // \x0D -> \r
const QU: u8 = b'"'; // \x22 -> \"
const BS: u8 = b'\\'; // \x5C -> \\
const UU: u8 = b'u'; // other C0 control -> \u00XX
const XX: u8 = 0; // verbatim (no escape)

#[rustfmt::skip]
static ESCAPE: [u8; 256] = [
    //  0    1    2    3    4    5    6    7    8    9    A    B    C    D    E    F
    UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  BB,  TT,  NN,  UU,  FF,  RR,  UU,  UU, // 0
    UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU,  UU, // 1
    XX,  XX,  QU,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 2
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 3
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 4
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  BS,  XX,  XX,  XX, // 5
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 6
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 7
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 8
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // 9
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // A
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // B
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // C
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // D
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // E
    XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX,  XX, // F
];

const HEX: &[u8; 16] = b"0123456789abcdef";

// ── pre-baked metadata segment for the production fast path ──────────
//
// `ResponseMetadata::current()` ([`crate::envelope`]) — the version constructor
// every production response producer reaches for — stores
// `Cow::Borrowed(env!("CARGO_PKG_VERSION"))`.  That `'static` string is also
// the only value the byte-identity guard `hand_serialize_matches_serde_serialize`
// in `wire/tests.rs` exercises through the current() path.
//
// SemVer (`[0-9a-zA-Z.+-]`) never trips the `ESCAPE` table, so
// `write_json_string` over `metadata.version` here would emit exactly the
// bytes already baked into the const below.  Skipping the per-byte escape
// scan + the two surrounding `sink.put` calls saves ~5-10 ESCAPE lookups
// + 3 indirect sink puts on EVERY wire response (buffered / direct-write /
// streaming) when the metadata is `current()`.  Manually-constructed
// `ResponseMetadata` (tests, custom callers) or any `Cow::Owned` version
// falls through to the general path, so the slow-path output is byte-for-byte
// unchanged for non-`current()` inputs.

/// Engine version — the string `ResponseMetadata::current()` stores in its
/// `version` field.  Compared **by content** (a length check plus a
/// ~5-byte `memcmp`) by the production fast path below.  Identity
/// (`ptr::eq`) must not be used instead: a `const` has no stable address, so
/// whether two uses share one allocation depends on codegen-unit partitioning
/// and silently flips with unrelated edits or a toolchain change.
const VESPERA_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Pre-baked `,"metadata":{"version":"X.Y.Z"}` segment for the production
/// fast path — byte-identical to what the general `write_json_string` path
/// produces for `ResponseMetadata::current()`'s SemVer version (SemVer is
/// drawn from `[0-9a-zA-Z.+-]`, none of which trip the `ESCAPE` table).
/// Emitted in one bulk `sink.put` instead of three calls + a per-byte scan
/// over the same string.
const METADATA_SEGMENT_CURRENT: &[u8] = concat!(
    ",\"metadata\":{\"version\":\"",
    env!("CARGO_PKG_VERSION"),
    "\"}"
)
.as_bytes();

/// Metadata segment of a caught-panic error response: the current version
/// plus `"panicked":"true"`.  The flag is a JSON **string** (not a boolean)
/// so it stays inside the documented `metadata` `string -> string` shape that
/// every existing decoder (e.g. the Java `WireHeaderDecoder.readStringMap`)
/// already accepts — an older decoder simply sees one more metadata entry.
const METADATA_SEGMENT_PANICKED: &[u8] = concat!(
    ",\"metadata\":{\"version\":\"",
    env!("CARGO_PKG_VERSION"),
    "\",\"panicked\":\"true\"}"
)
.as_bytes();

/// Metadata segment of an error response synthesized **after the handler
/// ran** (its response was produced but could not be delivered, e.g. the
/// DIRECT overflow stash refused it): the current version plus
/// `"handler_ran":"true"`, a JSON string for the same reason as
/// [`METADATA_SEGMENT_PANICKED`].  A host must not blindly retry such a
/// request: the handler's side effects already happened.
const METADATA_SEGMENT_HANDLER_RAN: &[u8] = concat!(
    ",\"metadata\":{\"version\":\"",
    env!("CARGO_PKG_VERSION"),
    "\",\"handler_ran\":\"true\"}"
)
.as_bytes();

/// Which flag a synthesized error header carries in its metadata.
#[derive(Clone, Copy)]
pub(super) enum ErrorFlag {
    /// `"panicked":"true"`: a caught panic.
    Panicked,
    /// `"handler_ran":"true"`: the handler ran, its response was lost.
    HandlerRan,
}

/// Serialize a flagged error response header (no length prefix): identical
/// to [`write_response_header`] for `ResponseMetadata::current()` except
/// that the metadata object also carries the [`ErrorFlag`] entry.
pub(super) fn write_flagged_response_header<S: JsonSink>(
    sink: &mut S,
    status: u16,
    headers: &http::HeaderMap,
    flag: ErrorFlag,
) {
    const _: () = assert!(WIRE_VERSION == 1);
    sink.put(b"{\"v\":1,\"status\":");
    write_status_code(sink, status);
    sink.put(b",\"headers\":");
    write_headers(sink, headers);
    sink.put(match flag {
        ErrorFlag::Panicked => METADATA_SEGMENT_PANICKED,
        ErrorFlag::HandlerRan => METADATA_SEGMENT_HANDLER_RAN,
    });
    sink.put(b"}");
}

/// Append `s` as a quoted, escaped JSON string straight into `sink` —
/// the byte-for-byte analogue of `serde_json`'s `format_escaped_str`.
/// Runs of non-escaped bytes are copied in bulk; only the escape set
/// above is rewritten.
#[inline]
fn write_json_string<S: JsonSink>(sink: &mut S, s: &str) {
    write_json_bytes::<S, false>(sink, s.as_bytes());
}

/// Append a header **value** as a quoted JSON string under the wire's
/// Latin-1 contract (see [`crate::header_latin1`]): every value byte
/// becomes the `char` with the same code point, so a byte `>= 0x80` is
/// emitted as its two-byte UTF-8 encoding (`U+0080..=U+00FF`) instead of
/// the whole value being dropped.  Visible-ASCII values — the only ones
/// `to_str()` accepted before — produce byte-identical output.
#[inline]
fn write_header_value_string<S: JsonSink>(sink: &mut S, value: &http::HeaderValue) {
    write_json_bytes::<S, true>(sink, value.as_bytes());
}

/// Shared escaper behind [`write_json_string`] (`LATIN1 = false`: input is
/// UTF-8, bytes `>= 0x80` pass through verbatim) and
/// [`write_header_value_string`] (`LATIN1 = true`: each byte `>= 0x80` is
/// one Latin-1 `char`, re-encoded as two UTF-8 bytes).
fn write_json_bytes<S: JsonSink, const LATIN1: bool>(sink: &mut S, bytes: &[u8]) {
    sink.put(b"\"");
    let mut start = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        let escape = ESCAPE[byte as usize];
        if escape == XX {
            if LATIN1 && byte >= 0x80 {
                if start < i {
                    sink.put(&bytes[start..i]);
                }
                sink.put(&[0xC0 | (byte >> 6), 0x80 | (byte & 0x3F)]);
                start = i + 1;
            }
            continue;
        }
        if start < i {
            sink.put(&bytes[start..i]);
        }
        // For every short-form escape the `ESCAPE` table's value IS the literal
        // escape character the JSON spec specifies — `ESCAPE[0x08] = b'b'`,
        // `ESCAPE[0x22] = b'"'`, `ESCAPE[0x5C] = b'\\'`, etc. — so `[b'\\', escape]`
        // is byte-identical to the per-arm literal (`b"\\b"`, `b"\\\""`, ...) it
        // replaces.  Collapsing the seven copy-pasted arms removes the drift hazard
        // of one of them diverging during refactoring.  Byte-identity is locked by
        // `hand_serialize_matches_serde_serialize` + `hand_serialize_matches_serde_for_tiny_header_maps`
        // in `wire/tests.rs` and the end-to-end `tests/wire_contract.rs`.
        match escape {
            BB | TT | NN | FF | RR | QU | BS => sink.put(&[b'\\', escape]),
            // `UU`: a C0 control with no short form -> `\u00XX` (lowercase hex).
            _ => sink.put(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(byte >> 4) as usize],
                HEX[(byte & 0xF) as usize],
            ]),
        }
        start = i + 1;
    }
    if start < bytes.len() {
        sink.put(&bytes[start..]);
    }
    sink.put(b"\"");
}

/// Append a 3-digit HTTP status code (100-999) as ASCII — the
/// byte-identical replacement for the prior generic
/// `write_u64(sink, u64::from(status))` call.  `http::StatusCode`
/// enforces the 100..=999 range (`axum::response::Response::status()`
/// returns it), so the loop, the 20-byte stack buffer, and the
/// `u16 → u64` widening the generic writer carried are all redundant
/// for the sole caller.  Mirrors the Rust-side fast path in
/// `write_headers` (0-key) and the Java-side inlined-digit pattern
/// in `VesperaWireCodec.java::fillHeaderJson` (`'0' + WIRE_VERSION`).
/// Byte-identical output — locked by `hand_serialize_matches_serde_serialize`
/// in `wire/tests.rs` and the end-to-end `tests/wire_contract.rs`.
fn write_status_code<S: JsonSink>(sink: &mut S, status: u16) {
    debug_assert!(
        (100..=999).contains(&status),
        "HTTP status must be 100..=999"
    );
    // Each digit is bounded to 0..=9 (1..=9 for `hundreds`) so the `u8`
    // conversion never truncates in practice; `u8::try_from` is the
    // pedantic-clippy-clean form (matches the original `write_u64`'s
    // `u8::try_from(v % 10).unwrap_or(0)` and compiles to the same
    // no-op truncation in release builds).
    let hundreds = u8::try_from(status / 100).unwrap_or(0);
    let tens = u8::try_from((status / 10) % 10).unwrap_or(0);
    let ones = u8::try_from(status % 10).unwrap_or(0);
    sink.put(&[b'0' + hundreds, b'0' + tens, b'0' + ones]);
}

/// Serialize an [`http::HeaderMap`] as the wire's sorted name -> value
/// JSON map — byte-compatible with `bench_serde::WireHeaders`:
/// - names sort in byte order (`HeaderName`s are lowercase ASCII, so
///   `sort_unstable` equals the prior `BTreeMap` ordering);
/// - single-valued headers render as a JSON string, repeated names as a
///   JSON array in insertion order;
/// - values render through the Latin-1 contract
///   ([`write_header_value_string`]): visible ASCII verbatim, each
///   `obs-text` byte `>= 0x80` as the `char` with the same code point.
fn write_headers<S: JsonSink>(sink: &mut S, headers: &http::HeaderMap) {
    // `STACK_CAP` is `use`d from the parent `wire` module so the bench
    // A/B twin and this production path stay locked to the same cap.
    let key_count = headers.keys_len();
    // Fast path for the overwhelmingly common bodyless response: skip
    // initialising the 32-slot stack entry array AND the (no-op) sort that the
    // general path below always pays — a bodyless `GET` returning a bare string
    // has ZERO response headers.  Output is byte-identical.
    if key_count == 0 {
        sink.put(b"{}");
        return;
    }

    // `HeaderMap::len()` counts VALUES while `keys_len()` counts distinct
    // NAMES, so `len() == keys_len()` is an exact, documented-API test for
    // "no name is repeated".  In that case `headers.iter()` already yields
    // every `(&HeaderName, &HeaderValue)` pair exactly once, so each value is
    // captured during the same pass that collects the names — and the
    // per-name `get_all(name)` string hash + table probe that used to be paid
    // for EVERY distinct response header (on every wire response: buffered,
    // direct-write, and streaming) disappears entirely.  Repeated names (the
    // `set-cookie` case) keep the unchanged `get_all` array rendering.
    // Sort names in a stack buffer for the common small-header response;
    // larger sets fall back to a heap `Vec`.  Output is byte-identical either
    // way (same sorted order over the same names), and a 1-entry slice is
    // trivially sorted — which is why the former `key_count == 1` special case
    // is fully subsumed here.
    let mut stack_entries: [HeaderEntry<'_>; STACK_CAP] = [("", None); STACK_CAP];
    let mut heap_entries: Vec<HeaderEntry<'_>> = Vec::new();
    let entries = collect_sorted_header_entries(headers, &mut stack_entries, &mut heap_entries);

    sink.put(b"{");
    // Peel the first iteration so the per-iteration `if idx > 0` branch is
    // paid ZERO times instead of once per key.  Byte-identical to the prior
    // `enumerate()`-with-branch shape (locked by
    // `hand_serialize_matches_serde_serialize` and
    // `hand_serialize_matches_serde_for_tiny_header_maps` in `wire/tests.rs`,
    // and end-to-end by `tests/wire_contract.rs`).
    let mut it = entries.iter();
    if let Some(&(first, first_value)) = it.next() {
        write_header_entry(sink, headers, first, first_value);
        for &(name, value) in it {
            sink.put(b",");
            write_header_entry(sink, headers, name, value);
        }
    }
    sink.put(b"}");
}

/// One entry of the sorted response-header array: the header name plus, when
/// the map has no repeated names, the single borrowed value that
/// [`write_headers`] captured in the same pass (`None` means "repeated-name
/// map — go look the values up").
type HeaderEntry<'a> = (&'a str, Option<&'a http::HeaderValue>);

/// Collects and sorts header names into `stack` when they fit and into `heap`
/// otherwise, returning the sorted slice.
///
/// Both buffers are parameters so the caller receives ONE slice instead of two
/// shapes it has to join: `heap` stays an unallocated empty `Vec` on the stack
/// path, keeping the common response allocation-free (locked by
/// `tests/alloc_budget.rs`).
#[inline]
fn collect_sorted_header_entries<'a, 'h>(
    headers: &'h http::HeaderMap,
    stack: &'a mut [HeaderEntry<'h>; STACK_CAP],
    heap: &'a mut Vec<HeaderEntry<'h>>,
) -> &'a mut [HeaderEntry<'h>] {
    let key_count = headers.keys_len();
    let all_single = headers.len() == key_count;
    let entries: &'a mut [HeaderEntry<'h>] = if key_count <= STACK_CAP {
        if all_single {
            for (slot, (name, value)) in stack.iter_mut().zip(headers.iter()) {
                *slot = (name.as_str(), Some(value));
            }
        } else {
            for (slot, name) in stack.iter_mut().zip(headers.keys()) {
                *slot = (name.as_str(), None);
            }
        }
        &mut stack[..key_count]
    } else {
        heap.reserve_exact(key_count);
        if all_single {
            heap.extend(
                headers
                    .iter()
                    .map(|(name, value)| (name.as_str(), Some(value))),
            );
        } else {
            heap.extend(headers.keys().map(|name| (name.as_str(), None)));
        }
        heap.as_mut_slice()
    };
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    entries
}

/// Emit one `"name":<value>` pair.  `Some(v)` writes the scalar string
/// straight from the borrowed value (zero hash lookups); `None` falls through
/// to the unchanged [`write_header_value`] `get_all` array rendering used for
/// repeated names.  Byte-identical in both arms.
fn write_header_entry<S: JsonSink>(
    sink: &mut S,
    headers: &http::HeaderMap,
    name: &str,
    value: Option<&http::HeaderValue>,
) {
    write_header_name_json_string(sink, name);
    sink.put(b":");
    match value {
        Some(v) => write_header_value_string(sink, v),
        None => write_header_value(sink, headers, name),
    }
}

/// Append an HTTP header **name** as a quoted JSON string WITHOUT the
/// escape-table scan.  An `http::HeaderName` is a validated HTTP field-name
/// token (RFC 9110 §5.6.2 — only `!#$%&'*+-.^_`|~`, digits, and ASCII letters,
/// lowercase here), so it can contain NONE of the `"`, `\`, or C0-control bytes
/// `write_json_string` rewrites.  Byte-identical to `write_json_string(sink,
/// name)` for any valid header name, but skips the per-byte escape lookup.
fn write_header_name_json_string<S: JsonSink>(sink: &mut S, name: &str) {
    sink.put(b"\"");
    sink.put(name.as_bytes());
    sink.put(b"\"");
}

/// Write the JSON value for header `name`: a scalar string for a single value,
/// or a JSON array (insertion order) for a repeated name (e.g. `set-cookie`).
/// Reuses the already-advanced `get_all` iterator for the multi-value case
/// (first, second, then the rest) — byte-identical, no second hash lookup.
fn write_header_value<S: JsonSink>(sink: &mut S, headers: &http::HeaderMap, name: &str) {
    let mut values = headers.get_all(name).iter();
    // `write_header_value` is only invoked for names taken from `headers.keys()`,
    // so `get_all(name)` is always non-empty.  On the impossible `None` we emit an
    // empty-string value rather than panicking: this runs on the response hot path
    // of an FFI bridge, where an assert would take the host process down over a
    // header that is merely missing.
    let Some(first) = values.next() else {
        write_json_string(sink, "");
        return;
    };
    match values.next() {
        // Single value: emit the scalar string.
        None => write_header_value_string(sink, first),
        // Multiple values: emit a JSON array.
        Some(second) => write_header_value_array(sink, first, second, values),
    }
}

/// The repeated-name case of [`write_header_value`]: `[first,second,rest...]`.
fn write_header_value_array<'a, S: JsonSink>(
    sink: &mut S,
    first: &http::HeaderValue,
    second: &http::HeaderValue,
    rest: impl Iterator<Item = &'a http::HeaderValue>,
) {
    sink.put(b"[");
    write_header_value_string(sink, first);
    sink.put(b",");
    write_header_value_string(sink, second);
    for value in rest {
        sink.put(b",");
        write_header_value_string(sink, value);
    }
    sink.put(b"]");
}

/// Serialize one `validation_errors` entry — fields in struct order
/// (`path`, then `code`/`message` when present), matching the
/// `#[serde(skip_serializing_if = "Option::is_none")]` derive.
fn write_validation_item<S: JsonSink>(sink: &mut S, item: &ValidationErrorItem<'_>) {
    sink.put(b"{\"path\":");
    write_json_string(sink, &item.path);
    if let Some(code) = &item.code {
        sink.put(b",\"code\":");
        write_json_string(sink, code);
    }
    if let Some(message) = &item.message {
        sink.put(b",\"message\":");
        write_json_string(sink, message);
    }
    sink.put(b"}");
}

/// Serialize the full response wire header into `sink` (no length
/// prefix) — the byte-for-byte replacement for
/// `serde_json::to_writer(WireResponseHeader { .. })`.  Field order is
/// locked: `v`, `status`, `headers`, `metadata`, optional
/// `validation_errors`.
pub(super) fn write_response_header<S: JsonSink>(
    sink: &mut S,
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
    validation_errors: Option<&[ValidationErrorItem<'_>]>,
) {
    // `WIRE_VERSION` is a single-digit constant; write its ASCII digit
    // directly in the scaffolding literal to avoid the per-response
    // `write_u64` digit-extraction loop and one `JsonSink::put` indirection
    // every wire response (buffered / direct-write / streaming) used to pay.
    // Byte-identical output — locked by `hand_serialize_matches_serde_serialize`
    // in `wire/tests.rs` and the end-to-end `tests/wire_contract.rs`.
    // Mirrors the Java request-side encoder in `VesperaWireCodec.java::fillHeaderJson`
    // which already inlines `'0' + WIRE_VERSION` at the encode hot path.
    // The const assertion is the safety pin: bumping `WIRE_VERSION` past 1
    // fails to compile here with a clear pointer to the inlined literal that
    // needs updating in lockstep — same compile-time discipline the
    // wire-contract test uses to lock the envelope shape.
    const _: () = assert!(WIRE_VERSION == 1);
    sink.put(b"{\"v\":1,\"status\":");
    write_status_code(sink, status);
    sink.put(b",\"headers\":");
    write_headers(sink, headers);
    // COUPLING: this hand-written `metadata` object mirrors
    // `ResponseMetadata`'s serde shape field-for-field.  Adding a
    // serialized field to `ResponseMetadata` (envelope.rs) without
    // updating this line breaks the byte-identity guard
    // `hand_serialize_matches_serde_serialize` (wire/tests.rs) — that test
    // is the drift tripwire, so keep the two in lockstep.
    //
    // Fast path: every production response producer constructs
    // `ResponseMetadata::current()`, whose `version` equals
    // `VESPERA_VERSION`.  Detect it by content and emit the pre-baked
    // segment in one `sink.put`; any other version (manually-constructed
    // metadata in tests / custom callers) takes the general path.  Either
    // way the bytes are identical (SemVer never trips the `ESCAPE` table),
    // so the branch is purely an optimisation: it cannot change the wire
    // format.  Byte-identity for the fast path is locked by
    // `hand_serialize_matches_serde_serialize` in `wire/tests.rs` (which
    // writes `ResponseMetadata::current()` through both hand and serde and
    // asserts byte equality).
    if metadata.version == VESPERA_VERSION {
        write_current_metadata(sink);
    } else {
        sink.put(b",\"metadata\":{\"version\":");
        write_json_string(sink, &metadata.version);
        sink.put(b"}");
    }
    if let Some(items) = validation_errors {
        sink.put(b",\"validation_errors\":[");
        // Same first-iteration peel as `write_headers` above — the per-item
        // `if idx > 0` branch is elided on the (cold 422) items array, keeping
        // the shape identical across both list emitters in this module.
        // Byte-identical output — locked by `hand_serialize_matches_serde_serialize`
        // in `wire/tests.rs` (which exercises the `validation_errors` hoist)
        // and end-to-end by `tests/wire_contract.rs`.
        let mut it = items.iter();
        if let Some(first) = it.next() {
            write_validation_item(sink, first);
            for item in it {
                sink.put(b",");
                write_validation_item(sink, item);
            }
        }
        sink.put(b"]");
    }
    sink.put(b"}");
}

/// Emits the pre-baked current-version metadata segment byte-for-byte.
#[inline]
fn write_current_metadata<S: JsonSink>(sink: &mut S) {
    sink.put(METADATA_SEGMENT_CURRENT);
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    // The assert is a `debug_assert!`: a `--release` test build never fires it.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "HTTP status must be 100..=999")]
    fn status_writer_debug_asserts_invalid_status() {
        write_status_code(&mut Vec::new(), 99);
    }

    #[test]
    fn absent_header_name_emits_an_empty_string_instead_of_panicking() {
        let mut bytes = Vec::new();
        write_header_value(&mut bytes, &http::HeaderMap::new(), "x-absent");
        assert_eq!(bytes, br#""""#);
    }

    #[test]
    fn header_maps_larger_than_the_stack_buffer_serialize_sorted_from_the_heap() {
        let mut headers = http::HeaderMap::new();
        for i in 0..=STACK_CAP {
            let name = format!("x-h{i:03}");
            headers.append(
                http::HeaderName::from_bytes(name.as_bytes()).expect("valid header name"),
                http::HeaderValue::from_str(&i.to_string()).expect("valid header value"),
            );
        }
        // A repeated name forces the `all_single == false` heap branch, whose
        // values are re-read through `get_all` rather than captured in the pass
        // that collects the names.
        headers.append(
            http::HeaderName::from_static("x-h000"),
            http::HeaderValue::from_static("dup"),
        );

        let mut bytes = Vec::new();
        write_headers(&mut bytes, &headers);
        let text = std::str::from_utf8(&bytes).expect("header JSON is UTF-8");
        let parsed: serde_json::Value = serde_json::from_str(text).expect("valid JSON object");

        assert_eq!(parsed["x-h000"], serde_json::json!(["0", "dup"]));
        assert_eq!(parsed["x-h032"], serde_json::json!("32"));
        assert!(
            text.find(r#""x-h000""#) < text.find(r#""x-h001""#),
            "heap entries must stay sorted by name: {text}"
        );
    }

    #[test]
    fn current_borrowed_version_uses_byte_identical_fast_path() {
        let metadata = ResponseMetadata {
            version: Cow::Borrowed(VESPERA_VERSION),
        };
        let mut bytes = Vec::new();
        write_response_header(&mut bytes, 200, &http::HeaderMap::new(), &metadata, None);
        let text = std::str::from_utf8(&bytes).expect("response header is UTF-8 JSON");
        assert_eq!(
            text,
            format!(
                r#"{{"v":1,"status":200,"headers":{{}},"metadata":{{"version":"{VESPERA_VERSION}"}}}}"#
            )
        );
    }

    #[test]
    fn present_empty_validation_errors_serializes_as_an_empty_array() {
        let mut bytes = Vec::new();
        write_response_header(
            &mut bytes,
            422,
            &http::HeaderMap::new(),
            &ResponseMetadata::current(),
            Some(&[]),
        );

        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            format!(
                r#"{{"v":1,"status":422,"headers":{{}},"metadata":{{"version":"{VESPERA_VERSION}"}},"validation_errors":[]}}"#
            )
        );
    }
}
