//! Runtime half of the `docs_url` / `redoc_url` / `spec_url` routes that
//! `vespera!` emits (private: only generated code names it).
//!
//! Each route keeps its document in a `static` [`CachedDocument`](crate::__docs::CachedDocument) with two
//! representations, each built once and then served for the rest of the
//! process as a `&'static` body with its own strong `ETag`:
//!
//! * **identity** — the Swagger UI / ReDoc page rendered from the spec, or the
//!   spec itself, built on the first request that wants it;
//! * **gzip** (`Content-Encoding: gzip`) — chosen when the request's
//!   `Accept-Encoding` allows it ([`accepts_gzip`](crate::__docs::accepts_gzip)). `vespera!` compresses the
//!   document at compile time ([`Gzip::Static`](crate::__docs::Gzip::Static), a
//!   [`Precompressed`](crate::__docs::Precompressed) bundle:
//!   the binary compresses nothing); a `merge = [...]` spec, only known at
//!   runtime, is compressed once on its first gzip request ([`Gzip::Lazy`](crate::__docs::Gzip::Lazy)).
//!
//! # Cost of a runtime-merged document ([`Gzip::Lazy`](crate::__docs::Gzip::Lazy))
//!
//! Measured on `examples/axum-example`'s 208 KiB spec (release build): one
//! compression takes about 2.1 ms and happens once per document per process.
//! Both representations are then kept for the life of the process: per
//! document about 208 KiB of identity text plus 17 KiB of gzip, so 625 KiB +
//! 52 KiB for the three routes (a compile-time document keeps neither on the
//! heap: both are `&'static` data of the binary).
//! [`CachedDocument::prepare`](crate::__docs::CachedDocument::prepare) moves
//! that one-time build (merge, render, compress) from the async worker to the
//! blocking pool.
//!
//! Every response carries `Vary: accept-encoding`. A request whose
//! `If-None-Match` names the tag of the representation it would get (or `*`)
//! gets `304 Not Modified` and no body, so a browser re-fetching an unchanged
//! spec or page transfers no document bytes. A request without
//! `Accept-Encoding` (an in-process JNI / FFI fetch) always gets identity.

use std::{
    borrow::Cow,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::{
    body::Body,
    extract::Request,
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{
            ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
            VARY,
        },
    },
    response::Response,
};
/// The compressor of [`Gzip::Lazy`] (deterministic: fixed level, no `MTIME`).
pub use vespera_core::gzip::gzip;

/// A document served by one generated docs route (see the module docs).
pub struct CachedDocument {
    identity: OnceLock<Variant>,
    gzip: OnceLock<Variant>,
    /// Set by the one [`Self::prepare`] that started the blocking-pool build
    /// of the representation (identity, gzip); see `start_build`.
    build_started: [AtomicBool; 2],
}

