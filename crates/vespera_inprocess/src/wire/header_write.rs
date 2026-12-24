//! Hand-rolled serializer for the **fixed-schema response wire header**
//! — the byte-for-byte replacement for the `serde_json::to_writer` path
//! that used to render `bench_serde::WireResponseHeader`.
//!
//! Output is **byte-identical** to `serde_json`'s compact serialization
//! (locked by `tests/wire_contract.rs`, the round-trip tests in
//! `wire/tests.rs` and the seeded differential test `wire/tests_oracle.rs`):
//!
//! ```text
//! {"v":1,"status":<u16>,"headers":<sorted map>,
//!  "metadata":{"version":"<v>"}[,"validation_errors":[...]]}
//! ```
//!
//! (`validation_errors` is spliced in before the last brace by
//! [`super::hoist`].)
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

use super::scan::{is_stop, run_end};
use super::{STACK_CAP, WIRE_VERSION};

/// Byte sink abstraction so one serializer serves both the growable
/// `Vec<u8>` path ([`super::write_wire_header_into`]) and the fixed
/// `&mut [u8]` direct-write path ([`super::write_wire_header_into_slice`]).
pub(super) trait JsonSink {
    fn put(&mut self, data: &[u8]);
}

impl JsonSink for Vec<u8> {
    #[inline]
    fn put(&mut self, data: &[u8]) {
        self.extend_from_slice(data);
    }
}

/// Fixed-slice sink: writes the pieces that fit into `buf` and *counts*
/// the rest, so the caller can report the exact size needed on overflow
/// without allocating or panicking.  `pos` is the running total of bytes
/// the serializer asked to write (it may exceed `buf.len()`, which makes the
/// contents of `buf` unspecified) — the direct-write `Overflow` contract.
pub(super) struct SliceSink<'a> {
    buf: &'a mut [u8],
    pub(super) pos: usize,
}

impl<'a> SliceSink<'a> {
    pub(super) const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl JsonSink for SliceSink<'_> {
    #[inline]
    fn put(&mut self, data: &[u8]) {
        let end = self.pos + data.len();
        if let Some(dst) = self.buf.get_mut(self.pos..end) {
            dst.copy_from_slice(data);
        }
        self.pos = end;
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

/// Lowercase hex digits of a `\u00XX` escape.
const HEX: &[u8; 16] = b"0123456789abcdef";

/// Engine version — the string `ResponseMetadata::current()` stores in its
/// `version` field.  Compared **by content** (a length check plus a
/// ~5-byte `memcmp`) by the production fast path below.  Identity
/// (`ptr::eq`) must not be used instead: a `const` has no stable address, so
/// whether two uses share one allocation depends on codegen-unit partitioning
/// and silently flips with unrelated edits or a toolchain change.
const VESPERA_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Everything after the headers of a response whose metadata is
/// `ResponseMetadata::current()` (every production response): the end of
/// the `headers` object, the metadata and the closing brace.  Byte-identical
/// to what the general path in [`write_response_header`] produces, as SemVer
/// (`[0-9a-zA-Z.+-]`) never needs an escape.
const TAIL_CURRENT: &[u8] = concat!(
    "},\"metadata\":{\"version\":\"",
    env!("CARGO_PKG_VERSION"),
    "\"}}"
)
.as_bytes();

/// Append a header **value** as the text of a JSON string (no quotes) under
/// the wire's Latin-1 contract (see [`crate::header_latin1`]): every value byte
/// becomes the `char` with the same code point, so a byte `>= 0x80` is
/// emitted as its two-byte UTF-8 encoding (`U+0080..=U+00FF`).  Visible-ASCII
/// values are copied as they are.
#[inline]
fn write_header_value<S: JsonSink>(sink: &mut S, value: &http::HeaderValue) {
    write_text::<S, true>(sink, value.as_bytes());
}

/// Append the text of a JSON string (no quotes): plain runs in bulk, every
/// other byte rewritten.  `LATIN1 = false`: `bytes` is UTF-8 and a byte
/// `>= 0x80` is plain; `LATIN1 = true`: it is one Latin-1 `char`, re-encoded
/// as two UTF-8 bytes.
pub(super) fn write_text<S: JsonSink, const LATIN1: bool>(sink: &mut S, bytes: &[u8]) {
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if is_stop::<LATIN1>(byte) {
            write_special(sink, byte);
            at += 1;
        } else {
            let end = run_end::<LATIN1>(bytes, at);
            sink.put(bytes.get(at..end).unwrap_or_default());
            at = end;
        }
    }
}

/// Append the JSON rendering of a byte that does not stand for itself: a
/// Latin-1 `char` past ASCII, or an escape of the set `serde_json` emits.
fn write_special<S: JsonSink>(sink: &mut S, byte: u8) {
    let short = match byte {
        0x80.. => return sink.put(&[0xC0 | (byte >> 6), 0x80 | (byte & 0x3F)]),
        b'"' | b'\\' => byte,
        0x08 => b'b',
        b'\t' => b't',
        b'\n' => b'n',
        0x0C => b'f',
        b'\r' => b'r',
        // A C0 control with no short form.
        _ => {
            let [hi, lo] = [byte >> 4, byte & 0xF].map(|nibble| HEX[usize::from(nibble & 0xF)]);
            return sink.put(&[b'\\', b'u', b'0', b'0', hi, lo]);
        }
    };
    sink.put(&[b'\\', short]);
}

/// Bytes the JSON text of a header value takes beyond the value's own length:
/// one for every byte [`write_special`] renders as two.
pub(super) fn header_value_extra(value: &[u8]) -> usize {
    let first = run_end::<true>(value, 0);
    let rest = value.get(first..).unwrap_or_default();
    rest.iter().filter(|&&byte| is_stop::<true>(byte)).count()
}

/// Where the status digits stand in every response header.
pub(super) const STATUS_AT: usize = "{\"v\":1,\"status\":".len();

/// The three ASCII digits of an HTTP status.  `http::StatusCode` enforces the
/// `100..=999` range (`axum::response::Response::status()` returns it) and
/// [`super::error_wire`] maps every other status to `500`.
pub(super) fn status_digits(status: u16) -> [u8; 3] {
    debug_assert!(
        (100..=999).contains(&status),
        "HTTP status must be 100..=999"
    );
    // Each digit is bounded to 0..=9, so the `u8` conversion never truncates;
    // `u8::try_from` is the pedantic-clippy-clean form of the cast.
    [status / 100, (status / 10) % 10, status % 10]
        .map(|digit| b'0' + u8::try_from(digit).unwrap_or(0))
}

/// One response header: its name and one of its values.  A repeated name has
/// an entry per value.
#[derive(Clone, Copy)]
struct HeaderEntry<'a> {
    /// The first eight bytes of the name, zero-padded and big-endian: it orders
    /// like the name, and most names differ in it.
    prefix: u64,
    name: &'a str,
    value: Option<&'a http::HeaderValue>,
}

