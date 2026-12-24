//! Hand-rolled deserializer for the **fixed-schema request wire header**
//! — the byte-for-byte replacement for the `serde_json::from_slice`
//! path that used to drive `WireRequestHeader`'s derive.
//!
//! Behaviour matches `serde_json` + a serde derive of the same shape
//! (`bench_serde::SerdeRequestHeader`), locked by the round-trip tests in
//! `wire/tests.rs`, the seeded differential test `wire/tests_oracle.rs` and
//! the fuzz harness in `tests/wire_robustness.rs`:
//!
//! * accepts the object in **any key order** and **ignores unknown
//!   keys** (forward-compat);
//! * every string **borrows** straight from the input when it carries no
//!   escapes, and falls back to an owned decode for `\" \\ \/ \b \f \n \r \t
//!   \uXXXX` — including UTF-16 surrogate pairs;
//! * `v` defaults to `0`, `query` to empty, `headers` to empty, `principal`
//!   (parsed by `principal`) / `app` /
//!   `remote_addr` / `scheme` to `None`; `method`/`path` are required;
//! * duplicate known keys, lone/invalid surrogates, bad escapes,
//!   unescaped control characters, invalid UTF-8, and trailing content
//!   are **parse errors** (never a panic).
//!
//! One deliberate difference: inside the value of an **unknown** key,
//! `serde_json`'s `IgnoredAny` skip does not validate UTF-8 or `\u`
//! surrogate pairing, while this parser does — so e.g.
//! `{..,"x":"\udc00"}` is rejected here but accepted by the serde twin.
//! The hand parser is therefore never *more* permissive than serde; the
//! `wire_header_parse` fuzz target pins exactly that relation.
//!
//! The 422 hoist ([`super::hoist`]) reads its body with the same [`Parser`].

use std::borrow::Cow;

use super::header_pairs::Span;
use super::scan::{after_run, run_end};
use super::{HeaderPairs, WireRequestHeader};

/// Parser for the optional `principal` object (split out to keep this file
/// under the size cap; it extends [`Parser`] with `impl` blocks).
mod principal;
pub use principal::MAX_PRINCIPAL_ENTRIES;

/// Container-nesting levels tracked **inline** (zero-allocation) while
/// skipping the value of an unknown (forward-compat) header field, before
/// the rare deep-nesting spill to a heap `Vec`.  128 covers every realistic
/// forward-compat value; the unknown-value skip is *iterative* (see
/// [`Parser::skip_value`]) so deeper nesting is still accepted exactly as
/// `serde_json`'s iterative `ignore_value` does — never via native
/// recursion, so hostile depth can never overflow the stack and crash the
/// host JVM across the JNI boundary (a stack overflow is NOT catchable by
/// the `catch_unwind` guards at the JNI entry points).
const INLINE_SKIP_DEPTH: usize = 128;

// Lock the inline-bitset sizing invariant at compile time: the `ContainerStack`
// inline path stores one bit per depth level in `[u64; INLINE_SKIP_DEPTH / 64]`,
// so a value that is not a multiple of 64 would silently round the bitset
// capacity down and leave the topmost depth levels un-addressable — same
// discipline as the `WIRE_VERSION == 1` pin in `header_write.rs`.
const _: () = assert!(
    INLINE_SKIP_DEPTH.is_multiple_of(64),
    "INLINE_SKIP_DEPTH must be a multiple of 64 to size the u64 inline bitset without silent truncation"
);

/// Hard cap on the number of request headers accepted in one wire header.
///
/// `http::HeaderMap` panics once it holds more than 32 768 entries
/// (`MAX_SIZE`), so an unbounded `headers` object was a remote panic (and
/// an unbounded `Vec` growth) on every wire entry point.  1024 is an order
/// of magnitude above any real client — Tomcat's own default
/// `maxHeaderCount` is 100 — while staying far below the `HeaderMap`
/// ceiling.  Exceeding it is reported as `TOO_MANY_HEADERS_MSG`, which
/// the dispatch prelude maps to a `431 Request Header Fields Too Large`
/// wire response.
///
/// The bench-only `serde_json` twin enforces the same cap
/// (`bench_serde::de_cow_pairs`), so the criterion A/B arms reject the same
/// inputs; the hand-vs-serde property tests stay below it.
pub const MAX_REQUEST_HEADERS: usize = 1024;

