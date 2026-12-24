//! Differential test: one axum `Router`, the same requests, once over a real
//! HTTP/1.1 connection (`axum::serve` = hyper on a loopback socket) and once
//! through every in-process entry point. Status, headers, body and everything
//! the handler saw must agree.
//!
//! The requests are a fixed product of odd inputs plus a seeded pseudo-random
//! mix, so a failure names its case and repeats on every run.
//!
//! ## Differences that are by design
//!
//! Each is applied by one named function below, so a new difference fails
//! instead of being normalised away:
//!
//! 1. **Connection-level headers** ([`CONNECTION_HEADERS`]): hyper adds `date`,
//!    `connection` and `transfer-encoding` to responses; the embedding host owns
//!    them in-process. The client's own `connection: close` never reaches the
//!    in-process request.
//! 2. **Message framing** ([`http_framing`]): HTTP/1.1 cannot carry a body on a
//!    `204` or `304` response, or on a `2xx` answer to `CONNECT`, so hyper drops
//!    it, and with it the `content-length: 0` axum computes for a `304`;
//!    in-process hands the host what the router answered, and the host frames it.
//! 3. **Default content type** ([`with_default_content_type`]): a non-empty
//!    request body without `content-type` is `application/json` in-process
//!    (`default_json_content_type`); the bidirectional mode, which cannot see
//!    its body up front, also defaults an empty one of undeclared length.
//! 4. **Refusals** ([`refused_by_hyper`] / [`refused_in_process`]): both sides
//!    refuse the same requests before the router runs, but hyper answers an
//!    empty `400` (`414` for an over-long target), in-process `405` for a
//!    method that is no token and `400` otherwise, each with a message.
//! 5. **Whitespace around a header value** is stripped by an HTTP parser, not
//!    by the wire (a host passes values it already parsed), so no case here has
//!    any.
//! 6. **The text envelope** ([`without_order`], [`as_text`]): its request headers
//!    are a `HashMap`, so the order of different names is not the client's, and
//!    its response body is a `String`, empty for one that is not UTF-8.
//! 7. **Event streams in a direct write** ([`refused_by_direct_write`]):
//!    `dispatch_into*` cannot hand a `text/event-stream` body that may never end
//!    back to the caller, so it answers `500` without reading it.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::ops::ControlFlow;
use std::sync::Mutex;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use bytes::Bytes;
use http_body_util::BodyExt;
use vespera_inprocess::{
    DirectWriteResult, HeaderValue as EnvelopeValue, RequestChunk, RequestEnvelope,
    ResumableDirectWrite, dispatch_bidirectional_streaming, dispatch_from_bytes_async,
    dispatch_into_async, dispatch_into_async_borrowed, dispatch_into_async_borrowed_resumable,
    dispatch_streaming_async, dispatch_typed, register_app,
};

/// Response headers that belong to the HTTP connection (difference 1).
const CONNECTION_HEADERS: [&str; 3] = ["connection", "date", "transfer-encoding"];

// ── What the handler saw ─────────────────────────────────────────────

/// Header fields in map order, repeated values expanded.
type Fields = Vec<(String, Vec<u8>)>;

/// Everything a handler can read from the request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    route: &'static str,
    params: Vec<(String, String)>,
    method: String,
    uri: String,
    scheme: Option<String>,
    authority: Option<String>,
    path: String,
    query: Option<String>,
    headers: Fields,
    body: Vec<u8>,
}

/// The request the last handler ran for (the test sends one at a time).
static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

fn fields(headers: &HeaderMap) -> Fields {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}