impl<'a> HeaderEntry<'a> {
    const EMPTY: Self = Self {
        prefix: 0,
        name: "",
        value: None,
    };

    #[inline]
    fn new((name, value): (&'a http::HeaderName, &'a http::HeaderValue)) -> Self {
        let name = name.as_str();
        let prefix = name.as_bytes().first_chunk().copied().unwrap_or_else(|| {
            let mut padded = [0; 8];
            for (slot, byte) in padded.iter_mut().zip(name.bytes()) {
                *slot = byte;
            }
            padded
        });
        Self {
            prefix: u64::from_be_bytes(prefix),
            name,
            value: Some(value),
        }
    }
}

/// Entries that sort in a small buffer: most responses have two or three
/// headers, and preparing [`STACK_CAP`] entries takes longer than writing them.
const SMALL_CAP: usize = 4;

/// Serialize an [`http::HeaderMap`] as the members of the wire's sorted
/// name -> value JSON map (without its braces) — byte-compatible with
/// `bench_serde::WireHeaders`:
/// - names sort in byte order (`HeaderName`s are lowercase ASCII);
/// - single-valued headers render as a JSON string, repeated names as a
///   JSON array in insertion order;
/// - values render through the Latin-1 contract ([`write_header_value`]).
fn write_headers<S: JsonSink>(sink: &mut S, headers: &http::HeaderMap) {
    // Up to `STACK_CAP` entries sort in a stack buffer, larger sets in a `Vec`.
    match headers.len() {
        0 => {}
        1..=SMALL_CAP => write_sorted(sink, headers, &mut [HeaderEntry::EMPTY; SMALL_CAP]),
        len if len <= STACK_CAP => {
            write_sorted(sink, headers, &mut [HeaderEntry::EMPTY; STACK_CAP]);
        }
        len => write_sorted(sink, headers, &mut vec![HeaderEntry::EMPTY; len]),
    }
}

/// The headers sorted by name, in `buffer`, which holds an entry per header at
/// least.
///
/// `HeaderMap` iterates every `(name, value)` once and keeps the values of a
/// repeated name next to each other, in insertion order.  Collecting them all
/// in that one pass and sorting stably by name needs no lookup by name (a hash
/// and a table probe per header).  Not generic over the sink: the sort is more
/// code than all the rest of the writer, and is compiled once this way.
fn sort_entries<'a, 'h>(
    headers: &'h http::HeaderMap,
    buffer: &'a mut [HeaderEntry<'h>],
) -> &'a [HeaderEntry<'h>] {
    let mut len = 0;
    for (slot, header) in buffer.iter_mut().zip(headers) {
        *slot = HeaderEntry::new(header);
        len += 1;
    }
    let entries = buffer.get_mut(..len).unwrap_or_default();
    entries.sort_by_key(|entry| (entry.prefix, entry.name));
    entries
}

