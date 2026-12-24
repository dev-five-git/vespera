//! 422 validation-error hoisting: copies the errors of a JSON validation
//! envelope (`{"errors":[{"path","code"?,"message"?}]}`) from the response body
//! into the wire header's `validation_errors`, in one pass over the body and
//! without an allocation of its own.

use super::header_read::{Parser, RawText, Rejected, split_escape};
use super::header_write::write_text;

/// Upper bound on a `422` response body that is parsed to hoist validation
/// errors into the wire header.  A canonical validation envelope is at most a
/// few KiB even with many field errors; beyond this the (cold-path) hoist is
/// skipped and the body is surfaced verbatim, so a large 422 body never forces
/// a full parse.
pub const MAX_HOIST_BODY_BYTES: usize = 64 * 1024;

/// What the first hoisted error is written after.
const OPEN: &[u8] = b",\"validation_errors\":[";

/// Most bytes [`append_validation_errors`] adds beyond the length of the body
/// it reads.  The body spells at least `{"errors":[…]}` around the errors, and
/// no field takes more bytes in the header than in the body: an error keeps
/// only fields it had, each written in the shortest JSON form of its text.
/// Exact for the compact envelope the framework writes.
pub(super) const GROWTH: usize = OPEN.len() + "]".len() - "{\"errors\":[]}".len();

/// The media type of the first `content-type` value, without its parameters.
fn media_type(headers: &http::HeaderMap) -> Option<&str> {
    let value = headers.get(http::header::CONTENT_TYPE)?.to_str().ok()?;
    let media_type = value.split_once(';').map_or(value, |(head, _)| head);
    Some(media_type.trim())
}

/// Whether the body is JSON for the validation-error hoist: any
/// `application/json`, `*/json` or `*+json` media type.  Compared in place,
/// case-insensitively, on raw bytes (a value is not cut inside a character).
fn body_is_json(headers: &http::HeaderMap) -> bool {
    media_type(headers)
        .and_then(|media_type| media_type.as_bytes().last_chunk::<5>())
        .is_some_and(|suffix| {
            suffix.eq_ignore_ascii_case(b"/json") || suffix.eq_ignore_ascii_case(b"+json")
        })
}

/// Whether the response is an event stream: it may never end, and is never a
/// validation envelope.  The media type (before any `;` parameters) is exactly
/// `text/event-stream`, ASCII case-insensitive, so `text/event-streaming` is
/// none.
pub fn is_event_stream(headers: &http::HeaderMap) -> bool {
    const MEDIA_TYPE: &[u8] = b"text/event-stream";
    // Every direct write asks, so only the bytes that decide are read.
    let is_media_type = |(media, rest): (&[u8], &[u8])| {
        media.eq_ignore_ascii_case(MEDIA_TYPE)
            && matches!(rest.trim_ascii_start().first(), None | Some(b';'))
    };
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| {
            let value = value.as_bytes().trim_ascii_start();
            value.split_at_checked(MEDIA_TYPE.len())
        })
        .is_some_and(is_media_type)
}

/// The body to hoist from: `body` when `headers` declare it JSON (a media type
/// ending in `/json` or `+json`) and it is small enough to parse.
pub(super) fn hoistable<'b>(headers: &http::HeaderMap, body: &'b [u8]) -> Option<&'b [u8]> {
    (body.len() <= MAX_HOIST_BODY_BYTES && body_is_json(headers)).then_some(body)
}

/// Append `,"validation_errors":[…]` to `out` with the errors of the
/// validation envelope in `body`, or nothing when the body is not such an
/// envelope or none of its errors has a `path`.
///
/// Best effort by design — a malformed 422 body must never degrade to a 5xx,
/// and it is still surfaced verbatim:
/// - a body that is not one well-formed JSON object (invalid UTF-8 and lone
///   `\u` surrogates included, wherever they are) hoists nothing; a number is
///   only checked for its grammar, so an out-of-range one (`1e400`) is fine;
/// - the last occurrence of a repeated key wins, and a last `errors` that is
///   not an array hoists nothing;
/// - an element that is not an object or has no string `path` is skipped, and
///   a `code` / `message` that is not a string reads as absent.
pub(super) fn append_validation_errors(out: &mut Vec<u8>, body: &[u8]) {
    let start = out.len();
    let Ok(text) = std::str::from_utf8(body) else {
        return;
    };
    let mut hoist = Hoist {
        json: Parser::new(text),
        out,
        start,
    };
    if hoist.envelope().is_err() {
        hoist.out.truncate(start);
    } else if hoist.out.len() > start {
        hoist.out.push(b']');
    }
}