async fn record(route: &'static str, params: Vec<(String, String)>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = body.collect().await.map_or_else(
        |_| b"<request body error>".to_vec(),
        |body| body.to_bytes().to_vec(),
    );
    let mut headers = fields(&parts.headers);
    // Difference 1: only the socket client sends `connection`.
    headers.retain(|(name, _)| name != "connection");
    let reply = parts
        .headers
        .get("x-reply")
        .map_or(0, |value| usize::from(value.as_bytes()[0] - b'a'));
    *SEEN.lock().unwrap() = Some(Seen {
        route,
        params,
        method: parts.method.as_str().to_owned(),
        uri: parts.uri.to_string(),
        scheme: parts.uri.scheme_str().map(str::to_owned),
        authority: parts.uri.authority().map(ToString::to_string),
        path: parts.uri.path().to_owned(),
        query: parts.uri.query().map(str::to_owned),
        headers,
        body,
    });
    replies()[reply]()
}

// ── Response shapes, picked by the request's `x-reply` header ────────

/// A body of three frames that announces no length.
fn frames() -> Body {
    Body::from_stream(futures_util::stream::iter([
        Ok::<_, std::convert::Infallible>(Bytes::from_static(b"one,")),
        Ok(Bytes::new()),
        Ok(Bytes::from_static(b"two,three")),
    ]))
}