/// [`write_headers`] with the buffer of [`sort_entries`].
fn write_sorted<'h, S: JsonSink>(
    sink: &mut S,
    headers: &'h http::HeaderMap,
    buffer: &mut [HeaderEntry<'h>],
) {
    let repeats_names = headers.len() != headers.keys_len();
    let mut rest = sort_entries(headers, buffer);
    // The quote before the first name; the pieces between two headers bring
    // the quote of the next one.
    sink.put(b"\"");
    // Whether the value belongs to an array that is already open.
    let mut in_array = false;
    while let Some((entry, others)) = rest.split_first() {
        let next = others.first();
        let repeats = repeats_names && next.is_some_and(|next| next.name == entry.name);
        if !in_array {
            // A `HeaderName` is a validated field-name token (RFC 9110 §5.6.2),
            // so it can hold none of the bytes a JSON string has to escape.
            sink.put(entry.name.as_bytes());
            if repeats {
                sink.put(b"\":[\"");
            } else {
                sink.put(b"\":\"");
            }
        }
        // Every collected entry has a value.  Written in one place only, so
        // that writing it is no call.
        if let Some(value) = entry.value {
            write_header_value(sink, value);
        }
        if in_array && !repeats {
            if next.is_some() {
                sink.put(b"\"],\"");
            } else {
                sink.put(b"\"]");
            }
        } else if next.is_some() {
            sink.put(b"\",\"");
        } else {
            sink.put(b"\"");
        }
        in_array = repeats;
        rest = others;
    }
}

/// Serialize the response wire header into `sink` (no length prefix) — the
/// byte-for-byte replacement for `serde_json::to_writer(WireResponseHeader
/// { .. })`.  Field order is locked: `v`, `status`, `headers`, `metadata`;
/// the optional `validation_errors` are spliced in afterwards by
/// [`super::write_wire_header_into`].
pub(super) fn write_response_header<S: JsonSink>(
    sink: &mut S,
    status: u16,
    headers: &http::HeaderMap,
    metadata: &ResponseMetadata,
) {
    // `WIRE_VERSION` is a single-digit constant inlined in the literal; the
    // assertion fails to compile when it is bumped without it.
    const _: () = assert!(WIRE_VERSION == 1);
    let mut head = *b"{\"v\":1,\"status\":000,\"headers\":{";
    head[STATUS_AT..STATUS_AT + 3].copy_from_slice(&status_digits(status));
    sink.put(&head);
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
    // `VESPERA_VERSION`; any other version (manually-constructed metadata in
    // tests / custom callers) takes the general path to the same bytes.
    if metadata.version == VESPERA_VERSION {
        sink.put(TAIL_CURRENT);
    } else {
        sink.put(b"},\"metadata\":{\"version\":\"");
        write_text::<S, false>(sink, metadata.version.as_bytes());
        sink.put(b"\"}}");
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    // The assert is a `debug_assert!`: a `--release` test build never fires it.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "HTTP status must be 100..=999")]
    fn status_digits_debug_asserts_invalid_status() {
        _ = status_digits(99);
    }

    #[test]
    fn status_digits_cover_every_http_status() {
        for status in 100..=999 {
            assert_eq!(status_digits(status), status.to_string().as_bytes());
        }
    }

    /// Every byte a `HeaderValue` can hold, and every control character a
    /// UTF-8 string can, against `serde_json`.
    #[test]
    fn text_escapes_match_serde_for_every_byte() {
        for byte in 0..=u8::MAX {
            let latin1 = String::from(char::from(byte));
            let expected = serde_json::to_string(&latin1).unwrap();
            let mut text = vec![b'"'];
            write_text::<_, true>(&mut text, &[byte]);
            text.push(b'"');
            assert_eq!(text, expected.as_bytes(), "latin-1 byte {byte:#x}");
            assert_eq!(
                header_value_extra(&[byte]),
                usize::from(byte >= 0x80 || matches!(byte, b'"' | b'\\' | 0..=0x1F)),
                "extra of byte {byte:#x}"
            );
        }
        let all: String = ('\0'..='\u{ff}').chain("한글 \u{1F600}".chars()).collect();
        let mut text = vec![b'"'];
        write_text::<_, false>(&mut text, all.as_bytes());
        text.push(b'"');
        assert_eq!(text, serde_json::to_string(&all).unwrap().as_bytes());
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
        // A repeated name: its values stay next to each other and in order.
        headers.append(
            http::HeaderName::from_static("x-h000"),
            http::HeaderValue::from_static("dup"),
        );

        let mut bytes = b"{".to_vec();
        write_headers(&mut bytes, &headers);
        bytes.push(b'}');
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
        write_response_header(&mut bytes, 200, &http::HeaderMap::new(), &metadata);
        let text = std::str::from_utf8(&bytes).expect("response header is UTF-8 JSON");
        assert_eq!(
            text,
            format!(
                r#"{{"v":1,"status":200,"headers":{{}},"metadata":{{"version":"{VESPERA_VERSION}"}}}}"#
            )
        );
    }

    /// A slice too small for the header writes nothing past its end and still
    /// counts every byte.
    #[test]
    fn slice_sink_counts_what_does_not_fit() {
        let mut buf = [0u8; 4];
        let mut sink = SliceSink::new(&mut buf);
        sink.put(b"abc");
        sink.put(b"de");
        sink.put(b"f");
        assert_eq!(sink.pos, 6);
        assert_eq!(&buf[..3], b"abc");
    }
}