/// Where the gzip representation of a document comes from.
#[derive(Clone, Copy)]
pub enum Gzip {
    /// Compressed by `vespera!` at compile time (a [`Precompressed`] slot).
    Static(&'static [u8]),
    /// Compressed from the identity document by this function on the first
    /// gzip request (the runtime-merged spec and its pages).
    Lazy(fn(&[u8]) -> Vec<u8>),
}

/// One representation: its body, strong `ETag` and `Content-Length`.
struct Variant {
    body: Cow<'static, [u8]>,
    /// The body length, sent on `200` and `304` alike (RFC 9110 §8.6 allows it
    /// on a `304` only with the value a `200` would carry; built once, so no
    /// response formats it).
    ///
    /// On a `304` it reaches in-process (JNI / FFI) and HTTP/2 clients. hyper's
    /// HTTP/1 encoder leaves `Content-Length` off every `304` (silently: its
    /// `warn!` needs hyper's unstable `tracing` cfg), which the RFC allows
    /// too. Leaving it out here would not be better: axum then inserts
    /// `content-length: 0` for the empty body, the one value a `304` must not
    /// carry, and that is what the in-process and HTTP/2 clients would see.
    length: HeaderValue,
    /// `"<fnv1a-64 of the body, 16 hex digits>-<length, hex><suffix>"`.
    etag: HeaderValue,
}

impl Variant {
    fn new(body: Cow<'static, [u8]>, suffix: &str) -> Self {
        let etag = format!("\"{:016x}-{:x}{suffix}\"", fnv1a64(&body), body.len());
        Self {
            etag: HeaderValue::try_from(etag)
                .expect("hex digits, a fixed suffix and quotes are a valid header value"),
            length: HeaderValue::from(body.len()),
            body,
        }
    }
}

/// Suffix of the gzip representation's `ETag`: the two tags of one document
/// never compare equal, even under the weak comparison.
const GZIP_TAG_SUFFIX: &str = "-gzip";

impl CachedDocument {
    /// An empty slot; each representation is built by the first
    /// [`Self::respond`] that selects it.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            identity: OnceLock::new(),
            gzip: OnceLock::new(),
            build_started: [AtomicBool::new(false), AtomicBool::new(false)],
        }
    }

    /// The response to `request`: `200` with the representation its
    /// `Accept-Encoding` selects (the identity document built by `build` on
    /// first use, or the gzip one from `compressed`) as `content_type`, or `304`
    /// without a body when `If-None-Match` names that representation's tag.
    /// All carry the `ETag`, `Vary: accept-encoding` and the representation's
    /// `Content-Length` (`HEAD` keeps it; axum would format a length per
    /// response, and `0` on a `304`).
    ///
    /// Takes the request by reference (the route's `Request` extractor moves
    /// it, so no header map is cloned) and allocates no more than a plain
    /// `(headers, &'static str)` response does: the body and every header
    /// value are shared, never copied.
    pub fn respond(
        &'static self,
        request: &Request,
        content_type: &'static str,
        build: fn() -> Cow<'static, str>,
        compressed: Gzip,
    ) -> Response {
        let gzipped = accepts_gzip(request.headers());
        let variant = self.variant(gzipped, build, compressed);
        let mut response = if if_none_match(request.headers(), &variant.etag) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
        } else {
            let body: &'static [u8] = &variant.body;
            let mut response = Response::new(Body::from(body));
            let headers = response.headers_mut();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
            if gzipped {
                headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            }
            response
        };
        let headers = response.headers_mut();
        headers.insert(ETAG, variant.etag.clone());
        headers.insert(CONTENT_LENGTH, variant.length.clone());
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
        response
    }

    /// Build the representation `request` selects on the blocking pool when
    /// it is a runtime-built one ([`Gzip::Lazy`]: merging the specs, rendering
    /// the page and compressing it take milliseconds; or the gzip of a served
    /// document whose compile-time slot is empty) that no request built
    /// yet, so the [`Self::respond`] that follows finds it ready and the async
    /// worker never runs that build. Awaited once per representation per
    /// process; afterwards (and for a compile-time document, which
    /// [`Self::respond`] builds in place from static data) it returns at once
    /// without allocating.
    ///
    /// Outside a Tokio runtime, or when the build task does not finish (it
    /// panicked, or the runtime is shutting down), nothing is built here and
    /// [`Self::respond`] builds the representation in place as before.
    ///
    /// Only the FIRST request for a representation starts a build task and
    /// waits for it. Requests that arrive while it is queued or running skip
    /// it: their [`Self::respond`] waits for the build in progress, or runs
    /// it in place when the task has not started yet. So a burst of first
    /// requests costs one blocking-pool thread, not one per request, and
    /// while the blocking pool is saturated (every thread held by blocked
    /// work, the build task queued behind it) only that first request waits
    /// for the pool — the next one builds the document on its worker, as
    /// every request did before the build moved to the pool.
    ///
    /// The returned future does not borrow `request` (a `&Request` is not
    /// `Send`: the body is not `Sync`), so a handler awaiting it stays `Send`.
    pub fn prepare(
        &'static self,
        request: &Request,
        build: fn() -> Cow<'static, str>,
        compressed: Gzip,
    ) -> impl Future<Output = ()> + Send + use<> {
        let building = self.start_build(request.headers(), build, compressed);
        async move {
            if let Some(building) = building {
                let _ = building.await;
            }
        }
    }

    /// The blocking-pool task building the representation `headers` select,
    /// when [`Self::prepare`] has one to wait for.
    fn start_build(
        &'static self,
        headers: &HeaderMap,
        build: fn() -> Cow<'static, str>,
        compressed: Gzip,
    ) -> Option<tokio::task::JoinHandle<()>> {
        // A compile-time member is served from static data: nothing to build.
        if matches!(compressed, Gzip::Static(bytes) if !bytes.is_empty()) {
            return None;
        }
        if self.identity.get().is_some() && self.gzip.get().is_some() {
            return None;
        }
        let gzipped = accepts_gzip(headers);
        // An EMPTY compile-time slot of a served document is compressed at
        // run time on its first gzip request (see `gzip_variant`): that one
        // build belongs on the blocking pool like a `Lazy` one. Its identity
        // representation is static text.
        if !gzipped && matches!(compressed, Gzip::Static(_)) {
            return None;
        }
        let slot = if gzipped { &self.gzip } else { &self.identity };
        if slot.get().is_some() {
            return None;
        }
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        // One build task per representation (see `prepare`). Never reset: a
        // task that was cancelled or panicked leaves the build to `respond`.
        if self.build_started[usize::from(gzipped)].swap(true, Ordering::Relaxed) {
            return None;
        }
        Some(runtime.spawn_blocking(move || {
            self.variant(gzipped, build, compressed);
        }))
    }

    /// The gzip (`gzipped`) or identity representation, built on first use.
    fn variant(
        &'static self,
        gzipped: bool,
        build: fn() -> Cow<'static, str>,
        compressed: Gzip,
    ) -> &'static Variant {
        if gzipped {
            self.gzip_variant(build, compressed)
        } else {
            self.identity_variant(build)
        }
    }

    fn identity_variant(&'static self, build: fn() -> Cow<'static, str>) -> &'static Variant {
        self.identity.get_or_init(|| {
            let body = match build() {
                Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
                Cow::Owned(text) => Cow::Owned(text.into_bytes()),
            };
            Variant::new(body, "")
        })
    }

    fn gzip_variant(
        &'static self,
        build: fn() -> Cow<'static, str>,
        compressed: Gzip,
    ) -> &'static Variant {
        self.gzip.get_or_init(|| {
            let body = match compressed {
                Gzip::Static(bytes) if !bytes.is_empty() => Cow::Borrowed(bytes),
                // An empty slot for a document that is served after all: the
                // compile-time check of the bundle cannot see which slots a
                // router serves, and an empty body with `Content-Encoding:
                // gzip` is no document. Compressed here instead.
                Gzip::Static(_) => Cow::Owned(gzip(&self.identity_variant(build).body)),
                Gzip::Lazy(compress) => Cow::Owned(compress(&self.identity_variant(build).body)),
            };
            Variant::new(body, GZIP_TAG_SUFFIX)
        })
    }
}

