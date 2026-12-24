//! Seeded differential tests of the hand-written wire codec against
//! `serde_json`: generated documents, most of them well-formed and many of
//! them then damaged.
//!
//! The suite runs a fixed slice of the cases.  `VESPERA_ORACLE_CASES=<n>`
//! runs `n` cases of every test instead (use a release build for millions).

use std::borrow::Cow;
use std::fmt::Display;

use http::{HeaderMap, HeaderName, HeaderValue};

use crate::envelope::ResponseMetadata;
use crate::internal::response_envelope;

use super::bench_serde::{
    WireHeaders, WireResponseHeader, hoist_validation_errors_value, write_validation_errors,
};
use super::{
    WIRE_VERSION, bench_parse_hand_repr, bench_parse_serde_repr, build_wire_header_bytes,
    envelope_text, hoist, write_wire_header_into_slice,
};

/// Deterministic pseudo-random numbers (splitmix64).
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("below n")
    }

    /// `true` once in `n` times.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    pub fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

/// Run `check` on the cases of this run: the case number seeds the generator,
/// so a failure names the one case to repeat.
pub fn for_each_case(in_suite: u64, mut check: impl FnMut(u64, &mut Rng)) {
    let cases = std::env::var("VESPERA_ORACLE_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(if cfg!(miri) { 10 } else { in_suite });
    for case in 0..cases {
        check(case, &mut Rng::new(case));
    }
}

/// Text worth putting into a string: plain runs around the scanner's word
/// size, every escape class, every UTF-8 length.
fn text(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "a",
        "gzip, deflate, br",
        "application/json",
        "\"",
        "\\",
        "/",
        "\u{8}",
        "\u{c}",
        "\n",
        "\r",
        "\t",
        "\0",
        "\u{1f}",
        " ",
        "\u{7f}",
        "\u{80}",
        "é",
        "\u{7ff}",
        "한",
        "\u{ffff}",
        "😀",
        "\u{10ffff}",
        "0123456789abcdef",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
    ];
    let mut out = String::new();
    for _ in 0..rng.below(4) {
        let piece = rng.pick(PIECES);
        for _ in 0..=rng.below(3) {
            out.push_str(piece);
        }
        out.extend(std::iter::repeat_n('x', rng.below(12)));
    }
    out
}

/// Writes one JSON document, every free choice of its spelling at random.
struct Json<'r> {
    rng: &'r mut Rng,
    out: Vec<u8>,
    /// No blanks: hosts write compact documents.
    compact: bool,
}

