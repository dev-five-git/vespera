//! Integration test for [`vespera::multipart::TypedMultipart`] over the
//! binary wire ([`vespera_inprocess::dispatch_from_bytes`]).
//!
//! Pins the contract that real-world `multipart/form-data` file uploads
//! pass through the binary wire envelope **byte-for-byte intact** —
//! `boundary`-delimited parts arrive at the `TypedMultipart<T>`
//! extractor exactly as constructed (the upload handler answers the
//! received file's length and order-sensitive FNV-1a digest, compared with
//! the non-periodic payload sent).
//!
//! Includes a 3 MiB payload to exercise the
//! `axum::extract::DefaultBodyLimit::disable()` layer; without it axum's
//! default 2 MiB request-body cap rejects the upload (`413 Payload Too
//! Large`), so the round-trip test fails.

// Only the `Validated` parts (the import, the garde struct, its handler, its
// route and its 422 test) need `validation`; they are gated individually so the
// rest of the file runs under `multipart` alone.
#![cfg(feature = "multipart")]

use ::axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, FromRequest},
    http::Request,
    routing::post,
};
use ::serde::Serialize;
use ::serde_json::Value;
use ::std::collections::HashMap;
use ::std::io::{Read, Seek, SeekFrom};
use ::std::sync::Once;
use ::tokio::runtime::Builder;
#[cfg(feature = "validation")]
use ::vespera::Validated;
use ::vespera::axum::Json;
use ::vespera::multipart::{
    DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES, FieldData, FieldMetadata, MeteredField,
    TryFromFieldWithState, TypedMultipart, TypedMultipartError, TypedMultipartWithLimits,
};
use ::vespera::tempfile::NamedTempFile;
use ::vespera::{Multipart, Schema};
use ::vespera_inprocess::{dispatch_from_bytes, register_app};

#[derive(Multipart, Schema)]
#[allow(dead_code)]
struct UploadReq {
    name: String,
    // This round-trip test intentionally accepts any size (it exercises the
    // 3 MiB tempfile path with the body limit disabled), so it opts out of
    // the now-mandatory file-field cap explicitly rather than inheriting one.
    #[form_data(limit = "unlimited")]
    file: FieldData<NamedTempFile>,
}

#[derive(Multipart, Schema)]
#[allow(dead_code)]
struct CappedUploadReq {
    name: String,
    file: FieldData<NamedTempFile>,
}

#[cfg(feature = "validation")]
#[derive(Multipart, Schema, garde::Validate)]
#[allow(dead_code)]
struct ValidatedMultipartReq {
    #[garde(length(min = 3))]
    name: String,
}

#[derive(Multipart)]
struct BooleanReq {
    enabled: bool,
}

struct ObservedField {
    file_name: Option<String>,
    content_type: Option<String>,
    bytes: Vec<u8>,
    captured_header: Option<String>,
}

impl<S: Send + Sync> TryFromFieldWithState<S> for ObservedField {
    async fn try_from_field_with_state(
        field: MeteredField<'_>,
        _limit_bytes: Option<usize>,
        _state: &S,
    ) -> Result<Self, TypedMultipartError> {
        let file_name = field.file_name().map(str::to_owned);
        let content_type = field.content_type().map(str::to_owned);
        // The part's real headers: the request sends `X-Observed: yes` on
        // the file part, so a broken `MeteredField::headers` fails the test.
        let metadata = FieldMetadata::from(&field).with_headers(field.headers().clone());
        let captured_header = metadata
            .headers()
            .and_then(|headers| headers.get("x-observed"))
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = field.bytes().await?.to_vec();
        Ok(Self {
            file_name,
            content_type,
            bytes,
            captured_header,
        })
    }
}

#[derive(Multipart)]
struct ObservedReq {
    file: ObservedField,
}

struct FourByteField(Vec<u8>);

impl<S: Send + Sync> TryFromFieldWithState<S> for FourByteField {
    async fn try_from_field_with_state(
        field: MeteredField<'_>,
        _limit_bytes: Option<usize>,
        _state: &S,
    ) -> Result<Self, TypedMultipartError> {
        Ok(Self(field.bytes_with_limit(4, 64).await?.to_vec()))
    }
}

#[derive(Multipart)]
struct LimitedReq {
    value: FourByteField,
}

