use std::borrow::Cow;

use super::aggregate::collecting;
use super::error::MAX_REFLECTED_VALUE_CHARS;
use super::*;
use axum::http::StatusCode;
use axum::response::IntoResponse;

#[test]
fn test_str_to_bool_truthy() {
    for val in &[
        "true", "True", "TRUE", "yes", "Yes", "y", "Y", "1", "on", "ON",
    ] {
        assert_eq!(str_to_bool(val), Some(true), "expected true for `{val}`");
    }
}

#[test]
fn test_str_to_bool_falsy() {
    for val in &[
        "false", "False", "FALSE", "no", "No", "n", "N", "0", "off", "OFF",
    ] {
        assert_eq!(str_to_bool(val), Some(false), "expected false for `{val}`");
    }
}

#[test]
fn test_str_to_bool_invalid() {
    for val in &["maybe", "2", "", "yep", "nah"] {
        assert_eq!(str_to_bool(val), None, "expected None for `{val}`");
    }
}

#[test]
fn test_str_to_bool_trims_surrounding_whitespace() {
    // Multipart text values can arrive with incidental surrounding whitespace
    // (e.g. a trailing newline from a client); bool must tolerate it exactly as
    // the numeric field impls do (`text.trim().parse()`), so a padded token
    // parses like the bare token instead of being rejected.
    assert_eq!(str_to_bool("  true  "), Some(true));
    assert_eq!(str_to_bool("true\n"), Some(true));
    assert_eq!(str_to_bool("\tyes\r\n"), Some(true));
    assert_eq!(str_to_bool(" false"), Some(false));
    assert_eq!(str_to_bool("off\n"), Some(false));
    // Trim only touches the ends — internal whitespace stays invalid, and a
    // whitespace-only value is still `None`.
    assert_eq!(str_to_bool("tr ue"), None);
    assert_eq!(str_to_bool("   "), None);
}

#[test]
fn field_metadata_full_headers_are_optional_by_default() {
    let metadata = FieldMetadata {
        name: Some("file".to_owned()),
        file_name: Some("data.bin".to_owned()),
        content_type: Some("application/octet-stream".to_owned()),
        headers: None,
    };

    assert!(metadata.headers().is_none());
}

#[test]
fn multipart_default_limits_can_be_reapplied_without_drift() {
    let original = default_multipart_limits();

    let previous = set_default_multipart_limits(original);

    assert_eq!(previous, original);
    assert_eq!(default_multipart_limits(), original);
}

#[test]
fn temp_file_default_limit_is_bounded_and_configurable() {
    assert_eq!(
        default_temp_file_field_limit_bytes(),
        DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES
    );
    assert_eq!(DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES, 16 * 1024 * 1024);

    let previous = set_default_temp_file_field_limit_bytes(2 * 1024 * 1024);
    assert_eq!(previous, DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES);
    assert_eq!(default_temp_file_field_limit_bytes(), 2 * 1024 * 1024);

    let restored = set_default_temp_file_field_limit_bytes(previous);
    assert_eq!(restored, 2 * 1024 * 1024);
    assert_eq!(
        default_temp_file_field_limit_bytes(),
        DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES
    );
}

#[test]
fn register_multipart_bytes_lets_custom_parsers_enforce_aggregate_cap() {
    // A custom `TryFromFieldWithState` impl that consumes a field's bytes itself
    // can now call the public `register_multipart_bytes` to participate in the
    // request-wide `max_total_bytes` cap — previously impossible (the counter was
    // private), so a single custom-parsed field could read unboundedly past the
    // configured `MultipartLimits`.
    let limits = MultipartLimits::new(10, DEFAULT_MULTIPART_MAX_FIELDS);
    let mut aggregate = Some(MultipartAggregateState::new(limits));
    let outcome = {
        let _entered = Entered::new(&mut aggregate);
        // Under the cap: two 4-byte chunks accepted (8 <= 10).
        register_multipart_bytes("custom", 4)
            .and_then(|()| register_multipart_bytes("custom", 4))
            // Crossing the cap (8 + 4 = 12 > 10) trips RequestTooLarge.
            .and_then(|()| register_multipart_bytes("custom", 4))
    };
    assert!(
        matches!(
            outcome,
            Err(TypedMultipartError::RequestTooLarge {
                limit_bytes: 10,
                ..
            })
        ),
        "custom-parser byte accounting must trip the aggregate cap, got {outcome:?}"
    );

    // Cooperative contract (mirrors `register_multipart_part`): outside the
    // extractor's task-local scope it no-ops rather than erroring, so a derived
    // parser can be unit-tested without a live request aggregate.
    assert!(register_multipart_bytes("custom", usize::MAX).is_ok());
}

