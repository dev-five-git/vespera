use std::borrow::Cow;

use crate::envelope::ResponseMetadata;

use super::bench_serde::{
    DecodedHeader, ValidationErrorItem, WireHeaders, WireResponseHeader, parse_wire_header_serde,
    write_wire_header_into_slice_serde,
};
use super::{
    WIRE_VERSION, build_wire_header_bytes, build_wire_header_bytes_hoisting,
    header_capacity_with_floor, parse_wire_header, split_wire_request, to_wire_bytes,
    with_wire_header, write_wire_header_into, write_wire_header_into_slice,
};

#[rstest::rstest]
#[case(
    br#"{"v":1,"method":"GET","method":"POST","path":"/p"}"#,
    "duplicate field `method`"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","path":"/q"}"#,
    "duplicate field `path`"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","query":"a","query":"b"}"#,
    "duplicate field `query`"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","headers":{},"headers":{}}"#,
    "duplicate field `headers`"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","app":"a","app":"b"}"#,
    "duplicate field `app`"
)]
#[case(br#"{"v":1,"v":1,"method":"GET","path":"/p"}"#, "duplicate field `v`")]
#[case(
    br#"{"v":-1,"method":"GET","path":"/p"}"#,
    "invalid negative value for `v`"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","unknown":-}"#,
    "invalid number: expected a digit"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"/p","headers":{"x":"prefix\"tail"#,
    "unterminated string"
)]
#[case(
    b"{\"v\":1,\"method\":\"GET\",\"path\":\"/p\",\"headers\":{\"x\":\"escaped\\n\x01\"}}",
    "control character in string"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"\uD800"}"#,
    "unpaired surrogate in unicode escape"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"\uD800\u0041"}"#,
    "invalid low surrogate in unicode escape"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"\uD800\x"}"#,
    "unpaired surrogate in unicode escape"
)]
#[case(
    br#"{"v":1,"method":"GET","path":"\uDC00"}"#,
    "lone low surrogate in unicode escape"
)]
fn hand_parser_reports_specific_edge_error(#[case] input: &[u8], #[case] expected: &str) {
    let error = parse_wire_header(input).expect_err("fixture must be rejected");
    assert!(
        error.ends_with(expected),
        "expected {expected:?}, got {error:?}"
    );
}

/// The header is checked for UTF-8 in one go, and still a stray byte is reported
/// by what it breaks, never as the end of the input.
#[rstest::rstest]
#[case::in_a_string(b"{\"path\":\"/caf\xE9\"}", "invalid UTF-8 in string")]
#[case::after_a_backslash(b"{\"path\":\"\\\xE9\"}", "invalid escape")]
#[case::among_hex_digits(b"{\"path\":\"\\u00\xE9\"}", "invalid hex digit in unicode escape")]
#[case::between_tokens(b"{\"path\"\xE9", "expected ':'")]
#[case::after_another_error(b"{\"v\":01,\"path\":\"\xE9\"}", "invalid leading zero in `v`")]
#[case::after_the_object(
    b"{\"method\":\"GET\",\"path\":\"/\"}\xE9",
    "trailing characters after wire header object"
)]
fn a_byte_that_is_not_utf8_is_named_by_what_it_breaks(
    #[case] input: &[u8],
    #[case] expected: &str,
) {
    let error = parse_wire_header(input).expect_err("not UTF-8");
    assert_eq!(error, format!("wire header JSON parse error: {expected}"));
}

#[test]
fn hand_parser_decodes_every_short_escape_and_whitespace_before_app() {
    let input = br#"{"v":1,"method":"GET","path":"/p","query":"\/\b\f\r","app" : null}"#;
    let header = parse_wire_header(input).expect("all JSON short escapes are valid");
    assert_eq!(header.query.as_ref().as_bytes(), b"/\x08\x0c\r");
    assert!(header.app.is_none());
}