#[derive(Serialize, Schema)]
struct UploadResult {
    name: String,
    file_size: u64,
    /// FNV-1a 64 of the received file bytes: order-sensitive, so a corrupted
    /// or reordered interior byte changes it even when the length does not.
    file_fnv1a: u64,
}

/// FNV-1a 64-bit digest (order-sensitive; no extra dev-dependency).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// `len` non-periodic pseudo-random bytes (xorshift64), so swapping two
/// equal-length chunks of the payload changes its digest.
fn pseudo_random_bytes(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_be_bytes()[0]
        })
        .collect()
}

/// Read the uploaded temp file back (the multipart parser leaves its cursor
/// at EOF after writing) and describe it.
fn upload_result(name: String, file: &mut ::std::fs::File) -> UploadResult {
    let mut buf = Vec::new();
    file.seek(SeekFrom::Start(0)).expect("rewind temp file");
    file.read_to_end(&mut buf).expect("read temp file");
    UploadResult {
        name,
        file_size: u64::try_from(buf.len()).expect("file size fits in u64"),
        file_fnv1a: fnv1a(&buf),
    }
}

async fn upload_handler(TypedMultipart(mut req): TypedMultipart<UploadReq>) -> Json<UploadResult> {
    Json(upload_result(req.name, req.file.contents.as_file_mut()))
}

async fn capped_upload_handler(
    TypedMultipart(mut req): TypedMultipart<CappedUploadReq>,
) -> Json<UploadResult> {
    Json(upload_result(req.name, req.file.contents.as_file_mut()))
}

#[cfg(feature = "validation")]
async fn validated_multipart_handler(
    Validated(TypedMultipart(req)): Validated<TypedMultipart<ValidatedMultipartReq>>,
) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.name.len()).unwrap_or(u64::MAX),
    })
}

/// Unannotated `String` field — inherits the default 1 MiB cap.
#[derive(Multipart, Schema)]
#[allow(dead_code)]
struct TextReq {
    text: String,
}

/// Explicit `unlimited` opt-out — the field stays genuinely unbounded.
#[derive(Multipart, Schema)]
#[allow(dead_code)]
struct UnlimitedTextReq {
    #[form_data(limit = "unlimited")]
    text: String,
}

#[derive(Serialize, Schema)]
struct TextResult {
    text_len: u64,
}

#[derive(Serialize)]
struct BooleanResult {
    enabled: bool,
}

#[derive(Serialize)]
struct ObservedResult {
    file_name: Option<String>,
    content_type: Option<String>,
    byte_count: usize,
    captured_header: Option<String>,
}

async fn text_handler(TypedMultipart(req): TypedMultipart<TextReq>) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.text.len()).unwrap_or(u64::MAX),
    })
}

async fn text_aggregate_total_handler(
    TypedMultipartWithLimits(req): TypedMultipartWithLimits<TextReq, 8, 8>,
) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.text.len()).unwrap_or(u64::MAX),
    })
}

async fn text_aggregate_field_count_handler(
    TypedMultipartWithLimits(req): TypedMultipartWithLimits<TextReq, 1024, 0>,
) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.text.len()).unwrap_or(u64::MAX),
    })
}

async fn text_unlimited_handler(
    TypedMultipart(req): TypedMultipart<UnlimitedTextReq>,
) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.text.len()).unwrap_or(u64::MAX),
    })
}

async fn boolean_handler(TypedMultipart(req): TypedMultipart<BooleanReq>) -> Json<BooleanResult> {
    Json(BooleanResult {
        enabled: req.enabled,
    })
}

async fn observed_handler(
    TypedMultipart(req): TypedMultipart<ObservedReq>,
) -> Json<ObservedResult> {
    Json(ObservedResult {
        file_name: req.file.file_name,
        content_type: req.file.content_type,
        byte_count: req.file.bytes.len(),
        captured_header: req.file.captured_header,
    })
}

async fn limited_handler(TypedMultipart(req): TypedMultipart<LimitedReq>) -> Json<TextResult> {
    Json(TextResult {
        text_len: u64::try_from(req.value.0.len()).unwrap_or(u64::MAX),
    })
}

/// A generic form whose `form_data` / `try_from_multipart` lists carry
/// several keys (each one read) and whose `#[serde(skip)]` field is never
/// read from the form.
#[derive(Multipart)]
#[try_from_multipart(rename_all = "camelCase", strict)]
struct GenericReq<T> {
    #[form_data(field_name = "payload", limit = "4B")]
    value: T,
    #[serde(skip)]
    skipped_cache: Vec<u8>,
}