impl Default for CachedDocument {
    fn default() -> Self {
        Self::new()
    }
}

/// The gzip members `vespera!` compressed at compile time, one per document
/// (empty when the route is not configured).
///
/// The bundle file is three slots, each a little-endian `u32` length and that
/// many bytes: the spec, the Swagger UI page, the ReDoc page.
#[derive(Clone, Copy, Debug)]
pub struct Precompressed {
    /// The `spec_url` document.
    pub spec: &'static [u8],
    /// The `docs_url` page.
    pub swagger_ui: &'static [u8],
    /// The `redoc_url` page.
    pub redoc: &'static [u8],
}

impl Precompressed {
    /// Split `bundle` into its slots (evaluated at compile time by the
    /// generated `const`, so a malformed bundle is a compile error).
    ///
    /// A bundle is written by `vespera!` into the build directory and read
    /// back by `include_bytes!`: a file corrupted in between (a truncated
    /// write, a zero-filled file after a crash, another tool's bytes under
    /// the same name) must not become the body a client is sent. Every
    /// non-empty slot is checked to be one gzip member (`member`), and a
    /// bundle that serves no document at all is rejected: `vespera!` writes
    /// none for a router without docs routes.
    ///
    /// A corrupted bundle does not compile (the generated item is a `const`):
    ///
    /// ```compile_fail
    /// // A zero-filled file: three empty slots.
    /// const BUNDLE: vespera::__docs::Precompressed =
    ///     vespera::__docs::Precompressed::parse(&[0; 12]);
    /// ```
    ///
    /// ```compile_fail
    /// // A slot that is no gzip member.
    /// const BUNDLE: vespera::__docs::Precompressed =
    ///     vespera::__docs::Precompressed::parse(b"\x05\0\0\0hello\0\0\0\0\0\0\0\0");
    /// ```
    ///
    /// # Panics
    ///
    /// When `bundle` is not exactly three length-prefixed slots, holds no
    /// document, or a slot is not a plausible gzip member.
    #[must_use]
    pub const fn parse(bundle: &'static [u8]) -> Self {
        let (spec, rest) = slot(bundle);
        let (swagger_ui, rest) = slot(rest);
        let (redoc, rest) = slot(rest);
        assert!(
            rest.is_empty(),
            "vespera: trailing bytes in the gzip bundle"
        );
        assert!(
            !(spec.is_empty() && swagger_ui.is_empty() && redoc.is_empty()),
            "vespera: the gzip bundle holds no document (corrupted build cache: delete target/vespera)"
        );
        Self {
            spec: member(spec),
            swagger_ui: member(swagger_ui),
            redoc: member(redoc),
        }
    }
}

/// The shortest gzip member: a 10-byte header, an empty deflate stream (2
/// bytes) and the 8-byte trailer.
const MIN_MEMBER: usize = 20;

/// The most bytes one compressed byte can inflate to (deflate's limit, 1032:1).
const MAX_RATIO: usize = 1032;