#[test]
fn hand_parser_accepts_a_multi_digit_u8_version_for_later_protocol_validation() {
    let header = parse_wire_header(br#"{"v":12,"method":"GET","path":"/p"}"#)
        .expect("12 is representable as u8 even though it is not this protocol version");

    assert_eq!(header.v, 12);
}

#[test]
fn hand_parser_accepts_zero_as_the_lower_u8_version_boundary() {
    let header = parse_wire_header(br#"{"v":0,"method":"GET","path":"/p"}"#)
        .expect("zero is representable as u8 even though it is not this protocol version");

    assert_eq!(header.v, 0);
}

#[test]
fn hand_parser_skips_empty_object_and_false_unknown_values() {
    let input = br#"{"unknown":{},"flag":false,"v":1,"method":"GET","path":"/p"}"#;
    let header = parse_wire_header(input).expect("unknown values are validated then ignored");
    assert_eq!(header.method, "GET");
    assert_eq!(header.path, "/p");
}

#[test]
fn non_422_hoisting_builder_is_exactly_the_regular_header_builder() {
    let headers = http::HeaderMap::new();
    let metadata = ResponseMetadata::current();
    let body = bytes::Bytes::from_static(br#"{"errors":[{"path":"x"}]}"#);

    assert_eq!(
        build_wire_header_bytes_hoisting(400, &headers, &metadata, &body),
        build_wire_header_bytes(400, &headers, &metadata)
    );
}

#[test]
fn to_wire_bytes_preserves_non_422_body_without_validation_hoisting() {
    let body = bytes::Bytes::from_static(br#"{"errors":[{"path":"x"}]}"#);
    let wire = to_wire_bytes((
        400,
        http::HeaderMap::new(),
        body,
        ResponseMetadata::current(),
    ));
    let header = format!(
        r#"{{"v":1,"status":400,"headers":{{}},"metadata":{{"version":"{}"}}}}"#,
        env!("CARGO_PKG_VERSION")
    );
    let mut expected = Vec::new();
    expected.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
    expected.extend_from_slice(header.as_bytes());
    expected.extend_from_slice(br#"{"errors":[{"path":"x"}]}"#);

    assert_eq!(wire, expected);
}

/// Pins the zero-copy contract: the returned body must point into
/// the original input allocation (no memcpy of the tail).
#[test]
fn split_wire_request_body_is_zero_copy() {
    let header = br#"{"v":1,"method":"POST","path":"/x"}"#;
    let body = vec![0xABu8; 1024];
    let mut wire = Vec::new();
    wire.extend_from_slice(&u32::try_from(header.len()).unwrap().to_be_bytes());
    wire.extend_from_slice(header);
    wire.extend_from_slice(&body);

    let input_ptr = wire.as_ptr() as usize;
    let body_offset = 4 + header.len();
    let (_, parsed_body) = split_wire_request(wire).expect("valid wire request");

    assert_eq!(parsed_body.len(), 1024);
    assert_eq!(
        parsed_body.as_ptr() as usize,
        input_ptr + body_offset,
        "body must alias the original input buffer (zero-copy)"
    );
}

/// Pins the borrowed-deserialization contract: header strings
/// without JSON escapes must borrow straight from the wire bytes
/// (no per-string allocation), with `Cow::Owned` reserved for
/// escaped values.
#[test]
fn parse_wire_header_borrows_plain_strings() {
    let header_json =
                br#"{"v":1,"method":"POST","path":"/users","query":"a=1","headers":{"x-a":"plain","x-b":"esc\"aped"},"app":"admin"}"#;
    let header = parse_wire_header(header_json).expect("valid header");

    let header_value = |name: &str| {
        header
            .iter_str_pairs()
            .find(|&(k, _)| k == name)
            .map(|(_, v)| v)
            .expect("the header is there")
    };

    assert!(matches!(header.method, Cow::Borrowed("POST")));
    assert!(matches!(header.path, Cow::Borrowed("/users")));
    assert!(matches!(header.query, Cow::Borrowed("a=1")));
    assert!(matches!(header.app.as_ref(), Some(Cow::Borrowed("admin"))));
    assert_eq!(header_value("x-a"), "plain");
    let input = header_json.as_ptr_range();
    assert!(input.contains(&header_value("x-a").as_ptr()), "borrowed");
    // Escaped value falls back to owned — correctness over borrow.
    assert_eq!(header_value("x-b"), "esc\"aped");
    assert!(!input.contains(&header_value("x-b").as_ptr()), "owned");
}

// ── hand-rolled vs serde_json round-trip (value / byte identity) ──

/// The hand-rolled request parser must produce the SAME values as
/// `serde_json` across arbitrary key order, ignored unknown keys,
/// escapes (quote / backslash / control), `\uXXXX` + surrogate pairs,
/// non-ASCII UTF-8, escaped keys, duplicate header names, and
/// string-or-null `app`.
#[test]
fn hand_parse_matches_serde_parse() {
    let cases: &[&[u8]] = &[
            br#"{"v":1,"method":"GET","path":"/health"}"#,
            // arbitrary key order + query
            br#"{"method":"POST","path":"/users","v":1,"query":"a=1&b=2"}"#,
            // escaped values: quote, backslash, newline, tab
            br#"{"v":1,"method":"GET","path":"/p","headers":{"x-q":"he said \"hi\"","x-bs":"a\\b","x-nl":"l1\nl2\ttab"}}"#,
            // escaped key (\u0065 == 'e') -> owned key
            br#"{"v":1,"method":"GET","path":"/p","headers":{"x-\u0065sc":"v"}}"#,
            // non-ASCII / UTF-8 (borrowed) path + emoji value
            "{\"v\":1,\"method\":\"GET\",\"path\":\"/café\",\"headers\":{\"x-emoji\":\"😀\"}}".as_bytes(),
            // \uXXXX BMP + UTF-16 surrogate pair
            br#"{"v":1,"method":"GET","path":"/p","headers":{"x-smile":"\uD83D\uDE00","x-e":"\u00e9"}}"#,
            // app: null and app: trimmed string
            br#"{"v":1,"method":"GET","path":"/p","app":null}"#,
            br#"{"v":1,"method":"GET","path":"/p","app":"  admin  "}"#,
            // optional connection fields: strings (escaped too) and null
            br#"{"v":1,"method":"GET","path":"/p","remote_addr":"[::1]:8080","scheme":"https"}"#,
            br#"{"scheme":"http","remote_addr":"10.0.0.1:1","v":1,"method":"GET","path":"/p"}"#,
            br#"{"v":1,"method":"GET","path":"/p","remote_addr":null,"scheme":null}"#,
            // unknown fields (object / array / number / bool / null) ignored
            br#"{"v":1,"method":"GET","path":"/p","extra":{"nested":[1,2,3]},"flag":true,"n":42,"z":null}"#,
            // empty headers object + duplicate header NAMES preserved
            br#"{"v":1,"method":"GET","path":"/p","headers":{}}"#,
            br#"{"v":1,"method":"GET","path":"/p","headers":{"x-a":"1","x-a":"2"}}"#,
            // VALID but complex values under an UNKNOWN key — the strict
            // skip must still ACCEPT every JSON-legal form (negative /
            // float / exponent numbers, escaped strings, nested arrays and
            // objects, the three literals) so forward-compat fields aren't
            // over-rejected.
            br#"{"v":1,"method":"GET","path":"/p","a":-3.14e10,"b":"esc\"d\n","c":[true,null,{"x":1}],"d":0}"#,
        ];
    for case in cases {
        match (parse_wire_header(case), parse_wire_header_serde(case)) {
            (Ok(hand), Ok(serde)) => assert_eq!(
                DecodedHeader::from(&hand),
                DecodedHeader::from(&serde),
                "value drift on {}",
                String::from_utf8_lossy(case)
            ),
            // Every case is a VALID header: a shared regression rejecting
            // it in both parsers must fail too, not pass as agreement.
            (hand, serde) => panic!(
                "valid header not accepted by both parsers on {}: hand_ok={} serde_ok={}",
                String::from_utf8_lossy(case),
                hand.is_ok(),
                serde.is_ok()
            ),
        }
    }
}

/// Malformed inputs the serde derive rejects must also be rejected by
/// the hand-rolled parser (and never panic).
#[test]
fn hand_parse_rejects_what_serde_rejects() {
    let bad: &[&[u8]] = &[
        b"not json",
        br#"{"v":1,"path":"/p"}"#,                      // missing method
        br#"{"v":1,"method":"GET"}"#,                   // missing path
        br#"{"v":1,"method":"GET","path":"/p"}x"#,      // trailing chars
        br#"{"v":1,"method":42,"path":"/p"}"#,          // method not a string
        br#"{"v":300,"method":"GET","path":"/p"}"#,     // v out of u8 range
        br#"{"v":1,"v":1,"method":"GET","path":"/p"}"#, // duplicate known field
        br#"{"v":1,"method":"GET","path":"/p","headers":{"x":1}}"#, // header value not string
        br#"{"v":1,"method":"GET","path":"/p","app":7}"#, // app not string/null
        br#"{"v":1,"method":"GET","path":"/p","remote_addr":1}"#, // remote_addr not string/null
        br#"{"v":1,"method":"GET","path":"/p","scheme":[]}"#, // scheme not string/null
        br#"{"v":1,"method":"GET","path":"/p","remote_addr":"a","remote_addr":"b"}"#, // duplicate
        br#"{"v":1,"method":"GET","path":"/p","scheme":"http","scheme":"https"}"#, // duplicate
        br#"{"v":1,"method":"GET","path":"/p","headers":[]}"#, // headers not object
        // Malformed values under UNKNOWN keys must still be rejected
        // (the skip path validates the full JSON grammar, matching
        // serde_json — not the prior permissive skip that accepted them).
        br#"{"v":1,"method":"GET","path":"/p","x":"\q"}"#, // invalid string escape
        b"{\"v\":1,\"method\":\"GET\",\"path\":\"/p\",\"x\":\"\x01\"}", // unescaped control char
        br#"{"v":1,"method":"GET","path":"/p","x":tru}"#,  // truncated literal
        br#"{"v":1,"method":"GET","path":"/p","x":nul}"#,  // truncated null
        br#"{"v":1,"method":"GET","path":"/p","x":1e+}"#,  // exponent without digit
        br#"{"v":1,"method":"GET","path":"/p","x":1.}"#,   // fraction without digit
        br#"{"v":1,"method":"GET","path":"/p","x":01}"#,   // leading zero
        br#"{"v":1,"method":"GET","path":"/p","x":[}"#,    // mismatched container open
        br#"{"v":1,"method":"GET","path":"/p","x":[1,2}"#, // array closed by '}'
        br#"{"v":1,"method":"GET","path":"/p","x":{"a":1,}}"#, // trailing comma in object
        br#"{"v":01,"method":"GET","path":"/p"}"#,         // leading zero in `v`
        // Top level must be an OBJECT: serde_json's derive would also fill
        // the struct from a JSON array by position (the twin is map-only).
        br#"[1,"GET","/p"]"#,
        b" \t\r\n[1,\"GET\",\"/p\"]", // ... also after leading whitespace
    ];
    for case in bad {
        assert!(
            parse_wire_header(case).is_err(),
            "hand parser must reject {}",
            String::from_utf8_lossy(case)
        );
        assert!(
            parse_wire_header_serde(case).is_err(),
            "serde parser must reject {}",
            String::from_utf8_lossy(case)
        );
    }
}

/// Both twins enforce [`super::MAX_REQUEST_HEADERS`] (the differential fuzz
/// target compares them on well-formed over-cap documents too).
#[test]
fn request_header_cap_is_shared_by_both_parsers() {
    type Parse = fn(&[u8]) -> Result<(), String>;
    let header = |n: usize| {
        let pairs: Vec<_> = (0..n).map(|i| format!(r#""x-{i}":"v""#)).collect();
        format!(
            r#"{{"method":"GET","path":"/p","headers":{{{}}}}}"#,
            pairs.join(",")
        )
    };
    let hand: Parse = |json| parse_wire_header(json).map(drop);
    let serde: Parse = |json| parse_wire_header_serde(json).map(drop);
    for parse in [hand, serde] {
        assert!(parse(header(super::MAX_REQUEST_HEADERS).as_bytes()).is_ok());
        let error = parse(header(super::MAX_REQUEST_HEADERS + 1).as_bytes()).unwrap_err();
        assert!(error.contains(super::TOO_MANY_HEADERS_MSG), "{error}");
    }
}

/// A very deeply nested unknown-field value must be walked by the
/// ITERATIVE skip (no native recursion) so it can never overflow the
/// stack and crash the host JVM across the JNI boundary — and it must
/// stay accept/reject-identical to `serde_json`, whose `ignore_value` is
/// likewise iterative and imposes NO recursion cap on ignored values
/// (so a well-formed deep value is *accepted*, not rejected).  The test
/// completing at all proves neither path blew the stack.
#[test]
#[cfg_attr(
    miri,
    ignore = "50 000-deep nesting takes over 15 min under Miri; no unsafe involved"
)]
fn hand_parse_handles_deep_unknown_nesting_without_overflow() {
    // Depth far beyond any native recursion limit (a recursive skip would
    // overflow the stack here).
    let depth = 50_000usize;

    // Well-formed deep nesting under an unknown key: both ACCEPT (serde's
    // iterative ignore imposes no cap), value-identical (no fields stored).
    let mut ok = br#"{"v":1,"method":"GET","path":"/p","z":"#.to_vec();
    ok.extend(std::iter::repeat_n(b'[', depth));
    ok.extend(std::iter::repeat_n(b']', depth));
    ok.push(b'}');
    assert_eq!(
        parse_wire_header(&ok).is_ok(),
        parse_wire_header_serde(&ok).is_ok(),
        "hand vs serde accept/reject must match on deep well-formed nesting"
    );
    assert!(
        parse_wire_header(&ok).is_ok(),
        "well-formed deep unknown nesting must be accepted (matches serde)"
    );

    // Deep UNCLOSED nesting: both REJECT (grammar error), still no overflow.
    let mut bad = br#"{"v":1,"method":"GET","path":"/p","z":"#.to_vec();
    bad.extend(std::iter::repeat_n(b'[', depth)); // never closed
    assert!(parse_wire_header(&bad).is_err());
    assert!(parse_wire_header_serde(&bad).is_err());
}

/// Nesting depth used by the mixed-container overflow test.  It must exceed
/// `header_read::INLINE_SKIP_DEPTH` (128, private to that module) so the
/// innermost levels spill out of `ContainerStack`'s inline bitset into its
/// heap `overflow` vec.
const MIXED_NESTING_DEPTH: usize = 200;

/// Build a wire request header whose UNKNOWN forward-compat key `z` carries
/// `depth` levels of nesting that alternate object (even levels) / array
/// (odd levels), so both container kinds are present on every tier of
/// `ContainerStack`.
///
/// `wrong_close_at` (when `Some`) emits the WRONG closing bracket for that
/// one nesting level — a `]` where the open container is an object, or a `}`
/// where it is an array — leaving every other level well-formed.
fn mixed_nesting_header(depth: usize, wrong_close_at: Option<usize>) -> Vec<u8> {
    let is_object = |level: usize| level.is_multiple_of(2);
    let mut json = br#"{"v":1,"method":"GET","path":"/p","z":"#.to_vec();
    for level in 0..depth {
        json.extend_from_slice(if is_object(level) {
            br#"{"k":"#.as_slice()
        } else {
            b"[".as_slice()
        });
    }
    json.push(b'0'); // innermost scalar
    for level in (0..depth).rev() {
        let close_object = if wrong_close_at == Some(level) {
            !is_object(level)
        } else {
            is_object(level)
        };
        json.push(if close_object { b'}' } else { b']' });
    }
    json.push(b'}'); // close the header object itself
    json
}

/// `ContainerStack`'s heap `overflow` tier must carry the object/array bit
/// as faithfully as the inline bitset.  The existing deep-nesting test only
/// ever pushes arrays, so past `INLINE_SKIP_DEPTH` the object bit and the
/// bracket-matching arms of `skip_value` (`}` only when the top is an
/// object, `]` only when it is an array) went unexercised — an off-by-one
/// between the inline bitset and the overflow vec in `push`/`pop`/`top`
/// could have let a mismatched closer through undetected.
///
/// (a) Well-formed alternating object/array nesting past the inline cap is
/// ACCEPTED and value-identical to `serde_json`.
/// (b) The same document with exactly ONE container closed by the wrong
/// bracket — at levels deep inside the overflow tier, for both container
/// kinds and at both ends of it — is REJECTED by both parsers.
#[test]
fn hand_parse_matches_serde_on_mixed_deep_nesting_across_overflow_tier() {
    let depth = MIXED_NESTING_DEPTH;

    // (a) Accept + value identity.
    let ok = mixed_nesting_header(depth, None);
    let hand = parse_wire_header(&ok).expect("hand accepts deep mixed object/array nesting");
    let serde = parse_wire_header_serde(&ok).expect("serde accepts the same input");
    assert_eq!(
        DecodedHeader::from(&hand),
        DecodedHeader::from(&serde),
        "value drift on deep mixed object/array nesting"
    );
    assert_eq!(hand.method.as_ref(), "GET");
    assert_eq!(hand.path.as_ref(), "/p");

    // (b) Mismatched closer on the overflow tier: `depth - 1` / `depth - 2`
    // are the innermost two levels (one array, one object) and 150 / 151
    // sit mid-overflow — every index is > 128, so none is served by the
    // inline bitset.
    for wrong_at in [depth - 1, depth - 2, 150, 151] {
        let bad = mixed_nesting_header(depth, Some(wrong_at));
        assert!(
            parse_wire_header(&bad).is_err(),
            "hand parser must reject a mismatched closer at overflow level {wrong_at}"
        );
        assert!(
            parse_wire_header_serde(&bad).is_err(),
            "serde parser must reject a mismatched closer at overflow level {wrong_at}"
        );
    }
}

/// A shallow unknown-field value (well within the depth cap) carrying
/// escaped strings, a `\uXXXX` BMP escape, a UTF-16 surrogate pair, and a
/// nested array must still PARSE via the non-allocating skip path, with
/// the known fields intact and value-identical to serde.
#[test]
fn hand_parse_accepts_shallow_unknown_with_escapes() {
    let json = br#"{"v":1,"method":"GET","path":"/p","x-meta":{"trace":"a\"b\nc\td","u":"\u00e9\uD83D\uDE00"},"flags":[true,null,42,-3.14e2]}"#;
    let hand = parse_wire_header(json).expect("hand accepts forward-compat unknown fields");
    let serde = parse_wire_header_serde(json).expect("serde accepts the same input");
    assert_eq!(
        DecodedHeader::from(&hand),
        DecodedHeader::from(&serde),
        "value drift on unknown-skip path"
    );
    assert_eq!(hand.method.as_ref(), "GET");
    assert_eq!(hand.path.as_ref(), "/p");
}

/// Fresh `validation_errors` table exercising the full escape set
/// (quote, backslash, newline, a `\u0001` control, tab, non-ASCII)
/// plus the skip-if-none `code`/`message` fields.
fn validation_items() -> Vec<ValidationErrorItem<'static>> {
    vec![
        ValidationErrorItem {
            path: "user\"name".into(),
            code: Some("E\\01".into()),
            message: Some("bad\nvalue\u{1}\tré".into()),
        },
        ValidationErrorItem {
            path: "tags".into(),
            code: None,
            message: None,
        },
    ]
}

/// The hand-rolled response serializer must produce BYTE-IDENTICAL
/// output to `serde_json` across statuses, the optional
/// `validation_errors` array, sorted single/multi headers, non-UTF-8
/// values (Latin-1: one char per byte), and the full string escape set — proven by
/// both the `Vec` path and the `&mut [u8]` slice path.
///
/// Both `metadata` arms of `write_response_header` (`header_write.rs`)
/// are covered: the content-compared fast path that emits the pre-baked
/// `TAIL_CURRENT` const when the version equals the engine
/// version (whether borrowed from `current()` or an owned equal copy —
/// the branch must not depend on where the string lives), and the
/// general arm that must run `write_text` over any other
/// version.  The escaped twin deliberately carries quote /
/// backslash / newline bytes, because a plain SemVer version never
/// trips the escape table and so would leave the escaper unexercised.
#[test]
fn hand_serialize_matches_serde_serialize() {
    use http::{HeaderMap, HeaderName, HeaderValue};

    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert("content-length", HeaderValue::from_static("42"));
    headers.insert("x-quote", HeaderValue::from_bytes(b"a\"b").unwrap());
    headers.insert("x-backslash", HeaderValue::from_bytes(b"a\\b").unwrap());
    // obs-text bytes render under the Latin-1 contract on BOTH paths: the
    // serde twin shares `header_latin1::header_value_latin1`, so this is a
    // deliberate divergence from plain `serde_json` (which used to render
    // `""`) that the twins still agree on byte-for-byte.
    headers.insert(
        "x-utf8",
        HeaderValue::from_bytes("ré sumé/path".as_bytes()).unwrap(),
    );
    // Invalid UTF-8 value -> one Latin-1 char per byte on both paths.
    headers.insert("x-binary", HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap());
    let cookie = HeaderName::from_static("set-cookie");
    headers.append(cookie.clone(), HeaderValue::from_static("a=1"));
    headers.append(cookie.clone(), HeaderValue::from_static("b=2; Path=/"));
    headers.append(cookie, HeaderValue::from_bytes(b"c=\"q\"").unwrap());

    let metadata_cases = [
        // Fast path -> pre-baked `TAIL_CURRENT`.
        ("current", ResponseMetadata::current()),
        // Same version held in its own heap allocation: still the fast
        // path, because the branch compares content, not addresses.
        (
            "owned_current",
            ResponseMetadata {
                version: Cow::Owned(env!("CARGO_PKG_VERSION").to_owned()),
            },
        ),
        // General arm -> `write_text` over a version whose bytes
        // force the escaper (quote, backslash, newline).
        (
            "owned_escaped",
            ResponseMetadata {
                version: Cow::Owned("9.9.9-rc\"1\"\\n\n+build".to_owned()),
            },
        ),
    ];

    for (meta, metadata) in &metadata_cases {
        for status in [200u16, 404, 422] {
            for with_ve in [false, true] {
                let hoist_from = with_ve.then(|| {
                    let items = validation_items();
                    serde_json::to_vec(&serde_json::json!({ "errors": items })).expect("JSON")
                });
                let mut hand = Vec::new();
                assert!(
                    write_wire_header_into(
                        &mut hand,
                        status,
                        &headers,
                        metadata,
                        hoist_from.as_deref(),
                    ),
                    "header fits u32 (meta={meta}, status={status}, with_ve={with_ve})"
                );

                let serde_view = WireResponseHeader {
                    v: WIRE_VERSION,
                    status,
                    headers: &WireHeaders(&headers),
                    metadata,
                    validation_errors: with_ve.then(validation_items),
                };
                let serde_bytes = serde_json::to_vec(&serde_view).expect("serde serialize");

                assert_eq!(
                    &hand[4..],
                    serde_bytes.as_slice(),
                    "Vec-path byte drift (meta={meta}, status={status}, with_ve={with_ve})"
                );
                // Length prefix must equal the JSON byte length.
                assert_eq!(
                    u32::from_be_bytes(hand[..4].try_into().unwrap()) as usize,
                    serde_bytes.len()
                );
            }

            // Slice path (always None validation_errors): hand vs serde.
            let mut hand_slice = vec![0u8; 4096];
            let n_hand = write_wire_header_into_slice(&mut hand_slice, status, &headers, metadata);
            let mut serde_slice = vec![0u8; 4096];
            let n_serde =
                write_wire_header_into_slice_serde(&mut serde_slice, status, &headers, metadata);
            assert_eq!(
                n_hand, n_serde,
                "slice length drift (meta={meta}, status={status})"
            );
            assert_eq!(
                &hand_slice[..n_hand],
                &serde_slice[..n_serde],
                "slice-path byte drift (meta={meta}, status={status})"
            );
        }
    }
}

/// Header values with `obs-text` bytes used to render as `""` (silently
/// dropping e.g. a UTF-8 `Content-Disposition` filename).  Under the Latin-1
/// contract every byte becomes the `char` with the same code point, so the
/// Java side's ISO-8859-1 `addHeader` restores the exact raw bytes.  ASCII
/// values stay byte-identical.
#[test]
fn non_ascii_header_values_render_as_latin1_chars() {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_DISPOSITION,
        http::HeaderValue::from_bytes("attachment; filename=\"résumé.pdf\"".as_bytes()).unwrap(),
    );
    headers.append("x-raw", http::HeaderValue::from_bytes(b"\xe9\x80").unwrap());
    headers.append("x-raw", http::HeaderValue::from_static("ascii"));
    let mut out = Vec::new();
    assert!(write_wire_header_into(
        &mut out,
        200,
        &headers,
        &ResponseMetadata::current(),
        None,
    ));
    let parsed: serde_json::Value = serde_json::from_slice(&out[4..]).unwrap();
    let disposition = parsed["headers"]["content-disposition"].as_str().unwrap();
    assert_eq!(
        disposition,
        "attachment; filename=\"r\u{c3}\u{a9}sum\u{c3}\u{a9}.pdf\""
    );
    let latin1: Vec<u8> = disposition
        .chars()
        .map(|c| u8::try_from(c).unwrap())
        .collect();
    assert_eq!(latin1, "attachment; filename=\"résumé.pdf\"".as_bytes());
    assert_eq!(
        parsed["headers"]["x-raw"],
        serde_json::json!(["\u{e9}\u{80}", "ascii"])
    );

    let mut slice = vec![0u8; 512];
    let n = write_wire_header_into_slice(&mut slice, 200, &headers, &ResponseMetadata::current());
    assert_eq!(&slice[4..n], &out[4..]);
}

/// Byte-identity for the TINY-header responses in `write_headers`
/// (0 headers → `{}`; exactly 1 distinct name; several single-valued ones;
/// header NAME written without the escape scan).  The multi-header
/// `hand_serialize_matches_serde_serialize` test only exercises a MIXED map
/// (it always contains a repeated `set-cookie`), so this locks 0 /
/// 1-single-value / 1-repeated-value / 3-all-single maps against `serde_json`
/// on BOTH the `Vec` and slice paths.
#[test]
fn hand_serialize_matches_serde_for_tiny_header_maps() {
    use http::{HeaderMap, HeaderName, HeaderValue};

    let empty = HeaderMap::new();

    let mut one = HeaderMap::new();
    one.insert("content-type", HeaderValue::from_static("application/json"));

    let mut one_repeated = HeaderMap::new();
    let cookie = HeaderName::from_static("set-cookie");
    one_repeated.append(cookie.clone(), HeaderValue::from_static("a=1"));
    one_repeated.append(cookie, HeaderValue::from_static("b=2; Path=/"));

    // Three distinct names, every one single-valued.  Inserted
    // out of byte order (`x-…` before `content-…`) so the sort is observable,
    // and one value carries an escape + one is non-UTF-8 (Latin-1, one char
    // per byte).
    let mut three_single = HeaderMap::new();
    three_single.insert("x-quote", HeaderValue::from_bytes(b"a\"b").unwrap());
    three_single.insert("content-type", HeaderValue::from_static("application/json"));
    three_single.insert("x-binary", HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap());

    let metadata = ResponseMetadata::current();

    for (label, headers) in [
        ("0-header", &empty),
        ("1-header-single", &one),
        ("1-header-repeated", &one_repeated),
        ("3-header-all-single", &three_single),
    ] {
        for status in [200u16, 204, 404] {
            let mut hand = Vec::new();
            assert!(
                write_wire_header_into(&mut hand, status, headers, &metadata, None),
                "header fits ({label}, status={status})"
            );
            let serde_view = WireResponseHeader {
                v: WIRE_VERSION,
                status,
                headers: &WireHeaders(headers),
                metadata: &metadata,
                validation_errors: None::<Vec<ValidationErrorItem>>,
            };
            let serde_bytes = serde_json::to_vec(&serde_view).expect("serde serialize");
            assert_eq!(
                &hand[4..],
                serde_bytes.as_slice(),
                "Vec-path byte drift ({label}, status={status})"
            );

            let mut hand_slice = vec![0u8; 1024];
            let n_hand = write_wire_header_into_slice(&mut hand_slice, status, headers, &metadata);
            let mut serde_slice = vec![0u8; 1024];
            let n_serde =
                write_wire_header_into_slice_serde(&mut serde_slice, status, headers, &metadata);
            assert_eq!(
                n_hand, n_serde,
                "slice length drift ({label}, status={status})"
            );
            assert_eq!(
                &hand_slice[..n_hand],
                &serde_slice[..n_serde],
                "slice-path byte drift ({label}, status={status})"
            );
        }
    }
}

/// Byte-identity for the **heap fallback** of `write_headers`
/// (`header_write.rs`: more than `STACK_CAP` values).  Names are zero-padded and inserted in DESCENDING
/// order, so insertion order is the exact reverse of the sorted output the
/// wire requires — a dropped or reversed sort cannot pass.
#[test]
fn hand_serialize_matches_serde_for_heap_fallback_header_maps() {
    use http::{HeaderMap, HeaderName, HeaderValue};

    // 40 distinct names > STACK_CAP (32), each single-valued.  Two
    // values are deliberately non-trivial (an escape and a non-UTF-8 payload
    // rendered Latin-1, one char per byte).
    let mut heap_all_single = HeaderMap::new();
    for i in (0..40u32).rev() {
        let name = HeaderName::from_bytes(format!("x-h{i:02}").as_bytes()).expect("valid name");
        let value = match i {
            7 => HeaderValue::from_bytes(b"a\"b\\c").expect("valid value"),
            13 => HeaderValue::from_bytes(&[0xFF, 0xFE]).expect("valid value"),
            _ => HeaderValue::from_bytes(format!("v{i:02}").as_bytes()).expect("valid value"),
        };
        heap_all_single.insert(name, value);
    }

    // Same map plus a twice-appended `set-cookie`: 41 names / 42 values.
    let mut heap_mixed = heap_all_single.clone();
    let cookie = HeaderName::from_static("set-cookie");
    heap_mixed.append(cookie.clone(), HeaderValue::from_static("a=1"));
    heap_mixed.append(cookie, HeaderValue::from_static("b=2; Path=/"));

    let metadata = ResponseMetadata::current();

    for (label, headers) in [
        ("40-header-all-single", &heap_all_single),
        ("41-header-mixed", &heap_mixed),
    ] {
        assert!(
            headers.keys_len() > super::STACK_CAP,
            "{label} must exceed STACK_CAP to reach the heap fallback"
        );
        for status in [200u16, 404] {
            let mut hand = Vec::new();
            assert!(
                write_wire_header_into(&mut hand, status, headers, &metadata, None),
                "header fits ({label}, status={status})"
            );
            let serde_view = WireResponseHeader {
                v: WIRE_VERSION,
                status,
                headers: &WireHeaders(headers),
                metadata: &metadata,
                validation_errors: None::<Vec<ValidationErrorItem>>,
            };
            let serde_bytes = serde_json::to_vec(&serde_view).expect("serde serialize");
            assert_eq!(
                &hand[4..],
                serde_bytes.as_slice(),
                "Vec-path byte drift ({label}, status={status})"
            );

            let mut hand_slice = vec![0u8; 8192];
            let n_hand = write_wire_header_into_slice(&mut hand_slice, status, headers, &metadata);
            let mut serde_slice = vec![0u8; 8192];
            let n_serde =
                write_wire_header_into_slice_serde(&mut serde_slice, status, headers, &metadata);
            assert_eq!(
                n_hand, n_serde,
                "slice length drift ({label}, status={status})"
            );
            assert_eq!(
                &hand_slice[..n_hand],
                &serde_slice[..n_serde],
                "slice-path byte drift ({label}, status={status})"
            );
        }
    }
}

// ── optional connection fields + panicked metadata ──

#[test]
fn connection_info_reads_the_optional_wire_fields() {
    let header = parse_wire_header(
        br#"{"v":1,"method":"GET","path":"/p","remote_addr":"192.0.2.7:4321","scheme":"https"}"#,
    )
    .expect("valid header");
    let info = header.connection_info();
    assert_eq!(info.remote_addr, Some("192.0.2.7:4321".parse().unwrap()));
    assert_eq!(info.scheme, Some(http::uri::Scheme::HTTPS));

    let bare = parse_wire_header(br#"{"v":1,"method":"GET","path":"/p"}"#).expect("valid");
    assert_eq!(
        bare.connection_info(),
        crate::internal::ConnectionInfo::default()
    );
}

/// `error_wire` is public: a status that is not a three-digit HTTP status
/// would otherwise serialize as invalid JSON (`"status":042`), so it is
/// answered as `500`; valid statuses pass through.
#[rstest::rstest]
#[case(0, 500)]
#[case(42, 500)]
#[case(99, 500)]
#[case(100, 100)]
#[case(404, 404)]
#[case(999, 999)]
#[case(1000, 500)]
#[case(u16::MAX, 500)]
fn error_wire_answers_500_for_a_non_http_status(#[case] status: u16, #[case] expected: u16) {
    let wire = crate::wire::error_wire(status, "x");
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).expect("valid JSON");
    assert_eq!(header["status"], expected);
}

/// The error wires are one constant header around their status: exactly what
/// the general writer produces for the same parts, plus the metadata flag, in
/// one allocation of that size.
#[rstest::rstest]
#[case::plain(crate::wire::error_wire(404, "é"), 404, "")]
#[case::untraced(crate::wire::error_wire_untraced(503, "é"), 503, "")]
#[case::panicked(crate::wire::panic_error_wire("é"), 500, r#","panicked":"true""#)]
#[case::handler_ran(
    crate::wire::handler_ran_error_wire(507, "é"),
    507,
    r#","handler_ran":"true""#
)]
fn error_wires_equal_the_general_writer(
    #[case] wire: Vec<u8>,
    #[case] status: u16,
    #[case] flag: &str,
) {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    let general = build_wire_header_bytes(status, &headers, &ResponseMetadata::current());
    let mut json = String::from_utf8(general[4..].to_vec()).expect("UTF-8");
    json.insert_str(json.len() - 2, flag);
    let mut expected = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
    expected.extend_from_slice(json.as_bytes());
    expected.extend_from_slice("é".as_bytes());
    assert_eq!(wire, expected);
    assert_eq!(wire.capacity(), wire.len(), "allocated to the byte");
}

/// A download with a non-ASCII or quoted file name: the header JSON is longer
/// than the header itself, and the room reserved for it has to say so, or the
/// body that follows makes the `Vec` grow to twice its size.
#[test]
fn header_reservation_counts_what_escaping_adds() {
    let mut headers = http::HeaderMap::new();
    headers.insert("content-type", "application/pdf".parse().unwrap());
    headers.insert(
        "content-disposition",
        http::HeaderValue::from_bytes("attachment; filename=\"분기 보고서.pdf\"".as_bytes())
            .unwrap(),
    );
    headers.append("set-cookie", "a=\"1\"".parse().unwrap());
    headers.append("set-cookie", "b=2".parse().unwrap());
    headers.append("set-cookie", "c=3".parse().unwrap());
    let metadata = ResponseMetadata::current();
    let wire = build_wire_header_bytes(200, &headers, &metadata);
    assert_eq!(
        header_capacity_with_floor(&headers, &metadata),
        wire.len() - 4
    );
    assert_eq!(wire.capacity(), wire.len(), "allocated to the byte");
}

/// The header of a streamed response is lent from the stack up to 1 KiB, and
/// owned past it: the same bytes either way.
#[test]
fn a_wire_header_is_lent_up_to_the_stack_buffer() {
    let metadata = ResponseMetadata::current();
    let header = |value: &str| {
        let mut headers = http::HeaderMap::new();
        headers.insert("x-filler", value.parse().unwrap());
        headers
    };
    let left = 1024 - build_wire_header_bytes(200, &header(""), &metadata).len();
    for (value, lent) in [
        (String::new(), true),
        ("a".repeat(left), true),
        ("a".repeat(left + 1), false),
        // Short enough but for the escapes: a quote takes two bytes.
        ("\"".repeat(left / 2), true),
        ("\"".repeat(left / 2 + 1), false),
    ] {
        let headers = header(&value);
        let mut taken = Vec::new();
        with_wire_header(200, &headers, &metadata, |header| {
            assert_eq!(matches!(header, Cow::Borrowed(_)), lent, "{value}");
            taken.push(header.into_owned());
        });
        assert_eq!(taken, [build_wire_header_bytes(200, &headers, &metadata)]);
    }
}

/// A validation response is written into one allocation of its final size.
#[test]
fn a_hoisted_422_is_allocated_to_the_byte() {
    let mut headers = http::HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    let body = bytes::Bytes::from_static(
        br#"{"errors":[{"path":"age","message":"greater than 120"},{"path":"name","message":"empty"}]}"#,
    );
    let wire = to_wire_bytes((422, headers, body.clone(), ResponseMetadata::current()));
    assert!(wire.ends_with(&body));
    assert_eq!(wire.capacity(), wire.len());
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).expect("valid JSON");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("valid JSON");
    assert_eq!(header["validation_errors"], body["errors"]);
}