/// Reason of a rejected body: never reported, the hoist is only skipped.
const MALFORMED: Rejected = "malformed 422 body";

/// One [`append_validation_errors`] pass.
struct Hoist<'b, 'o> {
    /// The body, read once from front to back.
    json: Parser<'b>,
    /// The wire header, up to its last field.
    out: &'o mut Vec<u8>,
    /// Length of `out` before the first hoisted error.
    start: usize,
}

impl<'b> Hoist<'b, '_> {
    /// Read the whole body, writing the errors of each `errors` array.
    fn envelope(&mut self) -> Result<(), Rejected> {
        self.json.expect(b'{', MALFORMED)?;
        if !self.json.eat(b'}') {
            loop {
                let key = self.json.read_string()?;
                self.json.expect(b':', MALFORMED)?;
                if key == "errors" {
                    // Only the last value of a repeated key counts.
                    self.out.truncate(self.start);
                    self.errors()?;
                } else {
                    self.json.skip_value()?;
                }
                if self.json.closes(b'}', MALFORMED)? {
                    break;
                }
            }
        }
        self.json.finish(MALFORMED)
    }

    /// Read the value of an `errors` key.
    fn errors(&mut self) -> Result<(), Rejected> {
        if !self.json.eat(b'[') {
            return self.json.skip_value();
        }
        if self.json.eat(b']') {
            return Ok(());
        }
        loop {
            if self.json.eat(b'{') {
                self.error()?;
            } else {
                self.json.skip_value()?;
            }
            if self.json.closes(b']', MALFORMED)? {
                return Ok(());
            }
        }
    }

    /// Read one error object (its `{` is consumed) and write it when it has a
    /// `path`.
    fn error(&mut self) -> Result<(), Rejected> {
        let [mut path, mut code, mut message] = [None; 3];
        if !self.json.eat(b'}') {
            loop {
                let key = self.json.read_string()?;
                self.json.expect(b':', MALFORMED)?;
                match key.as_ref() {
                    "path" => path = self.text_field()?,
                    "code" => code = self.text_field()?,
                    "message" => message = self.text_field()?,
                    _ => self.json.skip_value()?,
                }
                if self.json.closes(b'}', MALFORMED)? {
                    break;
                }
            }
        }
        if let Some(path) = path {
            if self.out.len() == self.start {
                self.out.extend_from_slice(OPEN);
            } else {
                self.out.push(b',');
            }
            self.out.extend_from_slice(b"{\"path\":\"");
            self.text(path);
            if let Some(code) = code {
                self.out.extend_from_slice(b"\",\"code\":\"");
                self.text(code);
            }
            if let Some(message) = message {
                self.out.extend_from_slice(b"\",\"message\":\"");
                self.text(message);
            }
            self.out.extend_from_slice(b"\"}");
        }
        Ok(())
    }

    /// The JSON text of a string field, `None` for a value of another type.
    fn text_field(&mut self) -> Result<Option<RawText<'b>>, Rejected> {
        if self.json.peek() == Some(b'"') {
            self.json.raw_string().map(Some)
        } else {
            self.json.skip_value().map(|()| None)
        }
    }

    /// Write a string (without its quotes) in the form `serde_json` writes it.
    fn text(&mut self, raw: RawText<'_>) {
        let mut rest = raw.text;
        if raw.escaped {
            while let Some((plain, escaped, after)) = split_escape(rest) {
                self.out.extend_from_slice(plain.as_bytes());
                write_text::<_, false>(self.out, escaped.encode_utf8(&mut [0; 4]).as_bytes());
                rest = after;
            }
        }
        self.out.extend_from_slice(rest.as_bytes());
    }
}