fn replies() -> [fn() -> Response; 13] {
    [
        || "plain text".into_response(),
        || StatusCode::OK.into_response(),
        || (StatusCode::NO_CONTENT, "dropped by http").into_response(),
        || (StatusCode::NOT_MODIFIED, [(header::ETAG, "\"v1\"")]).into_response(),
        || {
            let mut headers = HeaderMap::new();
            headers.append(header::SET_COOKIE, HeaderValue::from_static("a=1; Path=/"));
            headers.append(header::SET_COOKIE, HeaderValue::from_static("b=2"));
            headers.append(header::SET_COOKIE, HeaderValue::from_static(""));
            (StatusCode::CREATED, headers, "cookies").into_response()
        },
        || {
            let name = HeaderValue::from_bytes("attachment; filename=\"한글.pdf\"".as_bytes());
            let latin1 = HeaderValue::from_bytes(b"caf\xe9 \xff");
            (
                [
                    (header::CONTENT_DISPOSITION, name.unwrap()),
                    (header::WARNING, latin1.unwrap()),
                ],
                vec![0u8, 159, 146, 150, 255],
            )
                .into_response()
        },
        || (StatusCode::IM_A_TEAPOT, frames()).into_response(),
        || Response::new(Body::from(vec![b'x'; 100_000])),
        || (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response(),
        || {
            (
                StatusCode::PARTIAL_CONTENT,
                [("X-Mixed-Case", "Kept")],
                "part",
            )
                .into_response()
        },
        // A code without a name, and a header value with quotes / backslashes /
        // a tab (all legal field content, all escaped in the JSON header).
        || {
            (
                StatusCode::from_u16(299).unwrap(),
                [(header::ETAG, "W/\"a\\b\"\t\u{7e}")],
                "odd",
            )
                .into_response()
        },
        || (StatusCode::FOUND, [(header::LOCATION, "/next?x=1")]).into_response(),
        || ([(header::CONTENT_TYPE, "text/event-stream")], frames()).into_response(),
    ]
}

fn router() -> Router {
    Router::new()
        .route("/", any(|request: Request| record("root", vec![], request)))
        .route(
            "/get",
            get(|request: Request| record("get", vec![], request)),
        )
        .route(
            "/post",
            post(|request: Request| record("post", vec![], request)),
        )
        .route(
            "/items/{id}",
            any(
                |Path(params): Path<Vec<(String, String)>>, request: Request| {
                    record("items", params, request)
                },
            ),
        )
        .route(
            "/files/{*rest}",
            any(
                |Path(params): Path<Vec<(String, String)>>, request: Request| {
                    record("files", params, request)
                },
            ),
        )
        .fallback(|request: Request| record("fallback", vec![], request))
}

// ── Cases ────────────────────────────────────────────────────────────

/// One request as a host would hand it over: raw header values (bytes) and an
/// undecoded target.
#[derive(Debug, Clone)]
struct Case {
    method: &'static str,
    target: String,
    headers: Vec<(&'static str, Vec<u8>)>,
    body: &'static [u8],
}

const METHODS: [&str; 13] = [
    "GET",
    "HEAD",
    "POST",
    "PUT",
    "DELETE",
    "OPTIONS",
    "PATCH",
    "TRACE",
    "CONNECT",
    // Extension methods, a lower-case one (methods are case-sensitive) and one
    // past the inline storage of `http::Method`.
    "PURGE",
    "get",
    "M-SEARCH",
    "VERSION-CONTROL-EXTENDED",
];

const TARGETS: [&str; 38] = [
    "/",
    "/get",
    "/post",
    "/items/42",
    "/items/42?",
    "/items/42?a=1&a=2&b",
    "/items/42?a=1?b=2",
    "/items/a%20b%2Fc%25",
    "/items/%ED%95%9C%EA%B8%80",
    // Not UTF-8 once decoded: axum's `Path` refuses it, the route still matches.
    "/items/%FF",
    "/items/%zz",
    "/items/%",
    "/items/",
    "/items",
    "//",
    "//items/42",
    "/items//42",
    "/items/42/",
    "/items/../get",
    "/./get",
    "/files/a/b/c.txt",
    "/files/a//b/",
    "/files/",
    "/items/a+b;v=1,2:3@x!$&'()*=~",
    "/items/42#fragment",
    "/items/42?q=1#fragment",
    "/get#",
    "/items/{id}",
    "/items/a|b^c`d",
    "/items/\"quoted\"",
    "/items/한글?이름=값",
    // Absolute, authority and asterisk forms (RFC 9112 section 3.2).
    "http://example.com/items/42?x=1",
    "http://example.com",
    "HTTPS://user:pw@example.com:8443/get",
    "ftp://example.com/get",
    "example.com:443",
    "*",
    "?x=1",
];

const HEADER_SETS: [&[(&str, &[u8])]; 9] = [
    &[],
    &[("host", b"example.com"), ("accept", b"*/*")],
    // Names in canonical, upper and mixed case; interned and custom names.
    &[
        ("Host", b"example.com"),
        ("X-Forwarded-For", b"203.0.113.7"),
        ("SEC-FETCH-SITE", b"same-origin"),
        ("X-Custom-Thing", b"1"),
        ("x-request-id", b"01HV2N3M4P5Q6R7S8T9V0W1X2Y"),
    ],
    // Repeats keep their order, whatever the spelling.
    &[
        ("cookie", b"a=1"),
        ("X-Multi", b"first"),
        ("Cookie", b"b=2"),
        ("x-multi", b"second"),
        ("x-multi", b""),
        ("x-multi", b"first"),
    ],
    // Empty, tab-containing, quoted, escaped.
    &[
        ("x-empty", b""),
        ("x-tab", b"a\tb"),
        ("x-quoted", b"\"a\\b\", 'c'"),
        ("if-none-match", b"W/\"67ab43\""),
    ],
    // Not ASCII: UTF-8 text, Latin-1 text and bytes that are neither.
    &[
        ("x-utf8", "한글 é".as_bytes()),
        ("x-latin1", b"caf\xe9"),
        ("x-raw", b"\x80\x9f\xa0\xff"),
    ],
    // Every token character is legal in a name.
    &[("!#$%&'*+-.^_`|~0aZ", b"token"), ("x_under", b"1")],
    &[
        ("content-type", b"text/plain; charset=utf-8"),
        (
            "sec-ch-ua",
            b"\"Chromium\";v=\"128\", \"Not;A=Brand\";v=\"24\"",
        ),
        ("sec-ch-ua-mobile", b"?0"),
        ("te", b"trailers"),
        ("upgrade-insecure-requests", b"1"),
    ],
    &[
        ("Content-Type", b"application/json"),
        ("accept-encoding", b"gzip, deflate, br, zstd"),
        ("accept-language", b"en-US,en;q=0.9"),
        ("cache-control", b"no-cache"),
        ("authorization", b"Bearer eyJhbGciOiJIUzI1NiJ9.e30.x-_"),
    ],
];

const BODIES: [&[u8]; 4] = [b"", b"{\"k\":1}", b"\x00\xff\xfe binary \r\n\r\n", b" "];

const REPLIES: [&[u8]; 13] = [
    b"a", b"b", b"c", b"d", b"e", b"f", b"g", b"h", b"i", b"j", b"k", b"l", b"m",
];

/// A small deterministic generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn pick(&mut self, len: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % len as u64).unwrap()
    }
}