async fn generic_handler(
    TypedMultipart(req): TypedMultipart<GenericReq<String>>,
) -> Json<TextResult> {
    assert_eq!(req.skipped_cache, Vec::<u8>::new());
    Json(TextResult {
        text_len: u64::try_from(req.value.len()).unwrap_or(u64::MAX),
    })
}

fn multipart_router() -> Router {
    let router = Router::new()
        .route("/generic", post(generic_handler))
        .route("/upload", post(upload_handler))
        .route("/capped-upload", post(capped_upload_handler))
        .route("/text", post(text_handler))
        .route("/text-aggregate-total", post(text_aggregate_total_handler))
        .route(
            "/text-aggregate-field-count",
            post(text_aggregate_field_count_handler),
        )
        .route("/text-unlimited", post(text_unlimited_handler))
        .route("/boolean", post(boolean_handler))
        .route("/observed", post(observed_handler))
        .route("/limited", post(limited_handler));
    #[cfg(feature = "validation")]
    let router = router.route("/validated-multipart", post(validated_multipart_handler));
    router
        // Disable axum's 2 MiB default so the 3 MiB upload test below is
        // not rejected with `413` — and so end-users can document a sensible policy
        // explicitly rather than inheriting an axum default that's
        // surprising in an in-process / JNI context.  The default String
        // field cap is enforced by vespera itself, independent of this.
        .layer(DefaultBodyLimit::disable())
}

fn install_router_once() {
    static INIT: Once = Once::new();
    INIT.call_once(|| register_app(multipart_router));
}

fn encode_multipart_wire(
    boundary: &str,
    name: &str,
    file_name: &str,
    file_bytes: &[u8],
) -> Vec<u8> {
    encode_multipart_upload_wire("/upload", boundary, name, file_name, file_bytes, "")
}

fn encode_multipart_upload_wire(
    path: &str,
    boundary: &str,
    name: &str,
    file_name: &str,
    file_bytes: &[u8],
    extra_file_headers: &str,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"name\"\r\n\r\n");
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n");
    body.extend_from_slice(extra_file_headers.as_bytes());
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut headers = HashMap::new();
    headers.insert(
        "content-type".to_owned(),
        format!("multipart/form-data; boundary={boundary}"),
    );
    let header_json = ::serde_json::json!({
        "v": 1,
        "method": "POST",
        "path": path,
        "headers": headers,
    });
    let header_bytes = ::serde_json::to_vec(&header_json).expect("header serialise");
    let header_len = u32::try_from(header_bytes.len()).expect("header fits in u32");
    let mut wire = Vec::with_capacity(4 + header_bytes.len() + body.len());
    wire.extend_from_slice(&header_len.to_be_bytes());
    wire.extend_from_slice(&header_bytes);
    wire.extend_from_slice(&body);
    wire
}

fn decode_wire(resp: &[u8]) -> (Value, Vec<u8>) {
    assert!(resp.len() >= 4, "wire response too short");
    let len_bytes: [u8; 4] = resp[..4].try_into().expect("4 bytes");
    let header_len = u32::from_be_bytes(len_bytes) as usize;
    assert!(4 + header_len <= resp.len(), "header_len overflow");
    let header: Value =
        ::serde_json::from_slice(&resp[4..4 + header_len]).expect("response header JSON");
    let body = resp[4 + header_len..].to_vec();
    (header, body)
}

#[test]
fn typed_multipart_small_binary_roundtrip() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let payload = pseudo_random_bytes(1024);
    let wire = encode_multipart_wire("----TestBoundary12345", "alice", "data.bin", &payload);
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);

    assert_eq!(
        header["status"].as_u64(),
        Some(200),
        "expected 200, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["name"], "alice");
    assert_eq!(json["file_size"], 1024);
    assert_eq!(json["file_fnv1a"].as_u64(), Some(fnv1a(&payload)));
}

#[test]
fn typed_multipart_large_binary_roundtrip() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // 3 MiB (field limit unlimited) - exercises the
    // FieldData<NamedTempFile> tempfile path AND proves
    // DefaultBodyLimit::disable() works: the body is above axum's
    // default 2 MiB cap, so without the layer this answers `413`.
    let size: u32 = 3 * 1024 * 1024;
    let payload = pseudo_random_bytes(size as usize);
    let wire = encode_multipart_wire("----LargeBoundary", "report", "big.bin", &payload);
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);

    assert_eq!(
        header["status"].as_u64(),
        Some(200),
        "expected 200, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["file_size"].as_u64(), Some(u64::from(size)));
    assert_eq!(json["file_fnv1a"].as_u64(), Some(fnv1a(&payload)));
}

