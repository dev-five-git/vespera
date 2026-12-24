/*
 * vespera.h - stable C ABI for embedding a vespera (Rust/axum) app
 * in-process.  Hand-written; `crates/vespera_inprocess/tests/ffi_header.rs`
 * keeps it in sync with the Rust symbols.
 *
 * The Rust cdylib enables `vespera = { features = ["ffi"] }` and invokes
 * `vespera::ffi_app!(create_app);` (or `vespera::ffi_apps! { ... }`), which
 * exports `vespera_init`; every other symbol below comes from the library.
 *
 * WIRE FORMAT (request and response):
 *   bytes 0..4   : u32 big-endian = header JSON length N
 *   bytes 4..4+N : UTF-8 JSON
 *                  request : {"v":1,"method","path","query"?,"headers"?,
 *                             "app"?,"remote_addr"?,"scheme"?,"principal"?}
 *                  response: {"v":1,"status","headers","metadata",
 *                             "validation_errors"?}
 *   bytes 4+N..  : raw body bytes
 * REQUEST QUERY may travel inside "path" ("/items?page=2"), in "query"
 * (no leading '?'), or both: "query" is then joined to the path's query
 * with '&' ("/items?page=2" + "limit=10" -> "/items?page=2&limit=10").
 * HEADER VALUES use a Latin-1 mapping (one JSON char U+0000..U+00FF per
 * byte), the way servlet containers expose raw header bytes.  Request: a
 * value whose chars are all <= U+00FF becomes one byte per char; a value
 * with any wider char is sent as its UTF-8 bytes.  Response: every value
 * byte (including obs-text >= 0x80) is one char, so re-encoding the chars as
 * Latin-1 restores the exact bytes.  ASCII is byte-identical either way.
 * Every failure that can be expressed as HTTP (malformed wire / request
 * 400, unknown app 404, invalid HTTP method 405, body too large or not
 * allocatable 413, more than 1024 request headers 431, handler panic 500
 * with metadata "panicked":"true", shared runtime could not be built 500,
 * response over the buffered response cap or not allocatable 500, response
 * body stream error 500, response header too large 500, open
 * text/event-stream in vespera_dispatch_into 500, async in-flight cap 503,
 * async dispatch dropped by shutdown 503, runtime shut down 503, deadline
 * 504) is returned as a normal wire response with
 * VESPERA_OK.  Negative return codes are reserved for API misuse and
 * conditions where no response can be produced.
 *
 * THREAD SAFETY: every function may be called concurrently from any number
 * of host threads.  The synchronous dispatch functions block the calling
 * thread on the shared Tokio runtime; do not call them from a callback that
 * runs on a runtime worker (vespera_dispatch_async completions) - they
 * would answer a 500 panic response instead of deadlocking.
 *
 * PANICS never unwind across this ABI.
 */
#ifndef VESPERA_H
#define VESPERA_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Bumped on any incompatible change to this header (adding functions or
 * return codes is compatible and does not bump it). */
#define VESPERA_ABI_VERSION 1

/* Return codes. */
#define VESPERA_OK 0
/* vespera_dispatch_into: the response did not fit; *written = the size that
 * run needed (exactly VESPERA_MIN_OUT_BYTES when the handler did not run). */
#define VESPERA_OVERFLOW 1
/* A required pointer was NULL, a size was out of range, or buffers overlap. */
#define VESPERA_ERR_INVALID_ARGUMENT (-1)
/* A Rust panic was caught where no wire response could be returned. */
#define VESPERA_ERR_PANIC (-2)
/* vespera_init: an app could not be registered (see stderr). */
#define VESPERA_ERR_REGISTRATION (-3)
/* vespera_init: runtime unavailable; vespera_shutdown: already shut down. */
#define VESPERA_ERR_RUNTIME (-4)
/* vespera_configure_*: the setting was already fixed; nothing changed. */
#define VESPERA_ERR_TOO_LATE (-5)

/* Smallest `out_capacity` vespera_dispatch_into dispatches into: every
 * response the engine synthesises after the handler ran (panic 500, 504,
 * shut-down 503, ...) fits it.  A smaller buffer is answered with
 * VESPERA_OVERFLOW and *written = VESPERA_MIN_OUT_BYTES without running the
 * handler. */
#define VESPERA_MIN_OUT_BYTES 1024

/*
 * Completion callback of vespera_dispatch_async.  Invoked at most once
 * (exactly once except for the vespera_shutdown case below), possibly
 * before vespera_dispatch_async returns: inline on the calling thread when
 * the request is rejected before dispatch (400 / 413 / 503, or 500 when the
 * shared runtime could not be built), otherwise on a runtime worker thread -
 * including when
 * vespera_shutdown drops a pending dispatch with a 503, which can happen
 * after vespera_shutdown has returned (or inline on the calling thread, when
 * the shutdown races this vespera_dispatch_async call and the runtime drops
 * the task as it is spawned).  The callback OWNS `response` and
 * must release it with vespera_free(response, response_len).  It must not
 * unwind, and must not wait for another dispatch: one that it starts on a
 * worker with vespera_dispatch_async is queued on that worker and may run
 * only after the callback has returned.
 */