fn case(
    method: &'static str,
    target: &str,
    headers: &[(&'static str, &'static [u8])],
    reply: &'static [u8],
    body: &'static [u8],
) -> Case {
    let mut headers: Vec<_> = headers
        .iter()
        .map(|&(name, value)| (name, value.to_vec()))
        .collect();
    headers.push(("x-reply", reply.to_vec()));
    if !body.is_empty() {
        // The body's length, which any host forwards too.
        headers.push(("content-length", body.len().to_string().into_bytes()));
    }
    Case {
        method,
        target: target.to_owned(),
        headers,
        body,
    }
}

/// Every target and every reply shape with the common methods, then a seeded
/// mix over all the lists.
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for target in TARGETS {
        for method in ["GET", "HEAD", "POST", "OPTIONS", "CONNECT"] {
            cases.push(case(method, target, HEADER_SETS[1], b"a", b""));
        }
    }
    for reply in REPLIES {
        for method in ["GET", "HEAD", "POST", "CONNECT"] {
            cases.push(case(method, "/items/7", HEADER_SETS[1], reply, b""));
        }
    }
    let mut rng = Rng(20_261_224);
    for _ in 0..400 {
        cases.push(case(
            METHODS[rng.pick(METHODS.len())],
            TARGETS[rng.pick(TARGETS.len())],
            HEADER_SETS[rng.pick(HEADER_SETS.len())],
            REPLIES[rng.pick(REPLIES.len())],
            BODIES[rng.pick(BODIES.len())],
        ));
    }
    // Lengths around `http::Uri`'s limit (65 534 bytes).
    for len in [65_533, 65_534, 65_535] {
        let target = format!("/items/{}", "a".repeat(len - "/items/".len()));
        cases.push(case("GET", &target, HEADER_SETS[1], b"a", b""));
    }
    // Not a token / not a field: refused on both sides.
    for method in ["", "GE T", "G\u{e9}T"] {
        cases.push(case(method, "/get", HEADER_SETS[1], b"a", b""));
    }
    for target in ["", "/a b", "/a\u{7f}", "/a\u{1}b"] {
        cases.push(case("GET", target, HEADER_SETS[1], b"a", b""));
    }
    cases.push(case("GET", "/get", &[("bad name", b"1")], b"a", b""));
    cases.push(case("GET", "/get", &[("b\u{e9}d", b"1")], b"a", b""));
    cases.push(case("GET", "/get", &[("x-bad", b"a\x01b")], b"a", b""));
    cases.push(case("GET", "/get", &[("x-bad", b"a\x7fb")], b"a", b""));
    cases
}

// ── Over the socket ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reply {
    status: u16,
    /// By name, the values of one name in order.
    headers: BTreeMap<String, Vec<Vec<u8>>>,
    body: Vec<u8>,
}

fn group(fields: impl IntoIterator<Item = (String, Vec<u8>)>) -> BTreeMap<String, Vec<Vec<u8>>> {
    let mut by_name: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    for (name, value) in fields {
        by_name.entry(name).or_default().push(value);
    }
    by_name
}

/// Undo `transfer-encoding: chunked`.
fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let line = raw.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&raw[..line]).unwrap(), 16).unwrap();
        if size == 0 {
            return body;
        }
        body.extend_from_slice(&raw[line + 2..line + 2 + size]);
        raw = &raw[line + 2 + size + 2..];
    }
}