/// Parse error reported when a wire header carries more than
/// [`MAX_REQUEST_HEADERS`] headers (mapped to a `431` wire response).
pub const TOO_MANY_HEADERS_MSG: &str = "too many request headers (more than 1024)";
const _: () = assert!(
    MAX_REQUEST_HEADERS == 1024,
    "keep TOO_MANY_HEADERS_MSG in sync"
);

/// Error message returned when the wire header `v` field is numerically
/// out of range for `u8`.
const V_OUT_OF_RANGE_MSG: &str = "`v` out of range for u8";

/// Errors of a string the input ends inside: in its text, after a backslash
/// and among the hex digits of an escape.
const UNTERMINATED_MSG: &str = "unterminated string";
const DANGLING_ESCAPE_MSG: &str = "dangling escape";
const TRUNCATED_ESCAPE_MSG: &str = "truncated unicode escape";

/// Errors of an escape with a character it cannot have.
const INVALID_ESCAPE_MSG: &str = "invalid escape";
const INVALID_HEX_MSG: &str = "invalid hex digit in unicode escape";

/// Error of anything but whitespace after the header object.
const TRAILING_MSG: &str = "trailing characters after wire header object";

/// Why a document is rejected.  Every reason is a fixed text, so a failing
/// parse allocates nothing and a `Result` needs no drop glue.
pub(super) type Rejected = &'static str;

/// Parse the request wire header into `out` (a fresh
/// [`WireRequestHeader::default`]), borrowing every plain string straight
/// from `input`.  Filling the caller's slot in place keeps the header (its
/// inline header slots) from being copied through every return.  Returns a
/// bare error message (`out` is then partly filled and must be discarded);
/// the caller ([`super::parse_wire_header_into`]) adds the `wire header JSON
/// parse error:` prefix to match the previous `serde_json` shape.
pub(super) fn parse_into<'a>(
    input: &'a [u8],
    out: &mut WireRequestHeader<'a>,
) -> Result<(), Rejected> {
    // One UTF-8 check of the whole header, so that every string of it is a
    // slice of checked text instead of a check of its own.
    match std::str::from_utf8(input) {
        Ok(text) => parse_text(text, out),
        Err(error) => Err(invalid_utf8_reason(input, error.valid_up_to())),
    }
}

/// [`parse_into`] for text already known to be UTF-8.
fn parse_text<'a>(text: &'a str, out: &mut WireRequestHeader<'a>) -> Result<(), Rejected> {
    Parser::new(text).parse_header(out)
}

/// The reason a header that stops being UTF-8 at `valid_up_to` is rejected:
/// what is wrong with the text before that byte when something is, else the
/// byte itself (where only the checked text ends, the input does not).
#[cold]
fn invalid_utf8_reason(input: &[u8], valid_up_to: usize) -> Rejected {
    let text = input
        .get(..valid_up_to)
        .and_then(|valid| std::str::from_utf8(valid).ok())
        .unwrap_or_default();
    match parse_text(text, &mut WireRequestHeader::default()) {
        Err(UNTERMINATED_MSG) => "invalid UTF-8 in string",
        Err(DANGLING_ESCAPE_MSG) => INVALID_ESCAPE_MSG,
        Err(TRUNCATED_ESCAPE_MSG) => INVALID_HEX_MSG,
        Err(reason) => reason,
        Ok(()) => TRAILING_MSG,
    }
}

/// How hosts start the header, up to the next key.
const USUAL_START: &str = "{\"v\":1,\"";
const _: () = assert!(super::WIRE_VERSION == 1, "keep USUAL_START in sync");

/// The name of a known field, prepared for one comparison with what comes next:
/// the first eight bytes of `name":` (or as many as there are) as the low bytes
/// of a word.
pub(super) struct Key {
    name: &'static str,
    word: u64,
    mask: u64,
    /// What follows those bytes.
    rest: &'static [u8],
}

impl Key {
    /// `text` is `name":`.
    const fn new(name: &'static str, text: &'static str) -> Self {
        let text = text.as_bytes();
        let (mut word, mut mask, mut at) = (0, 0, 0);
        while at < 8 && at < text.len() {
            word |= (text[at] as u64) << (8 * at);
            mask |= 0xFF << (8 * at);
            at += 1;
        }
        Self {
            name,
            word,
            mask,
            rest: text.split_at(at).1,
        }
    }
}

/// The known fields of an object, those first that hosts send most: the loop
/// over a constant table compiles to one comparison per field.
macro_rules! keys {
    ($($name:literal => $field:expr),+ $(,)?) => {
        [$((Key::new($name, concat!($name, "\":")), $field)),+]
    };
}
use keys;