#[test]
fn typed_multipart_non_utf8_bytes_preserved() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // Mixed invalid UTF-8 + binary signatures — proves the wire passes
    // bytes verbatim with NO UTF-8 coercion anywhere in the pipeline.
    let payload: Vec<u8> = vec![0x00, 0xFF, 0xC0, 0xC0, 0xDE, 0xAD, 0xBE, 0xEF];
    let wire = encode_multipart_wire("----NonUtf8Boundary", "bin", "raw.bin", &payload);
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);

    assert_eq!(
        header["status"].as_u64(),
        Some(200),
        "expected 200, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["file_size"], 8);
    assert_eq!(json["file_fnv1a"].as_u64(), Some(fnv1a(&payload)));
}

/// A `NamedTempFile` field streamed in many small request chunks reaches the
/// temp file byte-exact through its write batches (256 KiB of held chunks): a
/// payload larger than a batch (written mid-field and at the end) and one
/// smaller than it (its bytes reach the file only through the final batch).
#[rstest::rstest]
#[case::larger_than_write_buffer(1024 * 1024 + 13, 4093)]
#[case::smaller_than_write_buffer(10 * 1024 + 7, 1000)]
fn typed_multipart_chunked_upload_reaches_temp_file_byte_exact(
    #[case] size: usize,
    #[case] chunk_len: usize,
) {
    use ::std::collections::VecDeque;
    use ::std::ops::ControlFlow;
    use ::vespera_inprocess::{RequestChunk, dispatch_bidirectional_streaming};

    install_router_once();
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let payload = pseudo_random_bytes(size);
    let wire = encode_multipart_wire("----ChunkedBoundary", "chunked", "c.bin", &payload);
    let header_end = 4 + u32::from_be_bytes(wire[..4].try_into().expect("4 bytes")) as usize;
    let mut chunks: VecDeque<Vec<u8>> = wire[header_end..]
        .chunks(chunk_len)
        .map(<[u8]>::to_vec)
        .collect();
    assert!(chunks.len() > 2, "the body must arrive in many chunks");

    let mut body = Vec::new();
    let header = runtime.block_on(dispatch_bidirectional_streaming(
        wire[..header_end].to_vec(),
        move || {
            chunks
                .pop_front()
                .map_or(RequestChunk::End, RequestChunk::Data)
        },
        |chunk| {
            body.extend_from_slice(chunk);
            ControlFlow::Continue(())
        },
    ));
    let (header, _) = decode_wire(&header);
    assert_eq!(
        header["status"].as_u64(),
        Some(200),
        "expected 200, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["file_size"].as_u64(), Some(size as u64));
    assert_eq!(json["file_fnv1a"].as_u64(), Some(fnv1a(&payload)));
}

/// Encode a single named text field as a `multipart/form-data` wire request.
fn encode_multipart_text(boundary: &str, path: &str, field: &str, value: &[u8]) -> Vec<u8> {
    encode_multipart_texts(boundary, path, &[(field, value)])
}

/// Encode several named text fields, in order, as one `multipart/form-data`
/// wire request.
fn encode_multipart_texts(boundary: &str, path: &str, parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (field, value) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{field}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let mut headers = HashMap::new();
    headers.insert(
        "content-type".to_owned(),
        format!("multipart/form-data; boundary={boundary}"),
    );
    let header_json = ::serde_json::json!({
        "v": 1,
        "method": "POST",
        "path": path,
        "headers": headers,
    });
    let header_bytes = ::serde_json::to_vec(&header_json).expect("header serialise");
    let header_len = u32::try_from(header_bytes.len()).expect("header fits in u32");
    let mut wire = Vec::with_capacity(4 + header_bytes.len() + body.len());
    wire.extend_from_slice(&header_len.to_be_bytes());
    wire.extend_from_slice(&header_bytes);
    wire.extend_from_slice(&body);
    wire
}

#[test]
fn string_field_over_default_cap_rejected_413() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // 1 MiB + 1 byte of text in an UNANNOTATED `String` field exceeds the
    // default 1 MiB cap → 413 (FieldTooLarge), instead of buffering the
    // whole payload unbounded.
    let payload = vec![b'x'; 1024 * 1024 + 1];
    let wire = encode_multipart_text("----TextCapBoundary", "/text", "text", &payload);
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, _body) = decode_wire(&resp);
    assert_eq!(
        header["status"].as_u64(),
        Some(413),
        "oversized unannotated String field must be rejected with 413, got header={header:#}"
    );
}