typedef void (*vespera_callback)(void *user_data, uint8_t *response, size_t response_len);

/* VESPERA_ABI_VERSION the library was built with. */
uint32_t vespera_abi_version(void);

/*
 * Register the app(s) declared by ffi_app!/ffi_apps! and start the shared
 * runtime.  Idempotent: later calls return VESPERA_OK without re-running
 * the factories.  Returns VESPERA_ERR_REGISTRATION, VESPERA_ERR_PANIC (a
 * factory panicked) or VESPERA_ERR_RUNTIME (shut down / could not start).
 * Exported by the ffi_app!/ffi_apps! macro in the user's cdylib.
 */
int vespera_init(void);

/*
 * Synchronous dispatch.  `request` must be readable for `request_len`
 * bytes (may be NULL when request_len == 0).  On VESPERA_OK, *response /
 * *response_len hold a Rust-allocated wire response the caller owns and
 * must release with vespera_free (`request` NULL with a non-zero
 * `request_len`, or `request_len` above PTRDIFF_MAX, is answered with a 400
 * wire response; a request there is no memory to copy with 413, a shut-down
 * runtime with 503 and a runtime that could not be built with 500 - the
 * dispatch never runs).
 * The whole response body is buffered before the call returns, so an endless
 * text/event-stream body never finishes here: it is bounded by the buffered
 * response cap (500 once over it) and the dispatch timeout (off by default).
 * The C ABI has no streaming entry point; see vespera_dispatch_into.
 * VESPERA_ERR_INVALID_ARGUMENT when `response` or `response_len` is NULL
 * (nothing is written).
 */
int vespera_dispatch(const uint8_t *request, size_t request_len, uint8_t **response, size_t *response_len);

/*
 * Synchronous dispatch writing the wire response straight into the
 * caller's buffer (no Rust allocation for the response).  VESPERA_OK:
 * *written = bytes written.  VESPERA_OVERFLOW: *written = the size the
 * response of THAT run needed; `out` contents are undefined.
 * The checks run in this order:
 *   1. VESPERA_ERR_INVALID_ARGUMENT, nothing written: `written` is NULL,
 *      `out` is NULL with a non-zero `out_capacity`, `out_capacity` is
 *      above PTRDIFF_MAX, the request and output buffers overlap, or
 *      `written` points into either buffer.
 *      (A NULL `request` or a `request_len` above PTRDIFF_MAX takes no
 *      part in the overlap test.)
 *   2. `out_capacity` below VESPERA_MIN_OUT_BYTES (`out` NULL with
 *      `out_capacity` == 0 included): VESPERA_OVERFLOW and *written =
 *      exactly VESPERA_MIN_OUT_BYTES, WITHOUT running the handler.  The
 *      request is not examined here, so a NULL `request` with a non-zero
 *      `request_len` is not yet a 400.  Start with at least
 *      VESPERA_MIN_OUT_BYTES.
 *   3. Otherwise the request is dispatched.  A NULL `request` or a
 *      `request_len` above PTRDIFF_MAX is answered with a 400 wire
 *      response, a request there is no memory to copy with a 413 one;
 *      VESPERA_OK / VESPERA_OVERFLOW describe that response.
 * Every call that dispatches runs the handler, so a retry after an
 * overflow runs it again (and its response, hence its size, may differ):
 * send non-idempotent requests through vespera_dispatch instead.  Like
 * vespera_dispatch, a shut-down runtime answers a 503 wire response and a
 * runtime that could not be built a 500 one.
 * An open text/event-stream response (any status) is never drained, because
 * it may never end: the call answers a 500 wire response whose error names
 * the streaming mode, and the body is not read.  One that has already ended,
 * such as the answer to a HEAD request, is written.  The C ABI has no streaming
 * entry point, so it cannot deliver such a response: the other C calls
 * (vespera_dispatch, vespera_dispatch_async) wait for the whole body and are
 * bounded by the buffered response cap and the dispatch timeout (see
 * vespera_dispatch).  A host that needs an event stream uses the JNI
 * streaming dispatch modes (vespera_bridge) instead.
 */
int vespera_dispatch_into(const uint8_t *request, size_t request_len, uint8_t *out, size_t out_capacity, size_t *written);