impl Json<'_> {
    fn blank(&mut self) {
        if !self.compact && self.rng.one_in(8) {
            let blank = self.rng.pick(&[" ", "\t", "\n", "\r", "  \r\n\t"]);
            self.out.extend_from_slice(blank.as_bytes());
        }
    }

    fn token(&mut self, token: &str) {
        self.blank();
        self.out.extend_from_slice(token.as_bytes());
        self.blank();
    }

    /// `text` as a string: each character plain, escaped or `\u`-escaped.
    fn string(&mut self, text: &str) {
        self.blank();
        self.out.push(b'"');
        // Most strings of a real header hold no escape at all.
        let needless_escapes = self.rng.one_in(4);
        for c in text.chars() {
            let short = match c {
                '"' | '\\' | '/' => Some(c),
                '\u{8}' => Some('b'),
                '\u{c}' => Some('f'),
                '\n' => Some('n'),
                '\r' => Some('r'),
                '\t' => Some('t'),
                _ => None,
            };
            let plain = !matches!(c, '"' | '\\' | '\0'..='\u{1f}');
            if plain && !(needless_escapes && self.rng.one_in(4)) {
                self.out
                    .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            } else if let Some(short) = short.filter(|_| !self.rng.one_in(4)) {
                self.out.extend_from_slice(&[b'\\', short as u8]);
            } else {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    let escape = if self.rng.one_in(2) {
                        format!("\\u{unit:04x}")
                    } else {
                        format!("\\u{unit:04X}")
                    };
                    self.out.extend_from_slice(escape.as_bytes());
                }
            }
        }
        self.out.push(b'"');
        self.blank();
    }

    fn any_string(&mut self) {
        let text = text(self.rng);
        self.string(&text);
    }

    /// Members separated by commas between `open` and `close`.
    fn list(&mut self, open: &str, close: &str, n: usize, mut item: impl FnMut(&mut Self, usize)) {
        self.token(open);
        for i in 0..n {
            if i > 0 {
                self.token(",");
            }
            item(self, i);
        }
        self.token(close);
    }

    /// Any JSON value, a few levels deep.
    fn value(&mut self, depth: usize) {
        match self.rng.below(if depth == 0 { 4 } else { 6 }) {
            0 => self.any_string(),
            1 => {
                let literal = self.rng.pick(&["true", "false", "null"]);
                self.token(literal);
            }
            2 => {
                let number = self.rng.pick(&[
                    "0", "-0", "1", "42", "255", "256", "-7", "0.5", "1e3", "1E+3", "1.25e-3",
                ]);
                self.token(number);
            }
            3 => {
                let empty = self.rng.pick(&["{}", "[]", "\"\""]);
                self.token(empty);
            }
            4 => {
                let n = self.rng.below(4);
                self.list("[", "]", n, |json, _| json.value(depth - 1));
            }
            _ => {
                let n = self.rng.below(4);
                self.list("{", "}", n, |json, _| {
                    json.any_string();
                    json.token(":");
                    json.value(depth - 1);
                });
            }
        }
    }
}

/// Damage `document` in up to three places (half of the documents stay whole).
fn damage(rng: &mut Rng, document: &mut Vec<u8>) {
    const BYTES: &[u8] = b"\"\"\\\\{}[]::,,0019-+.eEtfnu \t\n\r\0\x01\x1f\x7f/bdDcC\x80\xbf\xc3\xa9\xed\xa0\xf0\x9f\xff";
    if rng.one_in(2) {
        return;
    }
    for _ in 0..=rng.below(3) {
        let at = rng.below(document.len() + 1);
        let end = (at + rng.below(6)).min(document.len());
        match rng.below(6) {
            0 => {
                document.drain(at..end);
            }
            1 => document.insert(at, BYTES[rng.below(BYTES.len())]),
            2 if at < document.len() => document[at] = BYTES[rng.below(BYTES.len())],
            3 => {
                let again = document[at..end].to_vec();
                document.splice(at..at, again);
            }
            4 if rng.one_in(8) => document.truncate(at),
            5 => document.splice(at..at, *b"\\ud83d").for_each(drop),
            _ => {}
        }
    }
}

/// A request header document: the known fields (now and then missing, repeated
/// or of a wrong type), unknown ones between them.  Every other one is written
/// like a host does, the version first and without a blank; the others have
/// their fields in any order.
fn request_header(rng: &mut Rng) -> Vec<u8> {
    const FIELDS: &[&str] = &[
        "v",
        "method",
        "path",
        "query",
        "headers",
        "app",
        "remote_addr",
        "scheme",
        "principal",
    ];
    let usual = rng.one_in(2);
    let mut fields: Vec<&str> = FIELDS
        .iter()
        .filter(|&&field| match field {
            "method" | "path" => !rng.one_in(40),
            _ => (usual && field == "v") || rng.one_in(2),
        })
        .copied()
        .collect();
    for _ in 0..rng.below(3) {
        let extra = if rng.one_in(8) {
            rng.pick(FIELDS)
        } else {
            rng.pick(&["trace", "V", "methods", "", "path "])
        };
        fields.insert(rng.below(fields.len() + 1), extra);
    }
    if !usual {
        for i in 1..fields.len() {
            let j = rng.below(i + 1);
            fields.swap(i, j);
        }
    }

    let mut json = Json {
        rng,
        out: Vec::new(),
        compact: usual,
    };
    let n = fields.len();
    json.list("{", "}", n, |json, i| {
        json.string(fields[i]);
        json.token(":");
        if json.rng.one_in(60) {
            return json.value(2);
        }
        match fields[i] {
            "v" if usual => json.token("1"),
            "v" => {
                let v = json
                    .rng
                    .pick(&["1", "0", "9", "10", "255", "256", "01", "1.0", "-1", "1e0"]);
                json.token(v);
            }
            "method" => json.string("GET"),
            "headers" => {
                let n = json.rng.pick(&[&0, &1, &3, &12, &31, &32, &33, &70]);
                json.list("{", "}", *n, |json, _| {
                    let name = json
                        .rng
                        .pick(&["host", "accept", "content-type", "cookie", "x-é"]);
                    json.string(name);
                    json.token(":");
                    json.any_string();
                });
            }
            "app" | "remote_addr" | "scheme" if json.rng.one_in(4) => json.token("null"),
            "path" | "query" | "app" | "remote_addr" | "scheme" => json.any_string(),
            "principal" => principal(json),
            _ => json.value(3),
        }
    });
    json.out
}

