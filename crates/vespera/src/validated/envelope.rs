//! The `422` envelope of [`super::Validated`]: inner-extractor rejections and
//! `garde` reports rendered as `{"errors":[{"message","path"}]}`.

use ::axum::{
    http::{HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use ::serde::{Serialize, Serializer, ser::SerializeStruct};
use std::any::Any;
use std::fmt::Display;

/// Turn an inner-extractor rejection into the response `Validated` returns.
///
/// Input that is well-formed but does not deserialize into the target type is
/// a *validation* failure of the same kind as a `garde` rule violation, so it
/// is reported through the SAME `422` `{"errors":[{"message","path"}]}`
/// envelope (the JNI bridge hoists exactly this shape):
///
/// * `Json` — `JsonDataError` (wrong type / missing field; axum: 422 text)
/// * `Form` — `FailedToDeserializeForm` / `FailedToDeserializeFormBody`
/// * `Query` — `FailedToDeserializeQueryString`
/// * `Path` — per-parameter parse / deserialize errors
///
/// `path` is the serde field path (`user.tags[1]` style, `""` at the root).
/// A value under an empty map key is reported with the empty path too (the
/// root's spelling, so `path` alone cannot tell it from a root error); a
/// field missing under that key is reported as `.field`.
/// Everything else — JSON syntax errors (400), a missing/unsupported
/// `Content-Type` (415), body-limit errors, server-side `Path` misuse (500),
/// custom extractors — passes through unchanged.
pub(super) fn rejection_response<R>(rejection: R) -> Response
where
    R: IntoResponse + 'static,
{
    let Some(body) = deserialize_error_body(&rejection) else {
        return rejection.into_response();
    };
    unprocessable(body)
}

/// The envelope of a rejection that is a deserialize error, else `None`.
fn deserialize_error_body(rejection: &dyn Any) -> Option<Vec<u8>> {
    use ::axum::extract::{
        path::ErrorKind,
        rejection::{FormRejection, JsonRejection, PathRejection, QueryRejection},
    };

    if let Some(json) = rejection.downcast_ref::<JsonRejection>() {
        return match json {
            JsonRejection::JsonDataError(error) => {
                Some(serde_error_body(error, &|| error.body_text()))
            }
            _ => None,
        };
    }
    if let Some(form) = rejection.downcast_ref::<FormRejection>() {
        return match form {
            FormRejection::FailedToDeserializeForm(error) => {
                Some(serde_error_body(error, &|| error.body_text()))
            }
            FormRejection::FailedToDeserializeFormBody(error) => {
                Some(serde_error_body(error, &|| error.body_text()))
            }
            _ => None,
        };
    }
    if let Some(QueryRejection::FailedToDeserializeQueryString(error)) =
        rejection.downcast_ref::<QueryRejection>()
    {
        return Some(serde_error_body(error, &|| error.body_text()));
    }
    let Some(PathRejection::FailedToDeserializePathParams(error)) =
        rejection.downcast_ref::<PathRejection>()
    else {
        return None;
    };
    let kind = error.kind();
    let path: &dyn Display = match kind {
        ErrorKind::ParseErrorAtKey { key, .. }
        | ErrorKind::InvalidUtf8InPathParam { key }
        | ErrorKind::DeserializeError { key, .. } => key,
        ErrorKind::ParseErrorAtIndex { index, .. } => index,
        ErrorKind::ParseError { .. } | ErrorKind::Message(_) => &"",
        // Route/extractor mismatches are server bugs (500): pass through.
        _ => return None,
    };
    Some(one_error_body(kind, path))
}

/// Longest envelope `message` or `path` kept verbatim (in characters).  axum
/// (`Cannot parse \`<value>\``) and serde (`invalid type: string "<value>"`)
/// echo the client's value inside the message, and serde_path_to_error records
/// map keys in the path, so a huge segment would otherwise make the `422` body
/// arbitrarily large (and past the wire hoist cap).  Multipart bounds its
/// reflected values the same way (`MAX_REFLECTED_VALUE_CHARS`).
const MAX_ENVELOPE_MESSAGE_CHARS: usize = 256;

/// How serde starts a missing-field message, up to the field's name.
const MISSING_FIELD: &str = "missing field `";

/// Takes down a message only when it reports a missing field.
///
/// Every other message is refused at its first piece (serde writes its text as
/// one), so asking costs no allocation.
#[derive(Default)]
struct MissingFieldMessage(String);

impl std::fmt::Write for MissingFieldMessage {
    fn write_str(&mut self, piece: &str) -> std::fmt::Result {
        if self.0.is_empty() {
            if !piece.starts_with(MISSING_FIELD) {
                return Err(std::fmt::Error);
            }
            // The usual message with its location, without growing.
            self.0.reserve(96);
        }
        self.0.push_str(piece);
        Ok(())
    }
}

/// The field name in a serde `missing field `name`` message.  A name may hold
/// backticks (`#[serde(rename = "a`b")]`), so it runs to the LAST backtick
/// before serde_json's ` at line L column C` suffix, not the first one.
fn missing_field_name(message: &str) -> Option<&str> {
    let rest = message.strip_prefix(MISSING_FIELD)?;
    let body = match rest.rfind(" at line ") {
        Some(at) if is_line_column(&rest[at + " at line ".len()..]) => &rest[..at],
        _ => rest,
    };
    body.strip_suffix('`')
}

/// `L column C` (both decimal), the location serde_json appends to a data error.
fn is_line_column(location: &str) -> bool {
    location
        .split_once(" column ")
        .is_some_and(|(line, column)| {
            [line, column]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// The envelope of axum's `serde_path_to_error`-backed deserialization
/// rejections: the serde path and message found in the source chain, else the
/// rejection's own text (`fallback`) at the root.
fn serde_error_body(error: &dyn std::error::Error, fallback: &dyn Fn() -> String) -> Vec<u8> {
    type JsonPathError = ::serde_path_to_error::Error<::serde_json::Error>;
    type UrlencodedPathError = ::serde_path_to_error::Error<::serde::de::value::Error>;

    let mut source = error.source();
    while let Some(current) = source {
        if let Some(inner) = current.downcast_ref::<JsonPathError>() {
            return tracked_error_body(inner.path(), inner.inner());
        }
        if let Some(inner) = current.downcast_ref::<UrlencodedPathError>() {
            return tracked_error_body(inner.path(), inner.inner());
        }
        source = current.source();
    }
    one_error_body(&fallback(), &"")
}

/// The envelope of one serde error `message` at `path`.
fn tracked_error_body(path: &::serde_path_to_error::Path, message: &dyn Display) -> Vec<u8> {
    // The root is read from the segments, not the rendered text: a map key
    // or renamed field spelled `.` / `?` renders like the root (`.`) or
    // an untracked position (`?`).
    let mut segments = path.iter();
    let root = matches!(
        (segments.next(), segments.next()),
        (None, _) | (Some(::serde_path_to_error::Segment::Unknown), None)
    );
    let path: &dyn Display = if root { &"" } else { path };
    // serde reports `missing field `x`` at the PARENT path; point at the field.
    let mut missing = MissingFieldMessage::default();
    let _ = std::fmt::Write::write_fmt(&mut missing, format_args!("{message}"));
    match missing_field_name(&missing.0) {
        // The separator follows `root` too: a value under an empty map key
        // renders as "" (like the root), yet a field under it still needs `.`.
        Some(field) if root => one_error_body(message, &field),
        Some(field) => one_error_body(message, &format_args!("{path}.{field}")),
        None => one_error_body(message, path),
    }
}

/// `{"errors":[{"message":..,"path":..}]}` with one entry, both texts written
/// straight into the body (bounded, see [`Bounded`]).
fn one_error_body(message: &dyn Display, path: &dyn Display) -> Vec<u8> {
    struct OneError<'a>(&'a dyn Display, &'a dyn Display);

    impl Serialize for OneError<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut error = serializer.serialize_struct("ValidationError", 2)?;
            // Same field order as the `garde` report serializer below.
            error.serialize_field("message", &Bounded(self.0))?;
            error.serialize_field("path", &Bounded(self.1))?;
            error.end()
        }
    }

    // A serde message quotes the value, what was expected and the location.
    envelope_body(&[OneError(message, path)], 160)
}

/// `{"errors":<errors>}`, serialized into a buffer that starts at `capacity`.
///
/// Straight to bytes: skips the UTF-8 re-validation that `to_string` performs
/// over the same output, and the body is handed to axum as raw bytes.
fn envelope_body(errors: &impl Serialize, capacity: usize) -> Vec<u8> {
    struct Envelope<'a, E>(&'a E);

    impl<E: Serialize> Serialize for Envelope<'_, E> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut envelope = serializer.serialize_struct("ValidationEnvelope", 1)?;
            envelope.serialize_field("errors", self.0)?;
            envelope.end()
        }
    }

    let mut body = Vec::with_capacity(capacity);
    ::serde_json::to_writer(&mut body, &Envelope(errors))
        .unwrap_or_else(|_| body = FALLBACK_VALIDATION_ENVELOPE.to_vec());
    body
}

