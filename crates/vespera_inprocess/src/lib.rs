//! In-process transport: dispatch HTTP-like requests through an axum
//! [`Router`] without a TCP socket.
//!
//! The dispatch core is **transport-agnostic**: it has no JNI dependency
//! and knows no particular host.  The foreign-host surfaces are feature-
//! gated: the stable C ABI (`ffi` module, feature `ffi`) and the shared
//! host runtime (`runtime` module, feature `runtime`, used by JNI and the
//! C ABI).  It exposes two API layers on top of a single shared dispatch
//! core:
//!
//! 1. **Direct API** — [`dispatch()`] / [`dispatch_typed`] /
//!    [`dispatch_owned`] drive a [`Router`] with a [`RequestEnvelope`]
//!    and return a [`ResponseEnvelope`].  Bodies on this path are
//!    UTF-8 text only; if the upstream response body is not valid
//!    UTF-8 (binary content), [`ResponseEnvelope::body`] is the
//!    empty string.  Callers that need raw bytes must use the
//!    binary wire API below.
//!
//!    This API is intended for **in-process Rust embedding** where a
//!    typed envelope is convenient.  It is not the throughput-oriented
//!    path: the response headers are materialised into an owned
//!    `BTreeMap<String, HeaderValue>` and the body is decoded to a
//!    `String`.  **FFI / high-throughput callers should prefer the
//!    binary wire API** ([`dispatch_from_bytes`] / [`dispatch_into`]),
//!    which borrows the wire header, serialises response headers
//!    straight from the `http::HeaderMap`, and carries the body as raw
//!    bytes (no UTF-8 round-trip).  Within the direct API itself,
//!    prefer [`dispatch_owned`] over [`dispatch()`] / [`dispatch_typed`]
//!    to avoid copying the request body.
//!
//!    Header values on this path are plain Rust strings, but they follow
//!    the binary wire header's Latin-1 mapping, not a UTF-8 pass-through.
//!    A request value whose chars are all `<= U+00FF` maps one `char` to
//!    one byte (`"café"` arrives as `63 61 66 E9`); a value with a wider
//!    `char` keeps its UTF-8 bytes. A response value byte `>= 0x80` becomes
//!    one `char` (UTF-8 `résumé` appears as `rÃ©sumÃ©`). ASCII is unaffected.
//!
//! 2. **Binary wire API** — [`dispatch_from_bytes`] is the
//!    zero-overhead FFI entry point.  Wire format (request and
//!    response use the same layout):
//!
//!    ```text
//!    bytes 0..4      : u32 BE = header_json byte length N
//!    bytes 4..4+N    : UTF-8 JSON
//!                        (request)  { "v":1, "method", "path",
//!                                     "query"?, "headers"?, "app"?,
//!                                     "remote_addr"?, "scheme"?,
//!                                     "principal"? }
//!                        (response) { "v":1, "status", "headers",
//!                                     "metadata", "validation_errors"? }
//!    bytes 4+N..end  : raw body bytes (UTF-8 text or binary —
//!                       no encoding applied)
//!    ```
//!
//!    The non-panic failure modes (listed on [`dispatch_from_bytes`]:
//!    malformed wire, unknown app, over-cap request, timeout, …) return a
//!    valid wire-format response so the caller's decoder never has to
//!    special-case errors.  A handler
//!    panic becomes a `500` wire only on the JNI and C ABI entry points;
//!    the Rust `dispatch_*` and `dispatch_*streaming*` functions let it
//!    unwind to the caller.
//!
//! # Security: default `Content-Type`
//!
//! On every API layer a request body that carries no `Content-Type`
//! reaches the router with `content-type: application/json` (when the
//! body is non-empty; bidirectional streaming, whose body is not visible
//! up front, unless the headers declare `content-length: 0`), unless the
//! process turned that default off (`set_default_json_content_type(false)`,
//! `VESPERA_DEFAULT_JSON_CONTENT_TYPE=false`, or
//! `vespera_configure_default_json_content_type(0)`).  axum's
//! `Json<T>` therefore accepts it, so its content-type check is **no
//! CSRF defence** behind a host that forwards browser requests: a
//! cross-site "simple" request (e.g. `fetch` of an untyped `Blob`) sends
//! no `Content-Type` and no preflight.  Rely on the host's CSRF
//! protection, `SameSite` session cookies or an `Origin` /
//! `Sec-Fetch-Site` / custom-header check; a handler-side `Content-Type`
//! check sees the defaulted value.
//!
//! # Example (direct)
//!
//! ```ignore
//! let response = dispatch_typed(router, &envelope).await;
//! ```
//!
//! # Example (binary wire / FFI)
//!
//! ```ignore
//! // At init time (e.g. JNI_OnLoad, DllMain, _start)
//! vespera_inprocess::register_app(|| create_app());
//!
//! // On each FFI call
//! let response_bytes =
//!     vespera_inprocess::dispatch_from_bytes(request_bytes, &runtime);
//! ```
//!
//! # Router caching semantics
//!
//! [`register_app`] invokes the supplied factory **once** at
//! registration time and stores the resulting [`Router`] for the life of
//! the process.  Each thread that dispatches to it keeps one
//! [`Router::clone`] of its own, so a dispatch neither rebuilds nor clones
//! the router.
#![cfg_attr(docsrs, feature(doc_cfg))]