#[test]
fn string_field_under_default_cap_ok() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let payload = vec![b'x'; 1024]; // 1 KiB — well under the 1 MiB cap
    let wire = encode_multipart_text("----TextOkBoundary", "/text", "text", &payload);
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);
    assert_eq!(header["status"].as_u64(), Some(200), "header={header:#}");
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["text_len"].as_u64(), Some(1024));
}

#[test]
fn typed_multipart_aggregate_total_cap_rejected_413() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let wire = encode_multipart_text(
        "----AggregateTotalBoundary",
        "/text-aggregate-total",
        "text",
        b"ninebytes",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);
    assert_eq!(header["status"].as_u64(), Some(413), "header={header:#}");
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["errors"][0]["path"], "text");
}

#[test]
fn typed_multipart_aggregate_field_count_cap_rejected_413() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let wire = encode_multipart_text(
        "----AggregateFieldsBoundary",
        "/text-aggregate-field-count",
        "text",
        b"ok",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, _body) = decode_wire(&resp);
    assert_eq!(header["status"].as_u64(), Some(413), "header={header:#}");
}

#[test]
fn typed_multipart_unknown_fields_count_toward_max_fields() {
    // Regression: in non-strict mode an UNKNOWN part (the generated wildcard
    // dispatch arm) must still count against `max_fields`.  Before the fix,
    // counting happened only inside the per-known-field parsers, so a flood of
    // unknown parts bypassed the cap entirely (a DoS-adjacent gap) and this
    // request would instead fail later with a 422 missing-field error.  With
    // `MAX_FIELDS = 0`, even one part — known OR unknown — must be rejected 413.
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let wire = encode_multipart_text(
        "----UnknownFieldCountBoundary",
        "/text-aggregate-field-count",
        "definitely_not_a_known_field",
        b"x",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, _body) = decode_wire(&resp);
    assert_eq!(
        header["status"].as_u64(),
        Some(413),
        "an unknown multipart part must count against max_fields, got header={header:#}"
    );
}

#[test]
fn typed_multipart_aggregate_under_limit_passes() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let wire = encode_multipart_text(
        "----AggregateOkBoundary",
        "/text-aggregate-total",
        "text",
        b"eight888",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);
    assert_eq!(header["status"].as_u64(), Some(200), "header={header:#}");
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["text_len"].as_u64(), Some(8));
}

#[test]
fn string_field_unlimited_optout_allows_large() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    // 1 MiB + 1 byte through the explicit `#[form_data(limit = "unlimited")]`
    // opt-out must pass — the `Some(usize::MAX)` sentinel keeps the field
    // genuinely unbounded, proving the opt-out survived the cap change.
    let payload = vec![b'y'; 1024 * 1024 + 1];
    let wire = encode_multipart_text(
        "----TextUnlimitedBoundary",
        "/text-unlimited",
        "text",
        &payload,
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);
    assert_eq!(
        header["status"].as_u64(),
        Some(200),
        "unlimited opt-out must allow >1 MiB text, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["text_len"].as_u64(), Some(1024 * 1024 + 1));
}

#[test]
fn named_temp_file_over_default_cap_rejected_413() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let payload = vec![b'z'; DEFAULT_TEMP_FILE_FIELD_LIMIT_BYTES + 1];
    let wire = encode_multipart_upload_wire(
        "/capped-upload",
        "----TempFileCapBoundary",
        "bob",
        "too-large.bin",
        &payload,
        "",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, _body) = decode_wire(&resp);
    assert_eq!(
        header["status"].as_u64(),
        Some(413),
        "oversized unannotated tempfile field must be rejected with 413, got header={header:#}"
    );
}

#[cfg(feature = "validation")]
#[test]
fn validated_typed_multipart_rejects_garde_failure_422() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let wire = encode_multipart_text(
        "----ValidatedMultipartBoundary",
        "/validated-multipart",
        "name",
        b"xy",
    );
    let resp = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&resp);
    assert_eq!(
        header["status"].as_u64(),
        Some(422),
        "garde failure must be rejected with 422, got header={header:#}"
    );
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["errors"][0]["path"], "name");
}