/// `422` + `application/json` with an envelope `body`.
fn unprocessable(body: Vec<u8>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body,
    )
        .into_response()
}

/// Serializes the `Display` of `T` cut to its first
/// [`MAX_ENVELOPE_MESSAGE_CHARS`] characters, then `... (truncated)` when there
/// were more. Streamed through `collect_str`, so no `String` is built.
struct Bounded<T>(T);

/// The writer behind [`Bounded`]: forwards at most `left` characters to
/// `out` and records whether anything was cut.
struct Cut<'a, 'b> {
    out: &'a mut std::fmt::Formatter<'b>,
    left: usize,
    truncated: bool,
}

impl std::fmt::Write for Cut<'_, '_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        // A cut zeroes `left`: the first character of any later piece
        // (garde writes a path one component at a time) then meets
        // `seen == left` and writes an empty prefix.
        let mut seen = 0;
        for (byte_idx, _) in s.char_indices() {
            if seen == self.left {
                self.left = 0;
                self.truncated = true;
                return self.out.write_str(&s[..byte_idx]);
            }
            seen += 1;
        }
        self.left -= seen;
        self.out.write_str(s)
    }
}

impl<T: Display> Display for Bounded<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut cut = Cut {
            out: f,
            left: MAX_ENVELOPE_MESSAGE_CHARS,
            truncated: false,
        };
        std::fmt::Write::write_fmt(&mut cut, format_args!("{}", self.0))?;
        if cut.truncated {
            cut.out.write_str("... (truncated)")?;
        }
        Ok(())
    }
}