/// Send `case` on its own connection and read the answer to the end.
fn over_http(addr: SocketAddr, case: &Case) -> Reply {
    let mut request = format!("{} {} HTTP/1.1\r\n", case.method, case.target).into_bytes();
    for (name, value) in &case.headers {
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"connection: close\r\n\r\n");
    request.extend_from_slice(case.body);

    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream.write_all(&request).unwrap();
    let mut raw = Vec::new();
    // A refused request may be answered with unread input left, which some
    // platforms report as a reset after the answer was delivered.
    let _ = stream.read_to_end(&mut raw);

    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        panic!("no answer to {case:?}: {raw:?}");
    };
    let mut lines = raw[..head_end].split(|&b| b == b'\n').map(|line| {
        line.strip_suffix(b"\r").unwrap_or(line) // the last line lost its CRLF above
    });
    let status = std::str::from_utf8(&lines.next().unwrap()[9..12])
        .unwrap()
        .parse()
        .unwrap();
    let headers = group(lines.map(|line| {
        let colon = line.iter().position(|&b| b == b':').unwrap();
        (
            String::from_utf8(line[..colon].to_ascii_lowercase()).unwrap(),
            line[colon + 1..].trim_ascii().to_vec(),
        )
    }));
    let body = if headers.contains_key("transfer-encoding") {
        dechunk(&raw[head_end + 4..])
    } else {
        raw[head_end + 4..].to_vec()
    };
    Reply {
        status,
        headers,
        body,
    }
}

// ── In process ───────────────────────────────────────────────────────

/// The servlet view of raw header bytes: one `char` per byte.
fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The wire request a host sends for `case`, in the given header casing.
fn wire(case: &Case) -> Vec<u8> {
    let quoted = |s: &str| serde_json::to_string(s).unwrap();
    let headers: Vec<String> = case
        .headers
        .iter()
        .map(|(name, value)| format!("{}:{}", quoted(name), quoted(&latin1(value))))
        .collect();
    let header = format!(
        r#"{{"v":1,"method":{},"path":{},"headers":{{{}}}}}"#,
        quoted(case.method),
        quoted(&case.target),
        headers.join(",")
    );
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire.extend_from_slice(case.body);
    wire
}

/// Decode a wire response (`tail` = body delivered beside the wire bytes).
fn decode(wire: &[u8], tail: &[u8]) -> Reply {
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    let header: serde_json::Value = serde_json::from_slice(&wire[4..4 + len]).unwrap();
    // The response mapping back: one byte per `char`.
    let bytes = |value: &serde_json::Value| -> Vec<u8> {
        let chars = value.as_str().unwrap().chars();
        chars.map(|c| u8::try_from(c).unwrap()).collect()
    };
    let headers = header["headers"].as_object().unwrap().iter();
    Reply {
        status: u16::try_from(header["status"].as_u64().unwrap()).unwrap(),
        headers: headers
            .map(|(name, value)| {
                let values = value
                    .as_array()
                    .map_or_else(|| vec![bytes(value)], |all| all.iter().map(bytes).collect());
                (name.clone(), values)
            })
            .collect(),
        body: [&wire[4 + len..], tail].concat(),
    }
}