/*
 * Asynchronous dispatch: returns without waiting for the handler;
 * `callback(user_data, ...)` receives the wire response once.  It runs
 * INLINE on this thread, before vespera_dispatch_async returns, when the
 * request is rejected before dispatch: too many async dispatches in flight
 * -> 503 (see vespera_configure_async_max_in_flight), `request` NULL with a
 * non-zero `request_len` or `request_len` above PTRDIFF_MAX -> 400, request
 * above the size cap (see vespera_configure_max_request_bytes) or no memory
 * to copy it -> 413, runtime shut down -> 503, shared runtime could not be
 * built -> 500.  Otherwise it runs on a runtime worker, which
 * may also happen before vespera_dispatch_async returns: do not hold a
 * lock across this call that the callback takes, and have `user_data`
 * ready before calling.  `user_data` is passed through untouched and must
 * be usable from any thread.  VESPERA_ERR_INVALID_ARGUMENT (callback never
 * called) when `callback` is NULL.
 * Buffered like vespera_dispatch: the callback waits for the whole body, so
 * an endless text/event-stream is bounded only by the buffered response cap
 * and the dispatch timeout, and holds its in-flight permit until then.
 */
int vespera_dispatch_async(const uint8_t *request, size_t request_len, vespera_callback callback, void *user_data);

/*
 * Release a response returned by vespera_dispatch or handed to a
 * vespera_callback.  `len` must be the length returned with it.  NULL is a
 * no-op.  Never pass memory from another allocator.
 */
void vespera_free(uint8_t *ptr, size_t len);

/*
 * Shut the shared runtime down for good: new dispatches answer 503 at
 * once, in-flight ones get up to `timeout_ms` to finish, then the runtime
 * stops.  Pending async dispatches are dropped and their callbacks receive
 * a 503 on a runtime worker thread, possibly after this call returned (a
 * vespera_dispatch_async racing the shutdown may instead deliver it inline
 * on its own calling thread).  A synchronous dispatch goes on on its own
 * thread without the runtime: sockets report errors to its handler, and one
 * that waits for a timer panics (500).
 * EXCEPTION: a handler still blocking its worker thread (not yielding at an
 * .await) when the time is up is abandoned with the runtime: its callback
 * never runs, its `user_data` is never released, and its thread still runs
 * code of this library, which must not be unloaded then.  Returns VESPERA_OK,
 * or VESPERA_ERR_RUNTIME when it was already shut down.  Irreversible for
 * the process.
 * Called on a runtime worker thread (e.g. from inside a vespera_callback),
 * it does NOT wait: new dispatches are refused at once, but the drain and
 * the runtime stop continue on a background "vespera-shutdown" thread after
 * VESPERA_OK is returned (waiting there would block the worker the drain
 * needs).  Nor does it wait on Windows when a thread_local destructor of an
 * exiting thread calls it (no other thread can end meanwhile).  Call it from
 * a host thread before unloading the library.
 */
int vespera_shutdown(uint64_t timeout_ms);

/*
 * Process-wide settings, the C twins of the JVM bridge's configure hooks
 * and of the VESPERA_* environment variables (a configure call wins over
 * the variable).  Call them BEFORE vespera_init: the runtime settings are
 * fixed when vespera_init starts the shared runtime, the others when a
 * dispatch first reads them.  Each returns VESPERA_OK when applied,
 * VESPERA_ERR_TOO_LATE when the setting was already fixed (an earlier call,
 * the runtime started, or a dispatch read it; nothing changes), or
 * VESPERA_ERR_PANIC.
 */

/* Runtime worker threads (VESPERA_RUNTIME_WORKERS), clamped to 1..1024. */
int vespera_configure_worker_threads(size_t worker_threads);

/* Runtime blocking-pool cap (VESPERA_RUNTIME_MAX_BLOCKING_THREADS),
 * clamped to 1..8192; default 512. */
int vespera_configure_max_blocking_threads(size_t max_blocking_threads);

/* Request size cap (VESPERA_MAX_REQUEST_BYTES) -> 413; 0 = unlimited;
 * default 64 MiB. */
int vespera_configure_max_request_bytes(size_t max_bytes);

/* Buffered response cap (VESPERA_MAX_BUFFERED_RESPONSE_BYTES) -> 500;
 * 0 = unlimited; default 256 MiB. */
int vespera_configure_max_buffered_response_bytes(size_t max_bytes);

/* Per-dispatch deadline (VESPERA_DISPATCH_TIMEOUT_MS) -> 504; 0 = disabled
 * (the default). */
int vespera_configure_dispatch_timeout_ms(uint64_t timeout_ms);

/* Cap on in-flight vespera_dispatch_async calls, shared with the JVM
 * bridge's dispatchAsync (VESPERA_ASYNC_MAX_IN_FLIGHT) -> 503; 0 = unlimited;
 * default 4096. */
int vespera_configure_async_max_in_flight(size_t max_in_flight);

/* Whether a non-empty request body without a Content-Type is given
 * "content-type: application/json" (VESPERA_DEFAULT_JSON_CONTENT_TYPE);
 * 0 = no, non-zero = yes (the default).  Pass 0 for browser-facing apps: a
 * browser can send an untyped body cross-site without a CORS preflight, and
 * the default makes axum's Json<T> accept it. */
int vespera_configure_default_json_content_type(int enabled);

#ifdef __cplusplus
}
#endif

#endif /* VESPERA_H */