impl<T: Display> Serialize for Bounded<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Minimal 422 envelope emitted when serializing the real report fails.
///
/// Serializing the envelope is infallible in practice (no I/O, string keys),
/// but rendering a rejection is a request-time boundary, so the failure path
/// emits a valid envelope instead of panicking. The field order MUST stay
/// `message` then `path` to match the real serializer, so even this fallback
/// honours the snapshot-locked envelope shape.
const FALLBACK_VALIDATION_ENVELOPE: &[u8] =
    br#"{"errors":[{"message":"request validation failed","path":""}]}"#;

/// Build the canonical `422 Unprocessable Entity` response from a
/// [`garde::Report`].
///
/// Body shape:
/// ```json
/// { "errors": [ { "message": "...", "path": "field.name" } ] }
/// ```
///
/// Field order inside each error object is `message` then `path` —
/// matching the alphabetical order produced by the previous
/// `serde_json::json!` implementation (which used a `BTreeMap` backend).
/// The envelope shape is a public contract locked by snapshot tests and
/// the JNI wire header hoisting logic in `vespera_inprocess`.
pub(super) fn build_validation_response(report: &::garde::Report) -> Response {
    unprocessable(validation_error_body(report))
}

/// The `422` envelope body [`build_validation_response`] sends for `report`.
///
/// Public + `#[doc(hidden)]` (re-exported as
/// `vespera::__validation::validation_error_body`, not API) so
/// `benches/validation.rs` times this very serializer, not a mirror of it.
#[doc(hidden)]
#[must_use]
pub fn validation_error_body(report: &::garde::Report) -> Vec<u8> {
    struct ValidationErrors<'a>(&'a ::garde::Report);

    impl Serialize for ValidationErrors<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(
                self.0
                    .iter()
                    .map(|(path, err)| ValidationError { path, err }),
            )
        }
    }

    struct ValidationError<'a> {
        path: &'a ::garde::Path,
        err: &'a ::garde::Error,
    }

    impl Serialize for ValidationError<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut error = serializer.serialize_struct("ValidationError", 2)?;
            // Keep field order byte-identical to the snapshot-locked envelope.
            // Bounded like the serde side: a long `#[schema(dive)]` map key
            // reaches the garde path verbatim and would otherwise push the
            // 422 body past the wire hoist cap.
            error.serialize_field("message", &Bounded(self.err.message()))?;
            error.serialize_field("path", &Bounded(self.path))?;
            error.end()
        }
    }

    // Sized for the typical entry (`{"message":"...","path":"..."}` is ~40-70
    // bytes) so a usual report serializes without reallocating, where
    // `serde_json::to_vec`'s fixed 128-byte start grows 2-3 times for 5-10
    // errors.
    let capacity = report.iter().count().saturating_mul(64).saturating_add(16);
    envelope_body(&ValidationErrors(report), capacity)
}