/// Run `$body` (an `async` block body) inside a `vespera.dispatch` span with
/// the given `mode` when the `tracing` feature is on; expands to the bare
/// `$body` — byte-identical to the uninstrumented code, `$mode` never
/// evaluated — when it is off.
#[cfg(feature = "tracing")]
macro_rules! traced {
    ($mode:expr, $body:block) => {
        $crate::obs::instrument($mode, move || async move $body).await
    };
}
#[cfg(not(feature = "tracing"))]
macro_rules! traced {
    ($mode:expr, $body:block) => {
        $body
    };
}

mod app_names;
mod bounded;
mod buffered;
mod cancel;
mod config;
mod direct;
mod dispatch;
mod envelope;
// Stable C ABI (feature `ffi`): `vespera_dispatch` & co. plus
// `ffi_app!` / `ffi_apps!`; header in `include/vespera.h`.
// SAFETY SCOPE: the C entry points dereference host-supplied pointers.
#[cfg(feature = "ffi")]
#[cfg_attr(docsrs, doc(cfg(feature = "ffi")))]
#[allow(unsafe_code)]
pub mod ffi;
mod header_latin1;
mod internal;
mod known_headers;
#[cfg(feature = "tracing")]
mod obs;
// A thread's private wake-up flag (host `block_on` driver, request producer).
mod park;
mod principal;
mod registry;
// Shared host runtime (feature `runtime`) used by JNI and the C ABI.
#[cfg(feature = "runtime")]
#[cfg_attr(docsrs, doc(cfg(feature = "runtime")))]
pub mod runtime;
mod streaming;
#[cfg(test)]
mod test_child;
// WebSockets of requests without a connection (feature `ws`), for JNI.
mod wire;
#[cfg(feature = "ws")]
#[cfg_attr(docsrs, doc(cfg(feature = "ws")))]
pub mod ws;