/// A `principal` value.
fn principal(json: &mut Json<'_>) {
    if json.rng.one_in(6) {
        return json.token("null");
    }
    let mut fields = vec!["name", "authorities", "attributes", "x"];
    fields.retain(|_| !json.rng.one_in(5));
    if json.rng.one_in(12) {
        fields.push("name");
    }
    let n = fields.len();
    json.list("{", "}", n, |json, i| {
        json.string(fields[i]);
        json.token(":");
        let n = json.rng.below(4);
        match fields[i] {
            _ if json.rng.one_in(40) => json.value(1),
            "name" => json.any_string(),
            "authorities" => json.list("[", "]", n, |json, _| json.any_string()),
            "attributes" => json.list("{", "}", n, |json, _| {
                let key = json.rng.pick(&["dept", "id", "\u{e9}", ""]);
                json.string(key);
                json.token(":");
                json.any_string();
            }),
            _ => json.value(2),
        }
    });
}

/// The hand parser reads what the serde twin reads, or both refuse the document
/// (`false`).  It may only refuse more, and only a document that is not JSON
/// (`IgnoredAny` skips an unknown value without checking its UTF-8 and its `\u`
/// surrogate pairs).
fn parses_like_the_serde_twin(case: impl Display, document: &[u8]) -> bool {
    let hand = bench_parse_hand_repr(document);
    let serde = bench_parse_serde_repr(document);
    if hand != serde {
        let stricter =
            hand.is_none() && serde_json::from_slice::<serde_json::Value>(document).is_err();
        assert!(
            stricter,
            "case {case}: {}\n hand: {hand:?}\nserde: {serde:?}",
            document.escape_ascii()
        );
    }
    hand.is_some()
}

#[test]
fn request_headers_parse_like_the_serde_twin() {
    let (mut accepted, mut refused) = (0, 0);
    for_each_case(4_000, |case, rng| {
        let mut document = request_header(rng);
        damage(rng, &mut document);
        if parses_like_the_serde_twin(case, &document) {
            accepted += 1;
        } else {
            refused += 1;
        }
    });
    if !cfg!(miri) {
        assert!(
            accepted > 1_000 && refused > 1_000,
            "{accepted} / {refused}"
        );
    }
}