#[cfg(test)]
mod tests {
    use super::{Bounded, FALLBACK_VALIDATION_ENVELOPE, serde_error_body};

    /// The `message` and `path` of an envelope's first error.
    struct Entry {
        message: String,
        path: String,
    }

    fn entry(body: &[u8]) -> Entry {
        let body: serde_json::Value =
            serde_json::from_slice(body).expect("the 422 body must be valid JSON");
        let text = |key: &str| {
            body["errors"][0][key]
                .as_str()
                .expect("a string")
                .to_owned()
        };
        Entry {
            message: text("message"),
            path: text("path"),
        }
    }

    /// The entry of a rejection that carries a serde path error (its own text,
    /// the fallback, is then never asked for).
    fn serde_entry(error: &dyn std::error::Error) -> Entry {
        entry(&serde_error_body(error, &|| {
            unreachable!("a path error is found")
        }))
    }

    /// A rejection whose source chain carries no `serde_path_to_error` error
    /// (every axum extractor wraps one today, so this guards against axum
    /// changing that) reports the rejection's own text at the root path.
    #[test]
    fn serde_error_without_path_source_falls_back_to_root_entry() {
        let error = std::io::Error::other("opaque rejection");
        let entry = entry(&serde_error_body(&error, &|| "fallback text".to_owned()));
        assert_eq!(entry.message, "fallback text");
        assert_eq!(entry.path, "");
    }

    /// The `serde_path_to_error` source axum's Json / Query rejections carry.
    #[derive(Debug)]
    struct PathRejection(serde_path_to_error::Error<serde_json::Error>);