/// Bench A/B: production 422 hoist cost, returned as the number of bytes it
/// writes.  Bench-only.
#[cfg(any(test, feature = "bench-support"))]
#[doc(hidden)]
#[must_use]
pub fn bench_hoist_new(headers: &http::HeaderMap, body: &bytes::Bytes) -> usize {
    let mut out = Vec::with_capacity(body.len() + GROWTH);
    if let Some(body) = hoistable(headers, body) {
        append_validation_errors(&mut out, body);
    }
    out.len()
}

/// Bench A/B: the same hoist through a `serde_json::Value` DOM.  Bench-only.
#[cfg(any(test, feature = "bench-support"))]
#[doc(hidden)]
#[must_use]
pub fn bench_hoist_old(headers: &http::HeaderMap, body: &bytes::Bytes) -> usize {
    let mut out = Vec::with_capacity(body.len() + GROWTH);
    if let Some(errors) =
        hoistable(headers, body).and_then(super::bench_serde::hoist_validation_errors_value)
    {
        super::bench_serde::write_validation_errors(&mut out, &errors);
    }
    out.len()
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::super::bench_serde::{
        ValidationErrorItem, hoist_validation_errors_value, write_validation_errors,
    };
    use super::*;

    fn headers(content_type: &'static str) -> http::HeaderMap {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static(content_type),
        );
        headers
    }

    /// What the hoist adds to the wire header for `body`.
    fn hoisted(body: impl AsRef<[u8]>) -> String {
        let mut out = b"head".to_vec();
        append_validation_errors(&mut out, body.as_ref());
        assert!(out.starts_with(b"head"), "what was there is kept");
        assert!(
            out.len() <= 4 + body.as_ref().len() + GROWTH,
            "{} bytes past the bound",
            out.len()
        );
        String::from_utf8(out.split_off(4)).expect("UTF-8")
    }

    /// The hoist through a `serde_json::Value` DOM, written by `serde_json`.
    fn through_value(body: &[u8]) -> String {
        let mut out = Vec::new();
        if let Some(items) = hoist_validation_errors_value(body) {
            write_validation_errors(&mut out, &items);
        }
        String::from_utf8(out).expect("UTF-8")
    }

    /// `,"validation_errors":[…]` around `items`, nothing for no item.
    fn wrapped(items: &str) -> String {
        if items.is_empty() {
            return String::new();
        }
        format!(r#","validation_errors":[{items}]"#)
    }

    /// Every shape against the `Value` walk and the literal bytes.
    #[rstest::rstest]
    #[case::fields_in_any_order(
        r#"{"errors":[{"path":"name","code":"short","message":"bad"},{"message":"m","path":"email"}]}"#,
        r#"{"path":"name","code":"short","message":"bad"},{"path":"email","message":"m"}"#
    )]
    #[case::whitespace(
        " { \"errors\" : [ { \"path\" : \"a\" , \"code\" : \"c\" } , { \"path\" : \"b\" } ] } \n",
        r#"{"path":"a","code":"c"},{"path":"b"}"#
    )]
    #[case::unknown_keys(
        r#"{"v":1,"errors":[{"extra":[1,{"path":"x"}],"path":"b"}],"trace":{"errors":[{"path":"y"}]}}"#,
        r#"{"path":"b"}"#
    )]
    // A wrong-typed field reads as absent, and never costs the other errors.
    #[case::wrong_types(
        r#"{"errors":[{"path":"b","code":123,"message":{"nested":true}},{"path":"c","code":[1,2],"message":null}]}"#,
        r#"{"path":"b"},{"path":"c"}"#
    )]
    #[case::path_not_a_string(r#"{"errors":[{"path":7,"code":"c"},{"path":null}]}"#, "")]
    #[case::no_path(r#"{"errors":[{"message":"missing path"}]}"#, "")]
    #[case::empty_path(r#"{"errors":[{"path":""}]}"#, r#"{"path":""}"#)]
    #[case::elements_that_are_no_object(
        r#"{"errors":[{"path":"email"},null,"oops",42,["path"],{}]}"#,
        r#"{"path":"email"}"#
    )]
    // Only an object is an envelope / an error: an array is never read by position.
    #[case::array_element(r#"{"errors":[["email","is invalid"]]}"#, "")]
    #[case::top_level_array(r#"[[{"path":"x"}]]"#, "")]
    #[case::no_errors_key(r#"{"other":[{"path":"x"}]}"#, "")]
    #[case::errors_null(r#"{"errors":null}"#, "")]
    #[case::errors_object(r#"{"errors":{"path":"x"}}"#, "")]
    #[case::empty_errors(r#"{"errors":[]}"#, "")]
    #[case::empty_object("{}", "")]
    #[case::empty_body("", "")]
    #[case::not_json("not json", "")]
    // The last occurrence of a repeated key wins, whatever its type.
    #[case::dup_errors(
        r#"{"errors":[{"path":"a"}],"errors":[{"path":"b"}]}"#,
        r#"{"path":"b"}"#
    )]
    #[case::dup_errors_last_empty(r#"{"errors":[{"path":"a"}],"errors":[]}"#, "")]
    #[case::dup_errors_last_wrong_type(r#"{"errors":[{"path":"a"}],"errors":1}"#, "")]
    #[case::dup_fields(
        r#"{"errors":[{"path":"a","path":"b","code":"x","code":"y","message":"m","message":1}]}"#,
        r#"{"path":"b","code":"y"}"#
    )]
    #[case::dup_path_last_wrong_type(r#"{"errors":[{"path":"a","path":1}]}"#, "")]
    // Escapes: keys are compared decoded, values written in serde_json's form.
    #[case::escaped_keys(r#"{"\u0065rrors":[{"p\u0061th":"a"}]}"#, r#"{"path":"a"}"#)]
    #[case::escaped_values(
        r#"{"errors":[{"path":"user\"name","code":"\/\u0041\u00e9\ud83d\ude00","message":"\b\f\n\r\t\\\u0001\u0022\u005c\u000a\u007f"}]}"#,
        "{\"path\":\"user\\\"name\",\"code\":\"/Aé\u{1F600}\",\"message\":\"\\b\\f\\n\\r\\t\\\\\\u0001\\\"\\\\\\n\u{7f}\"}"
    )]
    #[case::raw_utf8(r#"{"errors":[{"path":"이름"}]}"#, r#"{"path":"이름"}"#)]
    // Anything malformed anywhere drops the hoist, after errors were read too.
    #[case::trailing_text(r#"{"errors":[{"path":"a"}]}x"#, "")]
    #[case::unclosed(r#"{"errors":[{"path":"a"}]"#, "")]
    #[case::bad_unknown_value(r#"{"errors":[{"path":"a"}],"x":tru}"#, "")]
    #[case::missing_colon(r#"{"errors" [{"path":"a"}]}"#, "")]
    #[case::missing_colon_in_an_error(r#"{"errors":[{"path" "a"}]}"#, "")]
    #[case::missing_comma(r#"{"errors":[{"path":"a"} {"path":"b"}]}"#, "")]
    #[case::missing_comma_in_an_error(r#"{"errors":[{"path":"a" "code":"b"}]}"#, "")]
    #[case::lone_low_surrogate_unknown_key(r#"{"errors":[{"path":"a"}],"x":"\udc00"}"#, "")]
    #[case::lone_high_surrogate_nested_unknown(r#"{"errors":[{"path":"a","extra":"\ud800"}]}"#, "")]
    #[case::lone_surrogate_known_key(r#"{"errors":[{"path":"\udc00"}]}"#, "")]
    #[case::high_surrogate_then_text(r#"{"errors":[{"path":"a","extra":"\ud800x\udc00"}]}"#, "")]
    #[case::high_surrogate_then_another_escape(
        r#"{"errors":[{"path":"a","extra":"\ud800\n"}]}"#,
        ""
    )]
    #[case::two_high_surrogates(r#"{"errors":[{"path":"a","extra":"\ud800\ud800\udc00"}]}"#, "")]
    #[case::escaped_backslash_is_no_surrogate(
        r#"{"errors":[{"path":"a","extra":"\\ud800"}]}"#,
        r#"{"path":"a"}"#
    )]
    #[case::surrogate_pair_in_an_ignored_value(
        r#"{"errors":[{"path":"a","extra":"\ud83d\ude00"}],"x":"\ud83d\ude00"}"#,
        r#"{"path":"a"}"#
    )]
    fn hoists_like_the_value_walk(#[case] body: &str, #[case] items: &str) {
        assert_eq!(hoisted(body), wrapped(items));
        assert_eq!(hoisted(body), through_value(body.as_bytes()));
    }

    /// Invalid UTF-8 anywhere, inside an ignored value too, drops the hoist.
    #[rstest::rstest]
    #[case::ignored_value(b"{\"errors\":[{\"path\":\"a\"}],\"x\":\"\xff\"}")]
    #[case::hoisted_value(b"{\"errors\":[{\"path\":\"a\xc3\"}]}")]
    #[case::after_the_object(b"{\"errors\":[{\"path\":\"a\"}]}\xff")]
    fn invalid_utf8_hoists_nothing(#[case] body: &[u8]) {
        assert_eq!(hoisted(body), "");
        assert_eq!(through_value(body), "");
    }

    /// Regression (rounds 24 / 25): a number is never converted, so one that no
    /// `f64` holds does not cost the hoist, next to a wrong-typed field either
    /// (the `Value` walk refuses such a body).
    #[rstest::rstest]
    #[case::top_level_unknown(r#"{"errors":[{"path":"email"}],"debug":1e400}"#)]
    #[case::nested_unknown(r#"{"errors":[{"path":"email","extra":[-1e400,2]}]}"#)]
    #[case::wrong_typed_field(r#"{"errors":[{"path":"email","code":1e400}],"debug":1e400}"#)]
    fn out_of_range_numbers_do_not_block_the_hoist(#[case] body: &str) {
        assert_eq!(hoisted(body), wrapped(r#"{"path":"email"}"#));
        assert_eq!(through_value(body.as_bytes()), "");
    }

    /// The bound is exact for the compact envelope the framework writes.
    #[test]
    fn growth_is_exact_for_the_framework_envelope() {
        let body = r#"{"errors":[{"path":"age","message":"greater than 120"},{"path":"b"}]}"#;
        assert_eq!(hoisted(body).len(), body.len() + GROWTH);
    }

    #[rstest::rstest]
    #[case::json("application/json", true)]
    #[case::parameters("application/problem+json; charset=utf-8", true)]
    #[case::upper_case("APPLICATION/JSON", true)]
    #[case::any_json("text/json", true)]
    #[case::text("text/plain", false)]
    #[case::shorter_than_the_suffix("json", false)]
    #[case::other_suffix("application/jsonl", false)]
    fn only_a_json_body_is_hoistable(#[case] content_type: &'static str, #[case] json: bool) {
        let body = b"{}".as_slice();
        assert_eq!(
            hoistable(&headers(content_type), body),
            json.then_some(body)
        );
        assert_eq!(hoistable(&http::HeaderMap::new(), body), None);
    }

    /// A body past the hoist cap is surfaced verbatim, never parsed.
    #[test]
    fn an_oversized_body_is_not_hoistable() {
        let json = headers("application/json");
        let body = vec![b' '; MAX_HOIST_BODY_BYTES + 1];
        assert!(hoistable(&json, &body).is_none());
        assert!(hoistable(&json, &body[1..]).is_some(), "at the cap");
    }

    #[test]
    fn both_bench_arms_write_the_same_errors() {
        let json = headers("application/json");
        let body = bytes::Bytes::from_static(
            br#"{"errors":[{"path":"name","code":"short","message":"bad"},{"path":"email"}]}"#,
        );
        assert_eq!(bench_hoist_new(&json, &body), body.len() + GROWTH);
        assert_eq!(bench_hoist_old(&json, &body), body.len() + GROWTH);
        let text = headers("text/plain");
        assert_eq!(bench_hoist_new(&text, &body), 0);
        assert_eq!(bench_hoist_old(&text, &body), 0);
    }

    /// The writer half on its own: `serde_json`'s form for every field shape.
    #[test]
    fn value_twin_writes_what_serde_writes() {
        let items = [ValidationErrorItem {
            path: Cow::Borrowed("a"),
            code: None,
            message: Some(Cow::Borrowed("b\"")),
        }];
        let mut out = Vec::new();
        write_validation_errors(&mut out, &items);
        assert_eq!(
            out,
            br#","validation_errors":[{"path":"a","message":"b\""}]"#
        );
    }
}