/// What hosts write is compared in one go: the start of the document, every
/// key, the separators of the headers.  One byte more, less or other, wherever
/// it is, and the parser must read it as byte by byte.
#[test]
fn a_usual_request_header_with_one_byte_changed_parses_like_the_serde_twin() {
    const USUAL: &[u8] = br#"{"v":1,"method":"POST","path":"/a?b=c","headers":{"host":"h","accept":"*/*","sec-ch-ua":"\"a\"","x":""},"app":"a","remote_addr":"[::1]:80","scheme":"https","principal":{"name":"n","authorities":["A","B"],"attributes":{"k":"v"}},"query":"q","other":[1]}"#;
    assert!(parses_like_the_serde_twin("usual", USUAL));
    // Interpreted, a few of the places have to do.
    for at in (0..USUAL.len()).step_by(if cfg!(miri) { 47 } else { 1 }) {
        let (before, after) = USUAL.split_at(at);
        let changed = [before, &after[1..]].concat();
        parses_like_the_serde_twin(format_args!("{at} missing"), &changed);
        for byte in *b" \"\\,:{}[]n1v\0\xFF" {
            let changed = [before, &[byte], after].concat();
            parses_like_the_serde_twin(format_args!("{at} inserted"), &changed);
            let changed = [before, &[byte], &after[1..]].concat();
            parses_like_the_serde_twin(format_args!("{at} replaced"), &changed);
        }
        assert!(!parses_like_the_serde_twin(
            format_args!("{at} cut"),
            before
        ));
    }
}

/// A response `HeaderMap`: repeated names, every byte a value can hold, more
/// names than the writer's stack buffer.
fn response_headers(rng: &mut Rng) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let most = if rng.one_in(10) { 80 } else { 12 };
    for i in 0..rng.below(most) {
        let name = match rng.below(4) {
            0 => HeaderName::from_static(rng.pick(&["set-cookie", "vary", "content-type"])),
            1 => HeaderName::try_from(format!("x-{}", rng.below(5))).expect("a token"),
            _ => HeaderName::try_from(format!("{}-{i}", rng.pick(&["a", "x", "zz"])))
                .expect("a token"),
        };
        let value: Vec<u8> = (0..rng.below(40))
            .map(|_| match rng.below(12) {
                0 => rng
                    .pick(&[&b'"', &b'\\', &b'\t', &0x80, &0xff, &b'/'])
                    .to_owned(),
                1 => 0x80 | u8::try_from(rng.below(0x80)).expect("a byte"),
                _ => 0x20 + u8::try_from(rng.below(0x5f)).expect("a byte"),
            })
            .collect();
        headers.append(
            name,
            HeaderValue::from_bytes(&value).expect("a header value"),
        );
    }
    headers
}

/// The writer writes what `serde_json` writes, into a `Vec` and into a slice of
/// any size, and nothing is lost on the way: the parsed
/// JSON maps back to the very bytes of every header value.
#[test]
fn response_headers_serialize_like_serde_and_round_trip() {
    for_each_case(1_500, |case, rng| {
        let headers = response_headers(rng);
        let status = 100 + u16::try_from(rng.below(900)).expect("a status");
        let current = rng.below(4) > 0;
        let metadata = if current {
            ResponseMetadata::current()
        } else {
            ResponseMetadata {
                version: Cow::Owned(text(rng)),
            }
        };
        let expected = serde_json::to_vec(&WireResponseHeader {
            v: WIRE_VERSION,
            status,
            headers: &WireHeaders(&headers),
            metadata: &metadata,
            validation_errors: None,
        })
        .expect("serializes");

        let wire = build_wire_header_bytes(status, &headers, &metadata);
        assert_eq!(wire[4..], expected, "case {case}: {headers:?}");
        let prefix = u32::try_from(expected.len()).expect("short").to_be_bytes();
        assert_eq!(wire[..4], prefix);

        // The slice may end anywhere, and nothing past the header is touched.
        let room = rng.below(wire.len() + 20);
        let mut slice = vec![0xA5; room + 8];
        let needed = write_wire_header_into_slice(&mut slice[..room], status, &headers, &metadata);
        assert_eq!(needed, wire.len(), "case {case}: room {room}");
        assert_eq!(slice[room..], [0xA5; 8]);
        if needed <= room {
            assert_eq!(slice[..needed], wire);
            assert!(slice[needed..].iter().all(|&byte| byte == 0xA5));
        }

        let parsed: serde_json::Value = serde_json::from_slice(&expected).expect("JSON");
        assert_eq!(parsed["status"], status);
        let object = parsed["headers"].as_object().expect("an object");
        assert_eq!(object.len(), headers.keys_len());
        for name in headers.keys() {
            let value = &object[name.as_str()];
            let values = value
                .as_array()
                .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
            let values: Vec<Vec<u8>> = values.iter().map(latin1_bytes).collect();
            let expected: Vec<_> = headers
                .get_all(name)
                .iter()
                .map(HeaderValue::as_bytes)
                .collect();
            assert_eq!(values, expected, "case {case}: {name}");
        }
    });
}