/// A known field of the wire header.
#[derive(Clone, Copy)]
enum Field {
    V,
    Method,
    Path,
    Query,
    Headers,
    App,
    RemoteAddr,
    Scheme,
    Principal,
}

const FIELDS: [(Key, Field); 9] = keys! {
    "method" => Field::Method,
    "path" => Field::Path,
    "headers" => Field::Headers,
    "remote_addr" => Field::RemoteAddr,
    "scheme" => Field::Scheme,
    "principal" => Field::Principal,
    "query" => Field::Query,
    "app" => Field::App,
    "v" => Field::V,
};

impl Field {
    /// The bit that marks the field as read.
    #[inline]
    const fn bit(self) -> u16 {
        1 << self as u16
    }

    /// Why a second value of the field is rejected (as serde does, even when
    /// the first one was `null`).
    #[cold]
    const fn duplicate(self) -> Rejected {
        match self {
            Self::V => "duplicate field `v`",
            Self::Method => "duplicate field `method`",
            Self::Path => "duplicate field `path`",
            Self::Query => "duplicate field `query`",
            Self::Headers => "duplicate field `headers`",
            Self::App => "duplicate field `app`",
            Self::RemoteAddr => "duplicate field `remote_addr`",
            Self::Scheme => "duplicate field `scheme`",
            Self::Principal => "duplicate field `principal`",
        }
    }
}