/// `slot` checked: empty (its document is not served) or one gzip member as
/// `vespera_core::gzip` writes it — the magic and the deflate method, room for
/// header and trailer, and a trailer `ISIZE` (the document's length) that is
/// neither zero (no served document is empty) nor more than the compressed
/// bytes can inflate to.
const fn member(slot: &'static [u8]) -> &'static [u8] {
    if slot.is_empty() {
        return slot;
    }
    assert!(
        slot.len() >= MIN_MEMBER && slot[0] == 0x1f && slot[1] == 0x8b && slot[2] == 8,
        "vespera: a slot of the gzip bundle is not a gzip member (corrupted build cache: delete target/vespera)"
    );
    let end = slot.len();
    let size = u32::from_le_bytes([slot[end - 4], slot[end - 3], slot[end - 2], slot[end - 1]]);
    assert!(
        size != 0 && size as usize / MAX_RATIO <= end,
        "vespera: a gzip member of the bundle has an implausible length (corrupted build cache: delete target/vespera)"
    );
    slot
}

/// The first length-prefixed slot of `bytes` and what follows it.
const fn slot(bytes: &'static [u8]) -> (&'static [u8], &'static [u8]) {
    assert!(bytes.len() >= 4, "vespera: truncated gzip bundle");
    let (len, rest) = bytes.split_at(4);
    let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
    assert!(rest.len() >= len, "vespera: truncated gzip bundle");
    rest.split_at(len)
}

/// 64-bit FNV-1a: stable across Rust releases and platforms, so the tag of an
/// unchanged document survives a rebuild (a client keeps its cached copy).
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Whether the `Accept-Encoding` fields prefer gzip to identity
/// (RFC 9110 §12.5.3).
///
/// gzip (or its alias `x-gzip`, else `*`) must carry a non-zero qvalue, and
/// one at least as high as identity's when identity is listed (or covered by
/// `*`); an unlisted identity stays acceptable without outranking gzip. A
/// coding listed twice keeps its lowest qvalue, so a refusal always wins. No
/// field, an empty field, an element with a malformed qvalue (ignored) or a
/// field that is not visible ASCII (skipped) never selects gzip on its own.
#[must_use]
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    let (mut gzip, mut identity, mut any) = (None, None, None);
    for field in headers.get_all(ACCEPT_ENCODING) {
        let Ok(field) = field.to_str() else {
            continue;
        };
        for element in field.split(',') {
            let mut parts = element.split(';');
            let coding = parts.next().unwrap_or_default().trim();
            let Some(q) = qvalue(parts) else {
                continue;
            };
            let slot =
                if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                    &mut gzip
                } else if coding.eq_ignore_ascii_case("identity") {
                    &mut identity
                } else if coding == "*" {
                    &mut any
                } else {
                    continue;
                };
            *slot = Some(slot.map_or(q, |old: u16| old.min(q)));
        }
    }
    let gzip = gzip.or(any).unwrap_or(0);
    gzip > 0 && identity.or(any).is_none_or(|identity| gzip >= identity)
}

/// The qvalue (in thousandths) among an element's `;`-separated parameters:
/// `1000` without a `q`, `None` when a `q` is malformed (`qvalue = ( "0" [
/// "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )`).
fn qvalue<'a>(parameters: impl Iterator<Item = &'a str>) -> Option<u16> {
    for parameter in parameters {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("q") {
            continue;
        }
        let value = value.trim();
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let thousandths = fraction
            .bytes()
            .chain(std::iter::repeat(b'0'))
            .take(3)
            .fold(0u16, |value, digit| value * 10 + u16::from(digit - b'0'));
        return match whole {
            "0" => Some(thousandths),
            "1" if thousandths == 0 => Some(1000),
            _ => None,
        };
    }
    Some(1000)
}

/// Whether any `If-None-Match` field matches `etag` (RFC 9110 §13.1.2): `*`,
/// or a listed entity tag whose opaque part equals ours under the weak
/// comparison (`W/"x"` matches `"x"`). A malformed list matches nothing from
/// the first malformed element on, so the full document is sent.
fn if_none_match(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let ours = etag.as_bytes();
    let opaque = &ours[1..ours.len() - 1];
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .any(|value| list_matches(value.as_bytes(), opaque))
}

fn list_matches(mut list: &[u8], opaque: &[u8]) -> bool {
    loop {
        let start = list
            .iter()
            .position(|byte| !matches!(byte, b' ' | b'\t' | b','))
            .unwrap_or(list.len());
        list = &list[start..];
        let Some(&first) = list.first() else {
            return false;
        };
        if first == b'*' {
            return true;
        }
        let tag = list.strip_prefix(b"W/").unwrap_or(list);
        let Some(quoted) = tag.strip_prefix(b"\"") else {
            return false;
        };
        let Some(end) = quoted.iter().position(|&byte| byte == b'"') else {
            return false;
        };
        if &quoted[..end] == opaque {
            return true;
        }
        list = &quoted[end + 1..];
    }
}

#[cfg(test)]
mod tests;