    impl std::fmt::Display for PathRejection {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("rejected")
        }
    }

    impl std::error::Error for PathRejection {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[derive(Debug, serde::Deserialize)]
    struct BacktickField {
        #[serde(rename = "a`b")]
        _x: u32,
    }

    /// A field whose serde name holds a backtick: serde reports it as
    /// ``missing field `a`b` `` and the path must name the whole field.
    #[test]
    fn missing_field_with_backtick_in_its_name_keeps_the_whole_name() {
        let mut de = serde_json::Deserializer::from_str("{}");
        let error = serde_path_to_error::deserialize::<_, BacktickField>(&mut de)
            .expect_err("`a`b` is missing");
        let rejection = PathRejection(error);
        assert_eq!(rejection.to_string(), "rejected");
        let entry = serde_entry(&rejection);
        assert_eq!(entry.path, "a`b");
        assert!(
            entry.message.starts_with("missing field `a`b`"),
            "{}",
            entry.message
        );
    }

    #[test]
    fn missing_field_name_runs_to_the_last_backtick_before_the_location() {
        assert_eq!(
            super::missing_field_name("missing field `a`b` at line 1 column 2"),
            Some("a`b")
        );
        assert_eq!(
            super::missing_field_name("missing field `plain`"),
            Some("plain")
        );
        // A name that itself looks like a location is not cut there.
        assert_eq!(
            super::missing_field_name("missing field `a at line x`"),
            Some("a at line x")
        );
        assert_eq!(super::missing_field_name("invalid type: string"), None);
    }

    #[test]
    fn fallback_envelope_matches_the_snapshot_locked_shape() {
        let parsed: serde_json::Value = serde_json::from_slice(FALLBACK_VALIDATION_ENVELOPE)
            .expect("the fallback envelope must be valid JSON");
        let errors = parsed["errors"]
            .as_array()
            .expect("the fallback envelope must carry an `errors` array");

        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["message"], "request validation failed");
        assert_eq!(errors[0]["path"], "");

        // The real serializer emits `message` before `path`; the fallback has to
        // agree or it drifts from the byte shape locked by the 422 snapshots.
        let text = std::str::from_utf8(FALLBACK_VALIDATION_ENVELOPE).expect("UTF-8");
        assert!(
            text.find(r#""message""#) < text.find(r#""path""#),
            "fallback field order drifted: {text}"
        );
    }

    /// Short messages pass through untouched, up to exactly the bound; one
    /// character more is cut and marked, on a character boundary.
    #[test]
    fn envelope_messages_are_bounded_at_the_character_limit() {
        let at_limit = "é".repeat(super::MAX_ENVELOPE_MESSAGE_CHARS);
        assert_eq!(Bounded(&at_limit).to_string(), at_limit);

        let over = format!("{at_limit}x");
        let bounded = Bounded(over).to_string();
        assert_eq!(bounded, format!("{at_limit}... (truncated)"));
    }

    /// A reflected value far past the bound (axum echoes the whole segment)
    /// is cut by `Bounded` (every envelope text goes through it), so the
    /// message stays small.
    #[test]
    fn bounded_cuts_an_oversized_reflected_value() {
        let value = "a".repeat(70_000);
        let bounded = Bounded(format!("Cannot parse `{value}` to a `u32`")).to_string();
        assert!(
            bounded.len() < 512,
            "bounded message is {} bytes",
            bounded.len()
        );
        assert!(bounded.ends_with("... (truncated)"));
    }

    /// Wraps a path error the way axum's rejections do: `serde_error_body`
    /// finds the `serde_path_to_error` error by walking the source chain.
    #[derive(Debug)]
    struct Wrapped(serde_path_to_error::Error<serde_json::Error>);

    impl std::fmt::Display for Wrapped {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "wrapped: {}", self.0)
        }
    }

    impl std::error::Error for Wrapped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    /// serde_path_to_error records a map key verbatim in the path, so an
    /// oversized key used to be echoed whole in the envelope `path`.
    #[test]
    fn an_oversized_map_key_is_cut_in_the_envelope_path() {
        let key = "k".repeat(70_000);
        let body = format!(r#"{{"{key}":"not-a-number"}}"#);
        let mut de = serde_json::Deserializer::from_str(&body);
        let error =
            serde_path_to_error::deserialize::<_, std::collections::BTreeMap<String, u32>>(&mut de)
                .expect_err("a string value must not deserialize as u32");
        let wrapped = Wrapped(error);
        assert!(wrapped.to_string().contains("invalid type"), "{wrapped}");
        let entry = serde_entry(&wrapped);
        assert!(entry.path.len() < 512, "path is {} bytes", entry.path.len());
        assert!(entry.path.ends_with("... (truncated)"));
    }

    /// A root key spelled `.` or `?` renders like the root / an untracked
    /// position; it is still reported as its own path, while a real root
    /// error keeps the empty path.
    #[test]
    fn a_root_key_spelled_like_the_root_keeps_its_path() {
        for key in [".", "?"] {
            let body = format!(r#"{{"{key}":"not-a-number"}}"#);
            let mut de = serde_json::Deserializer::from_str(&body);
            let error = serde_path_to_error::deserialize::<
                _,
                std::collections::BTreeMap<String, u32>,
            >(&mut de)
            .expect_err("a string value must not deserialize as u32");
            assert_eq!(serde_entry(&Wrapped(error)).path, key);
        }
        let mut de = serde_json::Deserializer::from_str("[]");
        let error =
            serde_path_to_error::deserialize::<_, std::collections::BTreeMap<String, u32>>(&mut de)
                .expect_err("an array is not a map");
        assert_eq!(serde_entry(&Wrapped(error)).path, "");
    }

    /// A value under an empty map key renders as `""`, the root's spelling, so
    /// its own error keeps that path.
    #[test]
    fn a_value_under_an_empty_map_key_keeps_the_root_spelling() {
        let mut de = serde_json::Deserializer::from_str(r#"{"":"x"}"#);
        let error =
            serde_path_to_error::deserialize::<_, std::collections::BTreeMap<String, u32>>(&mut de)
                .expect_err("a string value must not deserialize as u32");
        assert_eq!(serde_entry(&Wrapped(error)).path, "");
    }

    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code, reason = "only the missing-field error is exercised")]
    struct NeedsA {
        a: u32,
    }

    /// A field missing under an empty map key is the parent's error, and the
    /// field must keep its `.` separator (`.a`). Before the fix the separator
    /// was dropped and the path read `a`, the same as a top-level field `a`.
    #[test]
    fn a_field_missing_under_an_empty_map_key_keeps_its_separator() {
        let mut de = serde_json::Deserializer::from_str(r#"{"":{}}"#);
        let error =
            serde_path_to_error::deserialize::<_, std::collections::BTreeMap<String, NeedsA>>(
                &mut de,
            )
            .expect_err("`a` is missing under the empty key");
        let entry = serde_entry(&Wrapped(error));
        assert_eq!(entry.path, ".a");
        assert!(
            entry.message.starts_with("missing field `a`"),
            "{}",
            entry.message
        );
    }

    /// The garde side of the envelope is bounded like the serde side: a long
    /// `#[schema(dive)]` map key reaches the garde path verbatim, and an
    /// oversized message is cut too, so the 422 body stays small.
    #[test]
    fn garde_envelope_bounds_an_oversized_path_and_message() {
        let key = "k".repeat(70_000);
        let mut report = garde::Report::new();
        report.append(
            garde::Path::new(key.clone()),
            garde::Error::new(format!("too long: {key}")),
        );
        let body = super::validation_error_body(&report);
        assert!(body.len() < 1024, "body is {} bytes", body.len());
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("the 422 body must be valid JSON");
        let entry = &parsed["errors"][0];
        assert!(
            entry["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("... (truncated)"))
        );
        assert!(
            entry["message"]
                .as_str()
                .is_some_and(|m| m.ends_with("... (truncated)"))
        );
    }

    /// garde writes a path one component at a time: a cut inside one piece
    /// ends the output, so the later pieces (`.name`) add nothing and the
    /// path is exactly what the whole text in one piece is cut to.
    #[test]
    fn garde_path_cut_in_one_piece_drops_the_later_pieces() {
        let path = garde::Path::new("k".repeat(300)).join("name");
        let expected = Bounded(path.to_string()).to_string();
        let mut report = garde::Report::new();
        report.append(path, garde::Error::new("bad"));
        let parsed: serde_json::Value =
            serde_json::from_slice(&super::validation_error_body(&report))
                .expect("the 422 body must be valid JSON");
        assert_eq!(parsed["errors"][0]["path"], expected);
        assert_eq!(expected, format!("{}... (truncated)", "k".repeat(256)));
    }
}