/// JSON reader over checked text.  `pos` only ever stops on an ASCII byte, at
/// the end, or inside a string it is about to reject, so a string's range is
/// always a valid slice of `text`.
#[derive(Clone, Copy)]
pub(super) struct Parser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    pub(super) const fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    /// Parse the whole header.
    ///
    /// Like every function that reads a container, it works on a copy of the
    /// parser and lends it only to functions that are inlined, the others get a
    /// copy of their own ([`Self::apart`]): the position stays in a register.
    fn parse_header(mut self, out: &mut WireRequestHeader<'a>) -> Result<(), Rejected> {
        let mut seen = 0;
        let mut empty = false;
        if self.text.starts_with(USUAL_START) {
            out.v = super::WIRE_VERSION;
            seen = Field::V.bit();
            self.pos = USUAL_START.len() - 1;
        } else {
            self.expect(b'{', "expected '{'")?;
            // Empty object: method/path missing -> reported below.
            empty = self.eat(b'}');
        }
        if !empty {
            loop {
                if let Some(field) = self.read_key(&FIELDS)? {
                    if seen & field.bit() != 0 {
                        return Err(field.duplicate());
                    }
                    seen |= field.bit();
                    // Every field is written in place, so the header (its
                    // inline header slots included) is never moved out of the
                    // caller's slot.
                    match field {
                        Field::V => out.v = self.read_version()?,
                        Field::Headers => self.pos = self.read_headers(&mut out.headers)?,
                        Field::Principal => (out.principal, self.pos) = self.read_principal()?,
                        Field::App | Field::RemoteAddr | Field::Scheme
                            if self.peek() == Some(b'n') =>
                        {
                            // What it is already.
                            self.apart(|parser| parser.expect_literal("null"))?;
                        }
                        _ => {
                            let text = self.read_text()?;
                            match field {
                                Field::Method => out.method = text,
                                Field::Path => out.path = text,
                                Field::Query => out.query = text,
                                Field::App => out.app = Some(text),
                                Field::RemoteAddr => out.remote_addr = Some(text),
                                _ => out.scheme = Some(text),
                            }
                        }
                    }
                } else {
                    // Unknown (forward-compat) key: iteratively
                    // validate-and-skip its value (no native recursion).
                    self.apart(Self::skip_value)?;
                }
                if self.closes(b'}', "expected ',' or '}' in wire header object")? {
                    break;
                }
            }
        }
        if seen & Field::Method.bit() == 0 {
            return Err("missing field `method`");
        }
        if seen & Field::Path.bit() == 0 {
            return Err("missing field `path`");
        }
        self.finish(TRAILING_MSG)
    }

    /// Run `read` on a copy of the parser and go on where it stopped.
    #[inline]
    fn apart<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, Rejected>,
    ) -> Result<T, Rejected> {
        let mut copy = *self;
        let value = read(&mut copy)?;
        self.pos = copy.pos;
        Ok(value)
    }

    /// Read a key and its `:`, and look it up in `keys`.
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn read_key<F: Copy, const N: usize>(
        &mut self,
        keys: &[(Key, F); N],
    ) -> Result<Option<F>, Rejected> {
        if let Some((field, len)) = self.plain_key(keys) {
            self.pos += len;
            return Ok(Some(field));
        }
        self.apart(|parser| {
            let name = parser.read_string()?;
            parser.expect(b':', "expected ':'")?;
            let known = keys.iter().find(|(key, _)| key.name == name);
            Ok(known.map(|(_, field)| *field))
        })
    }

    /// The field whose name comes next, as hosts write it (no space around it,
    /// no escape in it), and how long it is with its quotes and `:`.
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn plain_key<F: Copy, const N: usize>(self, keys: &[(Key, F); N]) -> Option<(F, usize)> {
        let next = self.text.as_bytes().get(self.pos..)?;
        let (start, rest) = next.split_first_chunk::<9>()?;
        let [b'"', word @ ..] = start else {
            return None;
        };
        let word = u64::from_le_bytes(*word);
        for (key, field) in keys {
            if word & key.mask == key.word && rest.starts_with(key.rest) {
                return Some((*field, key.name.len() + 3));
            }
        }
        None
    }

    /// Parse a JSON object of `string -> string` into the flat list of
    /// `(name, value)` pairs, and return the position behind it.  Repeated names
    /// are preserved (matching the previous `de_cow_pairs` `Vec` behaviour — no
    /// dedup).
    ///
    /// The loop goes from string to string in what is left of the text, and
    /// needs the position only where the header is not written as hosts do:
    /// 3 % of a dispatch with 16 headers.
    fn read_headers(mut self, out: &mut HeaderPairs<'a>) -> Result<usize, Rejected> {
        self.expect(b'{', "expected '{'")?;
        if self.eat(b'}') {
            // Empty object (the common headerless request).
            return Ok(self.pos);
        }
        out.set_source(self.text);
        self.expect(b'"', "expected string")?;
        let mut rest = self.rest();
        loop {
            // Behind the opening quote of a name.
            let (name, after, usual) = self.read_header_string::<b':'>(rest, out)?;
            let value = if usual {
                after
            } else {
                self.pos = self.pos_of(after);
                self.expect(b':', "expected ':'")?;
                self.expect(b'"', "expected string")?;
                self.rest()
            };
            let (value, after, usual) = self.read_header_string::<b','>(value, out)?;
            if out.len() == MAX_REQUEST_HEADERS {
                return Err(TOO_MANY_HEADERS_MSG);
            }
            out.push(name, value);
            rest = if usual {
                after
            } else {
                self.pos = self.pos_of(after);
                if self.closes(b'}', "expected ',' or '}' in headers object")? {
                    return Ok(self.pos);
                }
                self.expect(b'"', "expected string")?;
                self.rest()
            };
        }
    }

    /// Read a string of the `headers` object as a span: its range of the input,
    /// or of the list's buffer when it had to be decoded.  `rest` starts behind
    /// its opening quote.
    ///
    /// Hosts write nothing but `SEPARATOR` between it and the next string: then
    /// what is returned with the span is what follows the opening quote of that
    /// string, and `true`; otherwise what follows the closing quote of this one.
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn read_header_string<const SEPARATOR: u8>(
        mut self,
        rest: &'a [u8],
        out: &mut HeaderPairs<'a>,
    ) -> Result<(Span, &'a [u8], bool), Rejected> {
        let start = self.pos_of(rest);
        let end = after_run::<false>(rest);
        self.pos = self.pos_of(end);
        let span = Span::plain(start, self.pos);
        if let Some(after) = end.strip_prefix(&[b'"', SEPARATOR, b'"']) {
            return Ok((span, after, true));
        }
        self.at_quote_or_escape()?;
        if let [b'"', after @ ..] = end {
            return Ok((span, after, false));
        }
        let (span, end) = self.read_escaped_header_string(start, out)?;
        self.pos = end;
        Ok((span, self.rest(), false))
    }

    /// The string of the `headers` object that starts at `start` and whose
    /// first escape the parser stands on, and the position behind it.
    #[cold]
    #[inline(never)]
    fn read_escaped_header_string(
        mut self,
        start: usize,
        out: &mut HeaderPairs<'a>,
    ) -> Result<(Span, usize), Rejected> {
        let span = out.decode(self.text.len() - start, |buf| {
            self.decode_string(start, buf)
        })?;
        Ok((span, self.pos))
    }

    /// Read a JSON string, returning a borrowed slice when the value has no
    /// escapes and an owned decode otherwise.  Errors on unterminated strings
    /// and unescaped control characters (both of which `serde_json` rejects).
    pub(super) fn read_string(&mut self) -> Result<Cow<'a, str>, Rejected> {
        self.read_text()
    }

    /// [`Self::read_string`] for the functions that read a container.
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn read_text(&mut self) -> Result<Cow<'a, str>, Rejected> {
        let start = self.open_string()?;
        if self.cur() == Some(b'"') {
            let plain = self.slice(start);
            self.pos += 1;
            return Ok(Cow::Borrowed(plain));
        }
        self.apart(|parser| {
            let mut owned = String::with_capacity(parser.raw_len(start));
            parser.decode_string(start, &mut owned)?;
            Ok(Cow::Owned(owned))
        })
    }

    /// Step over the opening quote of a string and its first plain run; the
    /// parser then stands on the closing quote or on a backslash.  Returns
    /// where the string's text starts.
    #[expect(
        clippy::inline_always,
        reason = "called for every string: with this and the functions around it inlined a \
                  header parses in 11-25 % less time (left alone, the compiler makes them calls)"
    )]
    #[inline(always)]
    fn open_string(&mut self) -> Result<usize, Rejected> {
        self.expect(b'"', "expected string")?;
        let start = self.pos;
        self.skip_run()?;
        Ok(start)
    }

    /// Advance over plain string text to the closing quote or a backslash.
    #[expect(clippy::inline_always, reason = "see Parser::open_string")]
    #[inline(always)]
    fn skip_run(&mut self) -> Result<(), Rejected> {
        self.pos = run_end::<false>(self.text.as_bytes(), self.pos);
        self.at_quote_or_escape()
    }

    /// Reject a plain run that ends in anything else.
    #[inline]
    fn at_quote_or_escape(&self) -> Result<(), Rejected> {
        match self.cur() {
            Some(b'"' | b'\\') => Ok(()),
            Some(_) => Err("control character in string"),
            None => Err(UNTERMINATED_MSG),
        }
    }

    /// The text from `start` to the current position.  Both are next to an
    /// ASCII byte, so the fallback is never used.
    #[inline]
    fn slice(&self, start: usize) -> &'a str {
        self.text.get(start..self.pos).unwrap_or_default()
    }

    /// Byte length of the JSON text of the string that starts at `start` and
    /// whose first escape the parser stands on: at least its decoded length,
    /// as an escape never decodes to more bytes than it takes.
    fn raw_len(&self, start: usize) -> usize {
        let bytes = self.text.as_bytes();
        let mut end = self.pos;
        while bytes.get(end) == Some(&b'\\') {
            end = run_end::<false>(bytes, (end + 2).min(bytes.len()));
        }
        end - start
    }

    /// Owned-decode tail of a string: appends its text from `start` on to
    /// `out`, decoding every escape (`\" \\ \/ \b \f \n \r \t \uXXXX`, incl.
    /// surrogate pairs), and consumes the closing quote.  The parser stands on
    /// the first escape.
    fn decode_string(&mut self, start: usize, out: &mut String) -> Result<(), Rejected> {
        let mut run = start;
        loop {
            out.push_str(self.slice(run));
            let closing = self.cur() == Some(b'"');
            self.pos += 1;
            if closing {
                return Ok(());
            }
            out.push(self.read_escape()?);
            run = self.pos;
            self.skip_run()?;
        }
    }

    /// Read the escape sequence whose backslash has already been consumed.
    ///
    /// **Single source of the escape grammar**: the decoding paths append the
    /// character, [`Self::raw_string`] discards it.
    fn read_escape(&mut self) -> Result<char, Rejected> {
        let escape = self.cur().ok_or(DANGLING_ESCAPE_MSG)?;
        self.pos += 1;
        match escape {
            b'"' | b'\\' | b'/' => Ok(char::from(escape)),
            b'b' => Ok('\u{8}'),
            b'f' => Ok('\u{c}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => self.read_unicode_escape(),
            _ => Err(INVALID_ESCAPE_MSG),
        }
    }

    /// Read the character of a `\uXXXX` escape (the `\u` already consumed),
    /// resolving UTF-16 surrogate pairs and rejecting lone/invalid surrogates.
    fn read_unicode_escape(&mut self) -> Result<char, Rejected> {
        let hi = self.read_hex4()?;
        let code_point = match hi {
            0xD800..=0xDBFF => {
                // High surrogate: must be followed by `\uYYYY` low surrogate.
                if !self.rest().starts_with(b"\\u") {
                    return Err("unpaired surrogate in unicode escape");
                }
                self.pos += 2;
                let lo = self.read_hex4()?;
                if !(0xDC00..=0xDFFF).contains(&lo) {
                    return Err("invalid low surrogate in unicode escape");
                }
                0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
            }
            0xDC00..=0xDFFF => return Err("lone low surrogate in unicode escape"),
            _ => hi,
        };
        char::from_u32(code_point).ok_or("invalid code point in unicode escape")
    }

    /// Read exactly four hex digits (case-insensitive).
    fn read_hex4(&mut self) -> Result<u32, Rejected> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = self.cur().ok_or(TRUNCATED_ESCAPE_MSG)?;
            let nibble = char::from(digit).to_digit(16).ok_or(INVALID_HEX_MSG)?;
            value = (value << 4) | nibble;
            self.pos += 1;
        }
        Ok(value)
    }

    /// Read the `v` field as a `u8` — a non-negative JSON integer in
    /// `[0, 255]`.  Rejects a leading `-`, a **leading zero** (`01`, `00`
    /// — JSON forbids them, only a bare `0` is legal), a
    /// fractional/exponent tail, out-of-range values, and non-numeric
    /// tokens (matching serde's `u8` deserialization decisions).
    fn read_version(&mut self) -> Result<u8, Rejected> {
        let first = self.peek();
        if first == Some(b'-') {
            return Err("invalid negative value for `v`");
        }
        let start = self.pos;
        let mut value = 0u8;
        while let Some(digit @ b'0'..=b'9') = self.cur() {
            // Stops at the first digit past the range, so a pathologically
            // long digit run (bounded by the 1 MiB header cap) is not read.
            value = value
                .checked_mul(10)
                .and_then(|tens| tens.checked_add(digit - b'0'))
                .ok_or(V_OUT_OF_RANGE_MSG)?;
            self.pos += 1;
        }
        // JSON forbids leading zeros: a `0` may only stand alone, never be
        // followed by another digit.  `serde_json` rejects `01`/`00`.
        match self.pos - start {
            0 => return Err("expected integer for `v`"),
            digits if digits > 1 && first == Some(b'0') => {
                return Err("invalid leading zero in `v`");
            }
            _ => {}
        }
        if matches!(self.cur(), Some(b'.' | b'e' | b'E')) {
            return Err("invalid non-integer value for `v`");
        }
        Ok(value)
    }

    /// Iteratively **validate-and-skip** one JSON value — the value of an
    /// unknown (forward-compat) header field — enforcing `serde_json`'s full
    /// grammar (including bracket matching) so a malformed value under an
    /// ignored key is rejected, not silently skipped.
    ///
    /// Matches `serde_json`'s `ignore_value`: nesting is walked with an
    /// explicit container-type stack ([`ContainerStack`]) instead of native
    /// recursion, so an arbitrarily deep value is accepted/rejected exactly
    /// as serde does WITHOUT ever overflowing the native stack (which would
    /// crash the host JVM across the JNI boundary, uncatchable by
    /// `catch_unwind`).  Allocates nothing for the common shallow value: the
    /// stack is inline for the first [`INLINE_SKIP_DEPTH`] levels and
    /// [`Self::raw_string`] decodes nothing.
    pub(super) fn skip_value(&mut self) -> Result<(), Rejected> {
        let mut stack = ContainerStack::new();
        loop {
            // ── Parse one value at the current position. ──
            match self.peek() {
                Some(b'{') => {
                    self.pos += 1;
                    // An empty object is a complete value.
                    if !self.eat(b'}') {
                        stack.push(true);
                        self.skip_key()?; // first key
                        continue; // descend to parse its value
                    }
                }
                Some(b'[') => {
                    self.pos += 1;
                    // An empty array is a complete value.
                    if !self.eat(b']') {
                        stack.push(false);
                        continue; // descend to parse the first element
                    }
                }
                Some(b'"') => {
                    self.raw_string()?;
                }
                Some(b't') => self.expect_literal("true")?,
                Some(b'f') => self.expect_literal("false")?,
                Some(b'n') => self.expect_literal("null")?,
                Some(b'-' | b'0'..=b'9') => self.skip_number()?,
                _ => return Err("unexpected value"),
            }
            // ── A complete value was parsed.  Ascend: step past commas to
            // the next sibling, or pop finished containers.  An empty stack
            // means the whole top-level value is done. ──
            loop {
                let Some(is_object) = stack.top() else {
                    return Ok(());
                };
                let closed = if is_object {
                    self.closes(b'}', "expected ',' or '}' in object")?
                } else {
                    self.closes(b']', "expected ',' or ']' in array")?
                };
                if closed {
                    stack.pop();
                    continue;
                }
                if is_object {
                    self.skip_key()?; // next key
                }
                break; // parse the next value / element
            }
        }
    }

    /// Skip an object key and its `:`.
    fn skip_key(&mut self) -> Result<(), Rejected> {
        self.raw_string()?;
        self.expect(b':', "expected ':'")
    }

    /// Read a JSON string **without decoding it**.  Accepts and rejects exactly
    /// what [`Self::read_string`] does (escape set, control characters,
    /// surrogate pairs) and allocates nothing.
    pub(super) fn raw_string(&mut self) -> Result<RawText<'a>, Rejected> {
        let start = self.open_string()?;
        let escaped = self.cur() == Some(b'\\');
        while self.cur() == Some(b'\\') {
            self.pos += 1;
            self.read_escape()?;
            self.skip_run()?;
        }
        let text = self.slice(start);
        self.pos += 1;
        Ok(RawText { text, escaped })
    }

    /// Validate-and-skip a JSON number, enforcing the JSON number grammar
    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?` so malformed
    /// numbers like `1e+`, `1.`, or a leading-zero `01` are rejected the
    /// same way `serde_json` rejects them.  (A leading-zero integer such
    /// as `01` consumes the `0` and leaves the `1`, so the surrounding
    /// container's delimiter check rejects it — matching serde.)
    fn skip_number(&mut self) -> Result<(), Rejected> {
        if self.cur() == Some(b'-') {
            self.pos += 1;
        }
        // Integer part: a bare `0`, or `[1-9][0-9]*` (no leading zero).
        if self.cur() == Some(b'0') {
            self.pos += 1;
        } else {
            self.skip_digits("invalid number: expected a digit")?;
        }
        // Optional fraction: `.` then at least one digit.
        if self.cur() == Some(b'.') {
            self.pos += 1;
            self.skip_digits("invalid number: expected a digit after '.'")?;
        }
        // Optional exponent: `e`/`E`, optional sign, at least one digit.
        if matches!(self.cur(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.cur(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.skip_digits("invalid number: expected a digit in the exponent")?;
        }
        Ok(())
    }

    /// Skip a run of decimal digits, or reject its absence with `missing`.
    fn skip_digits(&mut self, missing: Rejected) -> Result<(), Rejected> {
        let start = self.pos;
        while matches!(self.cur(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            Err(missing)
        } else {
            Ok(())
        }
    }

    /// Current byte without advancing.
    #[inline]
    fn cur(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    /// What is still to be read.  `get` instead of a slice index: past the end
    /// it is empty, so no edit can turn a position into a panic.
    #[inline]
    fn rest(self) -> &'a [u8] {
        self.text.as_bytes().get(self.pos..).unwrap_or_default()
    }

    /// The position at which only `rest`, an end of the text, is left.
    #[inline]
    const fn pos_of(self, rest: &[u8]) -> usize {
        self.text.len() - rest.len()
    }

    /// Skip JSON whitespace (space, tab, newline, carriage return) and return
    /// the next byte without consuming it.
    #[inline]
    pub(super) fn peek(&mut self) -> Option<u8> {
        while let Some(byte) = self.cur() {
            if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                return Some(byte);
            }
            self.pos += 1;
        }
        None
    }

    /// Accept the end of the document (whitespace may be left), or reject what
    /// follows with `trailing`.
    pub(super) fn finish(&mut self, trailing: Rejected) -> Result<(), Rejected> {
        self.peek().map_or(Ok(()), |_| Err(trailing))
    }

    /// Skip whitespace, then consume `byte` (not a space itself) if it comes
    /// next.  Hosts write compact JSON, so it is looked for before any space.
    #[inline]
    pub(super) fn eat(&mut self, byte: u8) -> bool {
        let next = self.cur() == Some(byte) || self.peek() == Some(byte);
        self.pos += usize::from(next);
        next
    }

    /// Skip whitespace and consume `byte`, or reject with `missing`.
    #[inline]
    pub(super) fn expect(&mut self, byte: u8, missing: Rejected) -> Result<(), Rejected> {
        if self.eat(byte) { Ok(()) } else { Err(missing) }
    }

    /// After an element of a container: consume `close` (`true`, the container
    /// is done) or `,` (`false`, another element follows), or reject with
    /// `neither`.
    #[inline]
    pub(super) fn closes(&mut self, close: u8, neither: Rejected) -> Result<bool, Rejected> {
        // Mostly another element follows, without a space before the comma.
        let closed = self.cur() != Some(b',')
            && match self.peek() {
                Some(byte) if byte == close => true,
                Some(b',') => false,
                _ => return Err(neither),
            };
        self.pos += 1;
        Ok(closed)
    }

    /// Consume an exact ASCII literal (e.g. `null`), or error.
    fn expect_literal(&mut self, literal: &str) -> Result<(), Rejected> {
        if self.rest().starts_with(literal.as_bytes()) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err("invalid literal")
        }
    }
}

/// A string read by [`Parser::raw_string`].
#[derive(Clone, Copy)]
pub(super) struct RawText<'a> {
    /// Its text between the quotes, escapes included.
    pub(super) text: &'a str,
    /// Whether there is an escape in it.
    pub(super) escaped: bool,
}

/// Split the text of a [`RawText`] at its first escape: the plain text before
/// it, the character it stands for, the text after it.
pub(super) fn split_escape(text: &str) -> Option<(&str, char, &str)> {
    let (plain, escape) = text.split_once('\\')?;
    let mut parser = Parser::new(escape);
    let decoded = parser.read_escape().ok()?;
    let after = escape.get(parser.pos..).unwrap_or_default();
    Some((plain, decoded, after))
}

/// Explicit open-container stack for the iterative unknown-value skip in
/// [`Parser::skip_value`]: one bit per open container (`true` = object,
/// `false` = array) so a `]` is validated to close an array and a `}` an
/// object (matching `serde_json`'s grammar).
///
/// The first [`INLINE_SKIP_DEPTH`] levels live in an inline bitset, so the
/// overwhelmingly common shallow value skips **without allocating**; only
/// pathologically deep nesting (reachable solely from hostile input) spills
/// to the heap `overflow` vec — and even then the walk stays iterative, so
/// the native stack is never at risk.
struct ContainerStack {
    inline: [u64; INLINE_SKIP_DEPTH / 64],
    depth: usize,
    overflow: Vec<bool>,
}

impl ContainerStack {
    fn new() -> Self {
        Self {
            inline: [0; INLINE_SKIP_DEPTH / 64],
            depth: 0,
            overflow: Vec::new(),
        }
    }

    /// Push a newly-opened container (`is_object` selects `{` vs `[`).
    fn push(&mut self, is_object: bool) {
        if self.depth < INLINE_SKIP_DEPTH {
            let (word, bit) = (self.depth / 64, self.depth % 64);
            if is_object {
                self.inline[word] |= 1u64 << bit;
            } else {
                self.inline[word] &= !(1u64 << bit);
            }
        } else {
            self.overflow.push(is_object);
        }
        self.depth += 1;
    }

    /// Pop the innermost container (no-op when already empty).
    fn pop(&mut self) {
        if self.depth == 0 {
            return;
        }
        self.depth -= 1;
        if self.depth >= INLINE_SKIP_DEPTH {
            self.overflow.pop();
        }
    }

    /// The innermost open container's type (`Some(true)` = object,
    /// `Some(false)` = array), or `None` when the stack is empty.
    fn top(&self) -> Option<bool> {
        if self.depth == 0 {
            return None;
        }
        let idx = self.depth - 1;
        if idx < INLINE_SKIP_DEPTH {
            let (word, bit) = (idx / 64, idx % 64);
            Some(self.inline[word] & (1u64 << bit) != 0)
        } else {
            self.overflow.last().copied()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ContainerStack, Key};

    #[test]
    fn a_key_is_compared_as_a_word_and_what_does_not_fit_into_it() {
        for (name, text) in [
            ("v", "v\":"),
            ("method", "method\":"),
            ("headers", "headers\":"),
        ] {
            let key = Key::new(name, text);
            let in_word = text.len().min(8);
            let mut word = [0; 8];
            word[..in_word].copy_from_slice(&text.as_bytes()[..in_word]);
            assert_eq!(key.word, u64::from_le_bytes(word), "{name}");
            assert_eq!(key.mask, u64::MAX >> (64 - 8 * in_word), "{name}");
            assert_eq!(key.rest, &text.as_bytes()[in_word..], "{name}");
        }
    }

    #[test]
    fn popping_empty_container_stack_is_a_no_op() {
        let mut stack = ContainerStack::new();

        stack.pop();

        assert_eq!(stack.depth, 0);
        assert!(stack.top().is_none());
        assert_eq!(stack.overflow, Vec::<bool>::new());
    }
}