/// `case` through every in-process entry point, each with what its handler saw.
async fn in_process(case: &Case) -> Vec<(&'static str, Reply, Option<Seen>)> {
    let input = wire(case);
    let mut out = vec![0u8; 256 * 1024];
    let mut results = Vec::new();
    let take = || SEEN.lock().unwrap().take();

    let reply = decode(&dispatch_from_bytes_async(input.clone()).await, b"");
    results.push(("dispatch_from_bytes", reply, take()));

    let DirectWriteResult::Complete(n) = dispatch_into_async(input.clone(), &mut out).await else {
        panic!("fits: {case:?}");
    };
    results.push(("dispatch_into", decode(&out[..n], b""), take()));

    let DirectWriteResult::Complete(n) = dispatch_into_async_borrowed(&input, &mut out).await
    else {
        panic!("fits: {case:?}");
    };
    results.push(("dispatch_into_borrowed", decode(&out[..n], b""), take()));

    // A small buffer: the big reply takes the resumable tail.
    let mut small = [0u8; 4096];
    let reply = match dispatch_into_async_borrowed_resumable(&input, &mut small).await {
        ResumableDirectWrite::Complete(n) => decode(&small[..n], b""),
        ResumableDirectWrite::Overflow(pending) => {
            let ResumableDirectWrite::Complete(n) = pending.write_into(&mut out).await else {
                panic!("fits: {case:?}");
            };
            decode(&out[..n], b"")
        }
    };
    results.push(("resumable", reply, take()));

    let mut body = Vec::new();
    let header = dispatch_streaming_async(input.clone(), |chunk: &[u8]| {
        body.extend_from_slice(chunk);
        ControlFlow::Continue(())
    })
    .await;
    results.push(("streaming", decode(&header, &body), take()));

    // The request body arrives in two chunks, after the wire header.
    let header_len = input.len() - case.body.len();
    let (first, second) = case.body.split_at(case.body.len() / 2);
    let mut chunks = [first.to_vec(), second.to_vec()].into_iter();
    let mut body = Vec::new();
    let header = dispatch_bidirectional_streaming(
        input[..header_len].to_vec(),
        move || {
            chunks
                .find(|chunk| !chunk.is_empty())
                .map_or(RequestChunk::End, |chunk| RequestChunk::Data(chunk.into()))
        },
        |chunk: &[u8]| {
            body.extend_from_slice(chunk);
            ControlFlow::Continue(())
        },
    )
    .await;
    results.push(("bidirectional", decode(&header, &body), take()));
    results
}

/// `case` through the text envelope, when a map of strings can carry it.
async fn through_envelope(case: &Case) -> Option<(Reply, Option<Seen>)> {
    let mut headers = std::collections::HashMap::new();
    for (name, value) in &case.headers {
        if headers
            .keys()
            .any(|seen: &String| seen.eq_ignore_ascii_case(name))
        {
            return None;
        }
        headers.insert((*name).to_owned(), latin1(value));
    }
    // The query in its own field: the other modes leave it in the path.
    let (path, query) = match case.target.split_once('?') {
        Some((path, query)) if !query.is_empty() => (path, query),
        _ => (case.target.as_str(), ""),
    };
    let envelope = RequestEnvelope {
        method: case.method.to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        headers,
        body: String::from_utf8(case.body.to_vec()).ok()?,
        ..RequestEnvelope::default()
    };
    let response = dispatch_typed(router(), &envelope).await;
    let bytes = |value: &String| value.chars().map(|c| u8::try_from(c).unwrap()).collect();
    let headers = response.headers.iter().map(|(name, value)| {
        let values = match value {
            EnvelopeValue::Single(value) => vec![bytes(value)],
            EnvelopeValue::Multi(values) => values.iter().map(bytes).collect(),
        };
        (name.clone(), values)
    });
    let reply = Reply {
        status: response.status,
        headers: headers.collect(),
        body: response.body.into_bytes(),
    };
    Some((reply, SEEN.lock().unwrap().take()))
}

// ── The by-design differences ────────────────────────────────────────

/// Difference 1: drop the connection-level response headers.
fn without_connection_headers(mut reply: Reply) -> Reply {
    for name in CONNECTION_HEADERS {
        reply.headers.remove(name);
    }
    reply
}

/// Difference 2: what HTTP/1.1 framing leaves of an in-process `reply`.
fn http_framing(method: &str, mut reply: Reply) -> Reply {
    let tunnel = method == "CONNECT" && (200..300).contains(&reply.status);
    if tunnel || matches!(reply.status, 204 | 304) {
        reply.body.clear();
    }
    let zero = reply.headers.get("content-length") == Some(&vec![b"0".to_vec()]);
    if reply.status == 304 && method != "HEAD" && zero {
        reply.headers.remove("content-length");
    }
    reply
}