#[test]
fn invalid_boolean_returns_422_with_bounded_conversion_message() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let wire = encode_multipart_text(
        "----InvalidBooleanBoundary",
        "/boolean",
        "enabled",
        b"definitely-not-a-boolean",
    );

    let response = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&response);

    assert_eq!(header["status"].as_u64(), Some(422));
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["errors"][0]["path"], "enabled");
    assert!(
        json["errors"][0]["message"]
            .as_str()
            .is_some_and(|message| message.contains("invalid boolean value"))
    );
}

#[test]
fn custom_field_parser_observes_metadata_headers_and_whole_bytes() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let wire = encode_multipart_upload_wire(
        "/observed",
        "----ObservedBoundary",
        "ignored",
        "evidence.bin",
        b"proof",
        "X-Observed: yes\r\n",
    );

    let response = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&response);

    assert_eq!(header["status"].as_u64(), Some(200));
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["file_name"], "evidence.bin");
    assert_eq!(json["content_type"], "application/octet-stream");
    assert_eq!(json["byte_count"], 5);
    assert_eq!(json["captured_header"], "yes");
}

#[test]
fn custom_field_parser_reads_exactly_at_public_limit() {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let wire = encode_multipart_text("----LimitedBoundary", "/limited", "value", b"four");

    let response = dispatch_from_bytes(wire, &runtime);
    let (header, body) = decode_wire(&response);

    assert_eq!(header["status"].as_u64(), Some(200));
    let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
    assert_eq!(json["text_len"], 4);
}

#[tokio::test]
async fn multipart_rejection_exposes_axum_source_error() {
    let request = Request::builder()
        .method("POST")
        .uri("/text")
        .body(Body::empty())
        .unwrap();

    let Err(error) = TypedMultipart::<TextReq>::from_request(request, &()).await else {
        panic!("missing content type must reject multipart extraction");
    };

    assert!(matches!(error, TypedMultipartError::InvalidRequest { .. }));
    assert!(std::error::Error::source(&error).is_some());
}

#[tokio::test]
async fn malformed_multipart_body_exposes_stream_source_error() {
    let request = Request::builder()
        .method("POST")
        .uri("/text")
        .header("content-type", "multipart/form-data; boundary=broken")
        .body(Body::from(
            "--broken\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nunterminated",
        ))
        .unwrap();

    let Err(error) = TypedMultipart::<TextReq>::from_request(request, &()).await else {
        panic!("unterminated multipart body must reject extraction");
    };

    assert!(matches!(
        error,
        TypedMultipartError::InvalidRequestBody { .. }
    ));
    assert!(std::error::Error::source(&error).is_some());
}

#[rstest::rstest]
// Within `limit = "4B"` (read AFTER `field_name`) → parsed.
#[case::within_limit(None, b"abcd".as_slice(), 200)]
// Over the 4-byte limit → 413: the limit is no longer dropped.
#[case::over_limit(None, b"abcde".as_slice(), 413)]
// `strict` (read AFTER `rename_all`) rejects an unknown part next to a
// valid `payload` (non-strict would answer 200) …
#[case::strict_unknown(Some("other"), b"abcd".as_slice(), 400)]
// … including the skipped field's camelCase name (serde never reads it).
#[case::skipped_field_is_unknown(Some("skippedCache"), b"abcd".as_slice(), 400)]
fn generic_multipart_honours_every_attribute_key(
    #[case] unknown: Option<&str>,
    #[case] payload: &[u8],
    #[case] status: u64,
) {
    install_router_once();
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut parts: Vec<(&str, &[u8])> = vec![("payload", payload)];
    parts.extend(unknown.map(|field| (field, b"x".as_slice())));
    let wire = encode_multipart_texts("----GenericBoundary", "/generic", &parts);
    let (header, body) = decode_wire(&dispatch_from_bytes(wire, &runtime));
    assert_eq!(header["status"].as_u64(), Some(status), "header={header:#}");
    if let Some(field) = unknown {
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains(&format!("Unknown field: `{field}`")),
            "body={text}"
        );
    } else if status == 200 {
        let json: Value = ::serde_json::from_slice(&body).expect("response is JSON");
        assert_eq!(json["text_len"].as_u64(), Some(4));
    }
}