/// The aggregate belongs to an extraction, not to the thread that polls it:
/// extractions polled in turns keep their own counts, one started inside a
/// field parser of another gives the thread back its count, and a parser that
/// panics leaves none behind.
#[test]
fn an_extraction_keeps_its_own_aggregate() {
    let limits = MultipartLimits::new(10, 1);
    let mut first = Some(MultipartAggregateState::new(limits));
    let mut second = Some(MultipartAggregateState::new(limits));
    for _ in 0..2 {
        for aggregate in [&mut first, &mut second] {
            let _entered = Entered::new(aggregate);
            register_multipart_bytes("a", 5).expect("ten bytes each");
        }
    }
    {
        let _outer = Entered::new(&mut first);
        {
            let _inner = Entered::new(&mut second);
            register_multipart_part().expect("the first part of the inner one");
        }
        register_multipart_part().expect("the first part of the outer one");
        register_multipart_part().expect_err("its second");
    }
    std::panic::catch_unwind(move || {
        let _entered = Entered::new(&mut second);
        set_collecting(true);
        panic!("a field parser");
    })
    .expect_err("panics");
    assert!(!collecting());
    register_multipart_bytes("a", usize::MAX).expect("no extraction, no limit");
}

/// A failed temp-file step is an `Other` error carrying the source text, and
/// a batch write that fails stops at the failing chunk.
#[test]
fn temp_file_write_failures_become_other_errors() {
    assert!(matches!(
        temp_file_error("disk full"),
        TypedMultipartError::Other { source } if source == "disk full"
    ));
    let temp = tempfile::NamedTempFile::new().unwrap();
    // A read-only handle: every write fails, of one chunk and of several.
    let mut read_only = std::fs::File::open(temp.path()).unwrap();
    let batch = [b"a".as_slice(), b"bc"].map(axum::body::Bytes::from_static);
    for chunks in [&batch[..1], &batch[..]] {
        let error = write_batch(&mut read_only, chunks).unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::WriteZero);
    }
    let mut writable = temp.reopen().unwrap();
    write_batch(&mut writable, &batch).unwrap();
    assert_eq!(std::fs::read(temp.path()).unwrap(), b"abc");
}

/// A writer that follows a script: each `write` takes the next step.
struct Scripted {
    steps: std::collections::VecDeque<std::io::Result<usize>>,
    out: Vec<u8>,
}