/// Difference 3: the request the in-process handler of `mode` sees for `seen`.
fn with_default_content_type(mode: &str, mut seen: Seen) -> Seen {
    let typed = seen.headers.iter().any(|(name, _)| name == "content-type");
    if !typed && (!seen.body.is_empty() || mode == "bidirectional") {
        let json = b"application/json".to_vec();
        seen.headers.push(("content-type".to_owned(), json));
    }
    seen
}

/// Difference 6: `seen` with its header names sorted.
fn without_order(mut seen: Seen) -> Seen {
    seen.headers.sort_by(|(a, _), (b, _)| a.cmp(b));
    seen
}

/// Difference 6: `http` as a text envelope carries it.
fn as_text(mut http: Reply) -> Reply {
    if std::str::from_utf8(&http.body).is_err() {
        http.body.clear();
    }
    http
}

/// Difference 7: `mode` refused the event stream that `http` carried (the
/// answer to a `HEAD` has none left to carry).
fn refused_by_direct_write(mode: &str, method: &str, http: &Reply, reply: &Reply) -> bool {
    let event_stream = vec![b"text/event-stream".to_vec()];
    mode.starts_with("dispatch_into")
        && method != "HEAD"
        && http.headers.get("content-type") == Some(&event_stream)
        && reply.status == 500
        && reply.body.starts_with(b"text/event-stream needs")
}

/// Difference 4: hyper refused the request itself (an extractor's `400` has a
/// message, so a `content-length` other than `0`).
fn refused_by_hyper(reply: &Reply, seen: Option<&Seen>) -> bool {
    let empty = reply.headers.get("content-length") == Some(&vec![b"0".to_vec()]);
    seen.is_none() && empty && matches!(reply.status, 400 | 414)
}

/// Difference 4: the request was refused before the router ran.
fn refused_in_process(reply: &Reply, seen: Option<&Seen>) -> bool {
    seen.is_none() && matches!(reply.status, 400 | 405)
}

#[test]
fn in_process_dispatch_answers_like_hyper() {
    register_app(router);
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let listener = server
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    server.spawn(async move { axum::serve(listener, router()).await });
    // The bidirectional mode needs a multi-thread runtime for its producer.
    let host = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();

    let mut failures: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for case in cases() {
        let http = without_connection_headers(over_http(addr, &case));
        let http_seen = SEEN.lock().unwrap().take();
        let mut modes = host.block_on(in_process(&case));
        if let Some((reply, seen)) = host.block_on(through_envelope(&case)) {
            modes.push(("envelope", reply, seen));
        }
        for (mode, reply, seen) in modes {
            let agree = if refused_by_hyper(&http, http_seen.as_ref()) {
                refused_in_process(&reply, seen.as_ref())
            } else {
                let expected = http_seen
                    .clone()
                    .map(|seen| with_default_content_type(mode, seen));
                let framed = http_framing(case.method, reply.clone());
                if mode == "envelope" {
                    seen.clone().map(without_order) == expected.map(without_order)
                        && framed == as_text(http.clone())
                } else {
                    let refused = refused_by_direct_write(mode, case.method, &http, &reply);
                    seen == expected && (framed == http || refused)
                }
            };
            if !agree {
                failures.entry(mode).or_default().push(format!(
                    "{} {:?} {:?}\n  http       {http:?}\n  in-process {reply:?}\n  \
                     http saw       {http_seen:?}\n  in-process saw {seen:?}",
                    case.method, case.target, case.headers
                ));
            }
        }
    }
    let report = failures.iter().map(|(mode, all)| {
        let first = all[..all.len().min(3)].join("\n");
        format!("{mode}: {} differences, the first:\n{first}\n", all.len())
    });
    assert!(failures.is_empty(), "{}", report.collect::<String>());
}