/// The bytes a servlet container writes for a wire header value: one per
/// character.
fn latin1_bytes(value: &serde_json::Value) -> Vec<u8> {
    let text = value.as_str().expect("a string");
    text.chars()
        .map(|c| u8::try_from(c).expect("a Latin-1 character"))
        .collect()
}

/// A `422` body: mostly a validation envelope with something odd about it.
fn validation_body(rng: &mut Rng) -> Vec<u8> {
    let mut json = Json {
        compact: rng.one_in(4),
        rng,
        out: Vec::new(),
    };
    let mut keys = vec!["errors"];
    for _ in 0..json.rng.below(3) {
        let at = json.rng.below(keys.len() + 1);
        let key = json.rng.pick(&["errors", "trace", "x", "error"]);
        keys.insert(at, key);
    }
    let n = keys.len();
    json.list("{", "}", n, |json, i| {
        json.string(keys[i]);
        json.token(":");
        if keys[i] != "errors" || json.rng.one_in(10) {
            return json.value(3);
        }
        let n = json.rng.below(4);
        json.list("[", "]", n, |json, _| {
            if json.rng.one_in(8) {
                return json.value(2);
            }
            let n = json.rng.below(5);
            json.list("{", "}", n, |json, _| {
                let key = json.rng.pick(&["path", "path", "code", "message", "extra"]);
                json.string(key);
                json.token(":");
                if json.rng.one_in(6) {
                    json.value(2);
                } else {
                    json.any_string();
                }
            });
        });
    });
    json.out
}

/// The text of a response is what `serde_json` writes for its envelope: of a
/// JSON body, of any other text behind it, of one that is not UTF-8.
#[test]
fn response_texts_serialize_like_serde() {
    let (mut texts, mut others) = (0, 0);
    for_each_case(1_500, |case, rng| {
        let headers = response_headers(rng);
        let status = 100 + u16::try_from(rng.below(900)).expect("a status");
        let mut json = Json {
            compact: rng.one_in(2),
            rng,
            out: Vec::new(),
        };
        json.value(3);
        let mut body = json.out;
        for _ in 0..rng.below(4) {
            body.extend_from_slice(text(rng).as_bytes());
        }
        damage(rng, &mut body);
        if std::str::from_utf8(&body).is_ok() {
            texts += 1;
        } else {
            others += 1;
        }

        let written = envelope_text(status, &headers, &body);
        let typed = response_envelope((status, headers, body.into())).expect("memory");
        let expected = serde_json::to_string(&typed).expect("serializes");
        assert_eq!(written, Some(expected), "case {case}");
    });
    if !cfg!(miri) {
        assert!(texts > 1_000 && others > 100, "{texts} / {others}");
    }
}

/// The one-pass hoist writes what a `Value` walk plus `serde_json` writes.
#[test]
fn validation_errors_hoist_like_the_value_walk() {
    let mut hoisted = 0;
    for_each_case(4_000, |case, rng| {
        let mut body = validation_body(rng);
        damage(rng, &mut body);
        let mut out = Vec::new();
        hoist::append_validation_errors(&mut out, &body);
        hoisted += u64::from(!out.is_empty());
        let mut expected = Vec::new();
        if let Some(items) = hoist_validation_errors_value(&body) {
            write_validation_errors(&mut expected, &items);
        }
        assert_eq!(
            out.escape_ascii().to_string(),
            expected.escape_ascii().to_string(),
            "case {case}: {}",
            body.escape_ascii()
        );
    });
    if !cfg!(miri) {
        assert!(hoisted > 500, "{hoisted}");
    }
}