impl std::io::Write for Scripted {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Past the script: accept everything offered.
        let accepted = self
            .steps
            .pop_front()
            .unwrap_or(Ok(buf.len()))?
            .min(buf.len());
        self.out.extend_from_slice(&buf[..accepted]);
        Ok(accepted)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A batch survives short writes and interruptions byte-exact (empty chunks
/// included), and a writer that accepts nothing is an error instead of a spin.
#[test]
fn write_batch_resumes_short_writes_and_rejects_a_stuck_writer() {
    use axum::body::Bytes;
    let batch = [
        Bytes::from_static(b"hello "),
        Bytes::new(),
        Bytes::from_static(b"wor"),
        Bytes::from_static(b"ld"),
    ];
    let mut writer = Scripted {
        steps: [
            Ok(2),
            Err(std::io::ErrorKind::Interrupted.into()),
            Ok(1),
            Ok(usize::MAX),
        ]
        .into(),
        out: Vec::new(),
    };
    write_batch(&mut writer, &batch).unwrap();
    std::io::Write::flush(&mut writer).unwrap();
    assert_eq!(writer.out, b"hello world");

    // Only empty chunks: nothing to write, and no `0` mistaken for an error.
    let mut idle = Scripted {
        steps: [Ok(0)].into(),
        out: Vec::new(),
    };
    write_batch(&mut idle, &[Bytes::new(), Bytes::new()]).unwrap();
    assert_eq!(idle.steps.len(), 1, "the writer was never called");

    let mut stuck = Scripted {
        steps: [Ok(0)].into(),
        out: Vec::new(),
    };
    let error = write_batch(&mut stuck, &batch).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WriteZero);
}

/// A batch is written once it holds the byte budget or the chunk budget,
/// whichever comes first.
#[rstest::rstest]
#[case::empty(0, 0, false)]
#[case::small(1024, 1, false)]
#[case::bytes_reached(TEMP_FILE_WRITE_BATCH_BYTES, 1, true)]
#[case::one_below_both(TEMP_FILE_WRITE_BATCH_BYTES - 1, TEMP_FILE_WRITE_BATCH_CHUNKS - 1, false)]
#[case::chunks_reached(TEMP_FILE_WRITE_BATCH_CHUNKS, TEMP_FILE_WRITE_BATCH_CHUNKS, true)]
fn batch_is_full_at_either_budget(#[case] bytes: usize, #[case] chunks: usize, #[case] full: bool) {
    assert_eq!(batch_is_full(bytes, chunks), full);
}

// ─── Display tests for all error variants ───────────────────────────

#[test]
fn test_error_display() {
    let err = TypedMultipartError::MissingField {
        field_name: "name".to_string(),
    };
    assert_eq!(err.to_string(), "Missing field: `name`");

    let err = TypedMultipartError::FieldTooLarge {
        field_name: "file".to_string(),
        limit_bytes: 1024,
    };
    assert_eq!(
        err.to_string(),
        "Field `file` exceeds size limit of 1024 bytes"
    );

    let err = TypedMultipartError::WrongFieldType {
        field_name: "age".to_string(),
        wanted: Cow::Borrowed("i32"),
        source: "invalid digit".to_string(),
    };
    assert_eq!(
        err.to_string(),
        "Wrong type for field `age` (expected i32): invalid digit"
    );
}

#[cfg(feature = "tracing")]
#[test]
fn other_error_response_reports_source_to_tracing() {
    // The generic 500 body hides the source; the source must still reach the
    // `tracing` ERROR report made when the error becomes a response.
    // Asserted on the event a real subscriber receives (level, target,
    // message), not on any in-crate seam that runs before the event.
    crate::tracing_probe::install();
    let probe = "/tmp/vespera-upload-tracing-probe.part: disk full";
    let resp = TypedMultipartError::Other {
        source: probe.to_string(),
    }
    .into_response();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let expected = (
        tracing::Level::ERROR,
        "vespera::multipart".to_owned(),
        format!("multipart internal error: {probe}"),
    );
    let events = crate::tracing_probe::events();
    assert!(events.contains(&expected), "{events:?}");
}

#[test]
fn test_error_display_duplicate_field() {
    let err = TypedMultipartError::DuplicateField {
        field_name: "email".to_string(),
    };
    assert_eq!(err.to_string(), "Duplicate field: `email`");
}

#[test]
fn other_error_body_hides_internal_source() {
    // The internal source (e.g. a temp-file path / OS error) must NOT
    // leak into the public 500 response body — assert on the ACTUAL
    // serialized envelope (the production path), not an intermediate.
    let err = TypedMultipartError::Other {
        source: "/tmp/vespera-upload-7f3a.part: No such file or directory".to_string(),
    };
    let body = String::from_utf8(err.error_body()).expect("envelope is UTF-8");
    assert_eq!(
        body,
        r#"{"errors":[{"message":"internal error while processing multipart request","path":""}]}"#
    );
    assert!(
        !body.contains("/tmp/"),
        "internal source path leaked into response body"
    );
    // Display still exposes the source for server-side logging.
    assert!(err.to_string().contains("/tmp/"));
    // Non-Other variants stream their (client-safe) Display message verbatim,
    // byte-identical to the prior `to_string()` path.
    let missing = TypedMultipartError::MissingField {
        field_name: "avatar".to_string(),
    };
    let missing_body = String::from_utf8(missing.error_body()).expect("envelope is UTF-8");
    assert_eq!(
        missing_body,
        r#"{"errors":[{"message":"Missing field: `avatar`","path":"avatar"}]}"#
    );
}

#[test]
fn test_error_display_unknown_field() {
    let err = TypedMultipartError::UnknownField {
        field_name: "foo".to_string(),
    };
    assert_eq!(err.to_string(), "Unknown field: `foo`");
}

#[test]
fn test_error_display_invalid_enum_value() {
    let err = TypedMultipartError::InvalidEnumValue {
        field_name: "status".to_string(),
        value: "maybe".to_string(),
    };
    assert_eq!(
        err.to_string(),
        "Invalid enum value `maybe` for field `status`"
    );
}

#[test]
fn invalid_enum_value_constructor_stores_bounded_value() {
    // A clearly-oversized attacker value (far beyond the cap), so the bounded
    // reflection is unambiguously shorter than the input.  The real security
    // property is the CONSTANT ceiling (`cap + marker`), which holds no matter
    // how huge the input is — a value only marginally over the cap can render a
    // few chars longer than the input once the marker is appended, but it is
    // still bounded, so that constant bound is what we assert.
    let oversized = "가".repeat(MAX_REFLECTED_VALUE_CHARS * 4);
    let err = TypedMultipartError::invalid_enum_value("status".to_string(), &oversized);

    match err {
        TypedMultipartError::InvalidEnumValue { value, .. } => {
            assert!(value.ends_with("... (truncated)"));
            assert!(
                value.chars().count()
                    <= MAX_REFLECTED_VALUE_CHARS + "... (truncated)".chars().count()
            );
            assert!(value.chars().count() < oversized.chars().count());
        }
        _ => panic!("expected InvalidEnumValue"),
    }
}

/// `truncate_reflected_value` (used by the bool parser's
/// `invalid boolean value` message) keeps exactly the first
/// `MAX_REFLECTED_VALUE_CHARS` chars, cuts on a `char` boundary, and borrows
/// a value at or under the cap unchanged.
#[test]
fn truncate_reflected_value_keeps_exactly_the_cap() {
    let oversized = format!("{}{}", "가".repeat(MAX_REFLECTED_VALUE_CHARS), "xyz");
    assert_eq!(
        truncate_reflected_value(&oversized),
        format!("{}... (truncated)", "가".repeat(MAX_REFLECTED_VALUE_CHARS))
    );

    let at_cap = "x".repeat(MAX_REFLECTED_VALUE_CHARS);
    assert!(matches!(
        truncate_reflected_value(&at_cap),
        Cow::Borrowed(value) if value == at_cap
    ));
}

#[test]
fn test_error_display_nameless_field() {
    let err = TypedMultipartError::NamelessField;
    assert_eq!(err.to_string(), "Encountered a field without a name");
}

#[test]
fn test_error_display_other() {
    let err = TypedMultipartError::Other {
        source: "something went wrong".to_string(),
    };
    assert_eq!(err.to_string(), "something went wrong");
}

// ─── IntoResponse status code tests ─────────────────────────────────

#[test]
fn test_into_response_duplicate_field() {
    let err = TypedMultipartError::DuplicateField {
        field_name: "x".to_string(),
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn test_into_response_unknown_field() {
    let err = TypedMultipartError::UnknownField {
        field_name: "x".to_string(),
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn test_into_response_invalid_enum_value() {
    let err = TypedMultipartError::InvalidEnumValue {
        field_name: "x".to_string(),
        value: "bad".to_string(),
    };
    let resp = err.into_response();
    // A malformed field value, like `WrongFieldType`: `422` (= `Validated<T>`).
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn test_into_response_nameless_field() {
    let err = TypedMultipartError::NamelessField;
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn test_into_response_wrong_field_type() {
    let err = TypedMultipartError::WrongFieldType {
        field_name: "age".to_string(),
        wanted: Cow::Borrowed("i32"),
        source: "err".to_string(),
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn test_into_response_field_too_large() {
    let err = TypedMultipartError::FieldTooLarge {
        field_name: "file".to_string(),
        limit_bytes: 100,
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn test_into_response_other() {
    let err = TypedMultipartError::Other {
        source: "err".to_string(),
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn test_into_response_missing_field() {
    // Aligned with `Validated<Json<_>>` (a missing field is a 422 there), so
    // the JNI bridge hoists the envelope into `validation_errors`.
    let err = TypedMultipartError::MissingField {
        field_name: "x".to_string(),
    };
    let resp = err.into_response();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn test_into_response_strict_shape_errors_stay_400() {
    // Duplicate, unknown and nameless parts are request-shape errors, not
    // field-value errors: they keep 400 (no `validation_errors` hoisting).
    for err in [
        TypedMultipartError::DuplicateField {
            field_name: "x".to_string(),
        },
        TypedMultipartError::UnknownField {
            field_name: "x".to_string(),
        },
        TypedMultipartError::NamelessField,
    ] {
        assert_eq!(err.into_response().status(), StatusCode::BAD_REQUEST);
    }
}

// ─── Error trait ────────────────────────────────────────────────────

#[test]
fn test_error_trait_is_implemented() {
    let err: Box<dyn std::error::Error> = Box::new(TypedMultipartError::Other {
        source: "test".to_string(),
    });
    assert_eq!(err.to_string(), "test");
    assert!(std::error::Error::source(err.as_ref()).is_none());
}

// ─── TypedMultipart Deref / DerefMut ────────────────────────────────

#[test]
fn test_typed_multipart_deref() {
    let tm = TypedMultipart("hello".to_string());
    // Deref: &TypedMultipart<String> → &String
    assert_eq!(&*tm, "hello");
    assert_eq!(tm.len(), 5); // auto-deref to String method
}

#[test]
fn test_typed_multipart_deref_mut() {
    let mut tm = TypedMultipart(vec![1, 2, 3]);
    // DerefMut: &mut TypedMultipart<Vec<i32>> → &mut Vec<i32>
    tm.push(4);
    assert_eq!(&*tm, &[1, 2, 3, 4]);
}

// ─── Reflected part names ───────────────────────────────────────────

/// A client-chosen part name is echoed bounded (64 chars + `…`) with
/// control characters escaped, in both the message and the envelope `path`.
#[rstest::rstest]
#[case::plain("avatar", "avatar")]
#[case::exactly_the_cap(&"n".repeat(64), &"n".repeat(64))]
#[case::over_the_cap(&"가".repeat(500), &format!("{}…", "가".repeat(64)))]
#[case::control_chars("a\r\nInjected: 1\u{1b}[31m", "a\\r\\nInjected: 1\\u{1b}[31m")]
#[case::bidi_override("\u{202E}exe.txt", "\\u{202e}exe.txt")]
#[case::bidi_isolate("a\u{2066}b\u{2069}", "a\\u{2066}b\\u{2069}")]
#[case::zero_width_and_separators("a\u{200B}b\u{2028}c\u{2029}", "a\\u{200b}b\\u{2028}c\\u{2029}")]
#[case::arabic_letter_mark("a\u{061C}b", "a\\u{61c}b")]
#[case::mongolian_vowel_separator("a\u{180E}b", "a\\u{180e}b")]
#[case::word_joiner_and_invisible_plus("a\u{2060}b\u{2064}", "a\\u{2060}b\\u{2064}")]
#[case::byte_order_mark_and_interlinear_anchor("\u{FEFF}a\u{FFF9}", "\\u{feff}a\\u{fff9}")]
#[case::soft_hyphen_and_tag_character("a\u{00AD}b\u{E0041}", "a\\u{ad}b\\u{e0041}")]
#[case::egyptian_format_control("a\u{13430}b", "a\\u{13430}b")]
fn reflected_field_name_is_bounded_and_printable(#[case] name: &str, #[case] shown: &str) {
    let err = TypedMultipartError::UnknownField {
        field_name: name.to_owned(),
    };
    assert_eq!(err.to_string(), format!("Unknown field: `{shown}`"));
    let body: serde_json::Value = serde_json::from_slice(&err.error_body()).unwrap();
    assert_eq!(body["errors"][0]["path"], shown);
}

/// Text without anything to escape is written in one piece, not char by char.
#[test]
fn a_usual_name_is_written_in_one_piece() {
    struct Pieces(Vec<String>);
    impl std::fmt::Write for Pieces {
        fn write_str(&mut self, piece: &str) -> std::fmt::Result {
            self.0.push(piece.to_owned());
            Ok(())
        }
    }
    let err = TypedMultipartError::UnknownField {
        field_name: "profile_picture".to_owned(),
    };
    let mut written = Pieces(Vec::new());
    std::fmt::Write::write_fmt(&mut written, format_args!("{err}")).unwrap();
    assert_eq!(written.0, ["Unknown field: `", "profile_picture", "`"]);
}

/// `RequestTooLarge` carries the client-chosen name of the part that crossed the
/// aggregate cap, so its `field_name` is bounded in the message. Only that
/// variant is asserted here; `UnknownField` is covered by
/// `client_field_name_is_truncated_in_message_and_path` and
/// `reflected_field_name_is_bounded_and_printable`. The matched-field variants
/// carry the server-declared form name and are not bounded (see
/// `declared_field_name_is_never_truncated`).
#[test]
fn request_too_large_field_name_is_bounded() {
    let long = "x".repeat(1000);
    let shown = format!("{}…", "x".repeat(64));
    let err = TypedMultipartError::RequestTooLarge {
        field_name: long.clone(),
        limit_bytes: 1,
    };
    let message = err.to_string();
    assert!(
        message.contains(&shown) && !message.contains(&long),
        "{message}"
    );
}

/// A `FieldTooLarge` names a matched field, so an over-limit declared name is
/// shown whole in the message and the envelope `path` (the client maps the 413
/// back to the field it has to resend).
#[test]
fn field_too_large_names_the_declared_field_whole() {
    let declared = format!("{}_declared_form_field_name", "f".repeat(45));
    let err = TypedMultipartError::FieldTooLarge {
        field_name: declared.clone(),
        limit_bytes: 8,
    };
    assert_eq!(
        err.to_string(),
        format!("Field `{declared}` exceeds size limit of 8 bytes")
    );
    let body: serde_json::Value = serde_json::from_slice(&err.error_body()).unwrap();
    assert_eq!(body["errors"][0]["path"], declared);
}

/// Reflected values (an enum variant, a scalar parse message quoting the
/// client value) are escaped like a part name.
#[test]
fn reflected_values_escape_control_chars() {
    let err = TypedMultipartError::invalid_enum_value("status".to_owned(), "a\nb");
    assert_eq!(
        err.to_string(),
        "Invalid enum value `a\\nb` for field `status`"
    );
    let err = TypedMultipartError::WrongFieldType {
        field_name: "flag".to_owned(),
        wanted: Cow::Borrowed("bool"),
        source: "invalid boolean value: `y\u{7}`".to_owned(),
    };
    assert_eq!(
        err.to_string(),
        "Wrong type for field `flag` (expected bool): invalid boolean value: `y\\u{7}`"
    );
}