#[doc(hidden)]
pub use app_names::{__app_names_unique, __app_names_valid};
/// Re-export `axum::Router` so consumers don't need a direct axum dependency.
pub use axum::Router;
pub use bounded::DISPATCH_TIMEOUT_MSG;
/// For `vespera_jni`.
#[doc(hidden)]
pub use bounded::request_alloc_failed_msg as __request_alloc_failed_msg;
/// For `vespera_jni`.
#[doc(hidden)]
pub use buffered::WireResponse as __WireResponse;
pub use cancel::{cancel, cancellable, cancellable_in_flight};
/// For `ffi_apps!` and `vespera_jni`.
#[doc(hidden)]
pub use config::warn as __warn;
pub use config::{
    DEFAULT_DEFAULT_JSON_CONTENT_TYPE, DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
    DEFAULT_MAX_REQUEST_BYTES, DEFAULT_MAX_STREAMING_REQUEST_PRODUCERS,
    DEFAULT_STREAMING_CHANNEL_CAPACITY, DEFAULT_STREAMING_CHUNK_BYTES, default_json_content_type,
    dispatch_timeout, effective_streaming_channel_capacity, max_buffered_response_bytes,
    max_request_bytes, max_streaming_request_bytes, max_streaming_request_producers,
    request_exceeds_limit, set_default_json_content_type, set_dispatch_timeout,
    set_max_buffered_response_bytes, set_max_request_bytes, set_max_streaming_request_bytes,
    set_max_streaming_request_producers, set_streaming_channel_capacity, set_streaming_chunk_bytes,
    streaming_channel_capacity, streaming_chunk_bytes,
};
pub use config::{
    DEFAULT_DIRECT_STASH_MAX_ENTRIES, DEFAULT_DIRECT_STASH_TTL, DIRECT_STASH_BUFFERED_RESPONSES,
    DIRECT_STASH_FALLBACK_MAX_BYTES, default_direct_stash_max_bytes, direct_stash_max_bytes,
    direct_stash_max_entries, direct_stash_ttl, set_direct_stash_max_bytes,
    set_direct_stash_max_entries, set_direct_stash_ttl,
};
pub use config::{
    DEFAULT_STREAMING_INLINE_PULLS, set_streaming_inline_pulls, streaming_inline_pulls,
};
pub use direct::{
    DirectWriteResult, MIN_DIRECT_OUT_BYTES, PendingDirectResponse, ResumableDirectWrite,
    resumable_from_wire,
};
/// For `vespera_jni`.
#[doc(hidden)]
pub use dispatch::dispatch_apart as __dispatch_apart;
pub use dispatch::{
    check_ingress_cap, dispatch, dispatch_from_bytes, dispatch_from_bytes_async, dispatch_into,
    dispatch_into_async, dispatch_into_async_borrowed, dispatch_into_async_borrowed_resumable,
    dispatch_owned, dispatch_typed,
};
pub use envelope::{
    HeaderValue, RequestEnvelope, ResponseEnvelope, ResponseMetadata, error_envelope,
};
pub use principal::{
    INSUFFICIENT_SCOPE_MSG, InsufficientScope, MISSING_PRINCIPAL_MSG, MissingPrincipal, Principal,
    PrincipalData, SPRING_SCOPE_PREFIX,
};
pub use registry::{DEFAULT_APP_NAME, register_app, register_app_named, try_register_app_named};
pub use streaming::{
    REQUEST_PRODUCER_JOIN_GRACE, RequestChunk, StreamAbort, StreamOutcome,
    dispatch_bidirectional_streaming, dispatch_bidirectional_streaming_closing,
    dispatch_bidirectional_streaming_with_header,
    dispatch_bidirectional_streaming_with_header_closing, dispatch_streaming_async,
    dispatch_streaming_with_header_async, dispatch_streaming_with_outcome_async,
};
pub use wire::{
    MAX_PRINCIPAL_ENTRIES, MAX_REQUEST_HEADERS, error_wire, handler_ran_error_wire,
    panic_error_wire,
};

/// Bench-only surface for the same-run hand-rolled vs `serde_json` A/B in
/// `benches/dispatch.rs` (the `wire_header_serde` criterion group).
///
/// **Not a stable public API** — these thin wrappers exist purely so the
/// criterion harness (a separate compilation target that can only see
/// `pub` items) can call both the hand-rolled and the retained
/// `serde_json` wire-header paths in the same measurement run.  Hidden
/// from docs; do not depend on it.
#[cfg(any(test, feature = "bench-support"))]
#[doc(hidden)]
pub mod bench_support {
    pub use crate::internal::{bench_build_request_new, bench_build_request_old};
    pub use crate::wire::hoist::{bench_hoist_new, bench_hoist_old};
    pub use crate::wire::{
        bench_parse_hand, bench_parse_hand_repr, bench_parse_serde, bench_parse_serde_repr,
        bench_write_hand, bench_write_serde,
    };
}
