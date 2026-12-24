//! Stable C ABI (feature `ffi`) — embed a vespera app in a non-JVM host
//! (C/C++, Go via cgo, Python `ctypes`, .NET P/Invoke, Node N-API addons)
//! the way `vespera_jni` embeds it in a JVM.
//!
//! The header is hand-written and shipped with the crate:
//! `include/vespera.h` (also available as [`HEADER`]).  The user's cdylib
//! invokes [`ffi_app!`](crate::ffi_app) / [`ffi_apps!`](crate::ffi_apps),
//! which export `vespera_init`; every other symbol is exported from here:
//!
//! | Symbol | Role |
//! |---|---|
//! | `vespera_abi_version()` | [`VESPERA_ABI_VERSION`] the library was built with |
//! | `vespera_init()` | register apps + start the shared runtime (idempotent) |
//! | `vespera_dispatch(req, len, &out, &out_len)` | wire in → Rust-allocated wire out |
//! | `vespera_dispatch_into(req, len, buf, cap, &written)` | wire in → caller buffer; overflow reports the required size (an `out` below [`MIN_DIRECT_OUT_BYTES`] is answered without dispatching) |
//! | `vespera_dispatch_async(req, len, cb, user_data)` | wire in → `cb(user_data, out, out_len)` exactly once (`503` over the in-flight cap) |
//! | `vespera_free(ptr, len)` | release a Rust-allocated response |
//! | `vespera_shutdown(timeout_ms)` | drain + stop the shared runtime (irreversible) |
//! | `vespera_configure_*(value)` | process-wide knobs, first-wins (see [`configure`]) |
//!
//! All dispatches run on the same shared runtime as JNI
//! ([`crate::runtime`]), so a cdylib exporting both `jni_app!` and
//! `ffi_app!` serves both hosts from one runtime.  Every entry point catches
//! panics: nothing unwinds across the ABI.

use std::{
    ffi::{c_int, c_void},
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    task::Poll,
    time::Duration,
};

use crate::runtime::{
    AsyncPermit, RuntimeLease, async_overloaded_wire, block_on_shared_runtime,
    discard_panic_payload, runtime, runtime_unavailable_wire, shutdown_runtime,
    try_acquire_async_permit,
};
use crate::{
    DirectWriteResult, MIN_DIRECT_OUT_BYTES, check_ingress_cap, error_wire, panic_error_wire,
};

// `vespera_configure_*`: the C twins of the JNI `configure*0` hooks.
pub mod configure;
pub use configure::{
    vespera_configure_async_max_in_flight, vespera_configure_default_json_content_type,
    vespera_configure_dispatch_timeout_ms, vespera_configure_max_blocking_threads,
    vespera_configure_max_buffered_response_bytes, vespera_configure_max_request_bytes,
    vespera_configure_worker_threads,
};

/// The hand-written C header (`include/vespera.h`) matching these symbols.
pub const HEADER: &str = include_str!("../include/vespera.h");

/// Bumped on any incompatible change to the C ABI (`VESPERA_ABI_VERSION`).
pub const VESPERA_ABI_VERSION: u32 = 1;
/// Success (a wire response was produced).
pub const VESPERA_OK: c_int = 0;
/// `vespera_dispatch_into`: the response did not fit; `*written` holds the
/// size that run needed (exactly [`MIN_DIRECT_OUT_BYTES`] when `out` was
/// smaller than that and the handler did not run).
pub const VESPERA_OVERFLOW: c_int = 1;
/// A required pointer was NULL, a size was out of range, or buffers overlap.
pub const VESPERA_ERR_INVALID_ARGUMENT: c_int = -1;
/// A Rust panic was caught where no wire response could be returned.
pub const VESPERA_ERR_PANIC: c_int = -2;
/// `vespera_init`: an app could not be registered.
pub const VESPERA_ERR_REGISTRATION: c_int = -3;
/// `vespera_init`: the runtime is unavailable; `vespera_shutdown`: already
/// shut down.
pub const VESPERA_ERR_RUNTIME: c_int = -4;
/// `vespera_configure_*`: the knob was already fixed (an earlier configure
/// call, `vespera_init` starting the runtime, or a dispatch reading it).
pub const VESPERA_ERR_TOO_LATE: c_int = -5;

/// `400` body for a NULL request pointer with a non-zero length.
pub const NULL_REQUEST_MSG: &str = "invalid request buffer (NULL with non-zero length)";
/// `400` body for a request length above `isize::MAX` (no buffer can be
/// that large, whatever the pointer).
pub const REQUEST_LEN_TOO_LARGE_MSG: &str = "invalid request buffer (length exceeds isize::MAX)";
/// `503` body for an async dispatch dropped before it completed (runtime
/// shutdown).
pub const ASYNC_DROPPED_MSG: &str = "dispatch dropped before completion (runtime shut down)";
const PANIC_MSG: &str = "panic in Rust engine";

/// `vespera_callback` — completion callback of `vespera_dispatch_async`.
/// Receives ownership of the wire response (release with `vespera_free`).
pub type VesperaCallback =
    unsafe extern "C" fn(user_data: *mut c_void, response: *mut u8, response_len: usize);

/// The borrowed request buffer, or the `400` message explaining why there
/// is none.
type RequestInput<'a> = Result<&'a [u8], &'static str>;

/// Borrow the request buffer, or the `400` message for a NULL pointer with
/// a non-zero length ([`NULL_REQUEST_MSG`]) or a slice-impossible length
/// ([`REQUEST_LEN_TOO_LARGE_MSG`]).
///
/// # Safety
///
/// When `len > 0` and `ptr` is non-NULL, `ptr` must be readable for `len`
/// bytes and not mutated for `'a`.
unsafe fn request_slice<'a>(ptr: *const u8, len: usize) -> RequestInput<'a> {
    if len == 0 {
        return Ok(&[]);
    }
    if isize::try_from(len).is_err() {
        return Err(REQUEST_LEN_TOO_LARGE_MSG);
    }
    if ptr.is_null() {
        return Err(NULL_REQUEST_MSG);
    }
    // SAFETY: non-NULL, `len <= isize::MAX`, readable per the contract.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Hand a wire response to the host: `(ptr, len)` of a leaked `Box<[u8]>`,
/// released by [`vespera_free`].
fn into_raw_wire(wire: Vec<u8>) -> (*mut u8, usize) {
    let boxed = wire.into_boxed_slice();
    let len = boxed.len();
    (Box::into_raw(boxed).cast::<u8>(), len)
}

/// The result of `work`, `None` when it panicked: nothing unwinds across the
/// ABI, not even a panic of the panic payload's own `Drop`.
fn guarded<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work))
        .map_err(discard_panic_payload)
        .ok()
}

/// Whether two non-empty address ranges overlap (empty ranges never do).
const fn ranges_overlap(a: usize, a_len: usize, b: usize, b_len: usize) -> bool {
    a_len != 0 && b_len != 0 && a < b.saturating_add(b_len) && b < a.saturating_add(a_len)
}

fn panic_wire() -> Vec<u8> {
    panic_error_wire(PANIC_MSG)
}

/// The request copied for the dispatch, which owns it, or the wire response
/// that rejects it.  The copy is fallible: a request too large for the memory
/// left answers `413` (as in JNI) instead of aborting the host process.
fn own_request(input: RequestInput<'_>) -> Result<Vec<u8>, Vec<u8>> {
    let input = input.map_err(|msg| error_wire(400, msg))?;
    let len = input.len();
    if let Some(err) = check_ingress_cap(len) {
        return Err(err);
    }
    let mut owned = Vec::new();
    owned.try_reserve_exact(len).map_err(|_| {
        error_wire(
            413,
            &format!("request body of {len} bytes could not be allocated"),
        )
    })?;
    owned.extend_from_slice(input);
    Ok(owned)
}

/// The wire response for a synchronous buffered dispatch of `input`.
fn dispatch_buffered(input: RequestInput<'_>) -> Vec<u8> {
    match own_request(input) {
        Ok(input) => block_on_shared_runtime(crate::dispatch_from_bytes_async(input))
            .unwrap_or_else(runtime_unavailable_wire),
        Err(rejection) => rejection,
    }
}

/// Shared body of `vespera_init` (emitted by [`ffi_apps!`](crate::ffi_apps)):
/// mark the host loaded, run `register`, build the shared runtime.
#[doc(hidden)]
pub fn __init(register: impl FnOnce() -> bool) -> c_int {
    guarded(|| {
        crate::runtime::mark_host_loaded();
        if !register() {
            return VESPERA_ERR_REGISTRATION;
        }
        if runtime().is_none() {
            VESPERA_ERR_RUNTIME
        } else {
            VESPERA_OK
        }
    })
    .unwrap_or(VESPERA_ERR_PANIC)
}

/// `uint32_t vespera_abi_version(void)`.
#[unsafe(no_mangle)]
pub extern "C" fn vespera_abi_version() -> u32 {
    VESPERA_ABI_VERSION
}

/// `int vespera_dispatch(const uint8_t*, size_t, uint8_t**, size_t*)` —
/// synchronous buffered dispatch; see `include/vespera.h`.
///
/// # Safety
///
/// `request` must be readable for `request_len` bytes (or `request_len ==
/// 0`); `response` / `response_len` must be non-NULL and valid for one write
/// (a NULL pointer is rejected with `VESPERA_ERR_INVALID_ARGUMENT`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vespera_dispatch(
    request: *const u8,
    request_len: usize,
    response: *mut *mut u8,
    response_len: *mut usize,
) -> c_int {
    if response.is_null() || response_len.is_null() {
        return VESPERA_ERR_INVALID_ARGUMENT;
    }
    // SAFETY: the caller's contract on `request`.
    let wire = guarded(|| dispatch_buffered(unsafe { request_slice(request, request_len) }))
        .unwrap_or_else(panic_wire);
    let (ptr, len) = into_raw_wire(wire);
    // SAFETY: both non-NULL (checked above) and valid for a write per the
    // caller's contract.
    unsafe {
        response.write(ptr);
        response_len.write(len);
    }
    VESPERA_OK
}

/// `int vespera_dispatch_into(const uint8_t*, size_t, uint8_t*, size_t,
/// size_t*)` — synchronous dispatch into the caller's buffer; see
/// `include/vespera.h`.
///
/// # Safety
///
/// `request` must be readable for `request_len` bytes (or `request_len ==
/// 0`); `out` must be writable for `out_capacity` bytes (or
/// `out_capacity == 0`); `written` must be non-NULL and valid for one write
/// (a NULL pointer is rejected with `VESPERA_ERR_INVALID_ARGUMENT`).
/// The request and output buffers must not overlap, and `*written` must lie
/// outside both (checked: overlapping ranges are rejected).  An `out_capacity` below [`MIN_DIRECT_OUT_BYTES`]
/// is answered with [`VESPERA_OVERFLOW`] and `*written = MIN_DIRECT_OUT_BYTES`
/// without dispatching; a NULL `out` with `out_capacity == 0` (the size probe)
/// takes that path too, while a NULL `out` with a non-zero capacity is
/// rejected first with [`VESPERA_ERR_INVALID_ARGUMENT`].  A `text/event-stream` response is answered with a `500`
/// wire response (naming the streaming mode) without its body being read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vespera_dispatch_into(
    request: *const u8,
    request_len: usize,
    out: *mut u8,
    out_capacity: usize,
    written: *mut usize,
) -> c_int {
    // A NULL `request` or a `request_len` above `isize::MAX` is answered
    // with a `400` wire (nothing is read), so it takes no part in the
    // overlap test: the outcome must not depend on where the buffers
    // happen to live.
    let request_extent = if request.is_null() || isize::try_from(request_len).is_err() {
        0
    } else {
        request_len
    };
    if written.is_null()
        || (out.is_null() && out_capacity != 0)
        || isize::try_from(out_capacity).is_err()
        || ranges_overlap(request.addr(), request_extent, out.addr(), out_capacity)
        // `*written` is stored after the response: inside `out` it would
        // overwrite response bytes, inside `request` the caller's request.
        || ranges_overlap(written.addr(), size_of::<usize>(), out.addr(), out_capacity)
        || ranges_overlap(written.addr(), size_of::<usize>(), request.addr(), request_extent)
    {
        return VESPERA_ERR_INVALID_ARGUMENT;
    }
    if out_capacity < MIN_DIRECT_OUT_BYTES {
        // Never dispatch into a buffer a synthesized error (panic `500`,
        // `504`, `503`) could overflow: the caller's retry would re-run the
        // handler.  The NULL / 0 size probe lands here too.
        // SAFETY: non-NULL (checked above), valid for a write per the contract.
        unsafe { written.write(MIN_DIRECT_OUT_BYTES) };
        return VESPERA_OVERFLOW;
    }
    // SAFETY: non-NULL (`out_capacity >= MIN_DIRECT_OUT_BYTES > 0`),
    // `out_capacity <= isize::MAX`, writable per the contract and disjoint
    // from `request` (checked above).
    let out: &mut [u8] = unsafe { std::slice::from_raw_parts_mut(out, out_capacity) };
    // SAFETY: the caller's contract on `request`.
    let input = unsafe { request_slice(request, request_len) };
    let result = guarded(|| dispatch_direct(input, &mut *out))
        .unwrap_or_else(|| crate::direct::write_wire_into(out, &panic_wire()));
    let (code, n) = match result {
        DirectWriteResult::Complete(n) => (VESPERA_OK, n),
        DirectWriteResult::Overflow(required) => (VESPERA_OVERFLOW, required),
    };
    // SAFETY: non-NULL (checked above), valid for a write per the contract.
    unsafe { written.write(n) };
    code
}

/// The direct-write outcome for `input` into `out`.
fn dispatch_direct(input: RequestInput<'_>, out: &mut [u8]) -> DirectWriteResult {
    let input = match input {
        Ok(input) => input,
        Err(msg) => return crate::direct::write_wire_into(out, &error_wire(400, msg)),
    };
    if let Some(err) = check_ingress_cap(input.len()) {
        return crate::direct::write_wire_into(out, &err);
    }
    block_on_shared_runtime(crate::dispatch_into_async_borrowed(input, &mut *out))
        .unwrap_or_else(|| crate::direct::write_wire_into(out, &runtime_unavailable_wire()))
}

/// The host's completion target for one async dispatch.  Delivered exactly
/// once: explicitly, or — when the task is dropped first (runtime
/// shutdown) — with a `503` from `Drop`.
///
/// It also owns the dispatch's in-flight slot and releases it right before
/// the callback on BOTH paths (as in JNI `dispatchAsync`): a callback that
/// dispatches again must not find its own finished request still counted —
/// not even when a shutdown drops the task mid-await, where the order the
/// task's locals drop in would otherwise run the callback first.
struct Completion {
    target: Option<(VesperaCallback, *mut c_void)>,
    permit: Option<AsyncPermit>,
}

// SAFETY: the C contract requires `user_data` to be usable from any thread
// (documented on `vespera_dispatch_async`); the callback is a plain function
// pointer.
unsafe impl Send for Completion {}

impl Completion {
    fn deliver(&mut self, wire: Vec<u8>) {
        drop(self.permit.take());
        if let Some((callback, user_data)) = self.target.take() {
            let (ptr, len) = into_raw_wire(wire);
            // SAFETY: a host-supplied callback honouring the header's
            // contract; it takes ownership of the response.
            unsafe { callback(user_data, ptr, len) };
        }
    }
}

impl Drop for Completion {
    fn drop(&mut self) {
        // Only an undelivered completion (the task dropped mid-await) builds
        // the `503`: on the normal path `deliver` already ran, and building
        // (then discarding) the wire anyway cost an allocation per call and,
        // under `tracing`, logged a spurious `503` WARN for every success.
        if self.target.is_some() {
            self.deliver(error_wire(503, ASYNC_DROPPED_MSG));
        }
    }
}

/// What a spawned async dispatch holds: the copied request, its in-flight
/// slot and its runtime lease.
type AsyncClaim = (Vec<u8>, AsyncPermit, RuntimeLease);

/// Admit (in-flight cap, shared with JNI `dispatchAsync`), validate + copy
/// the request and claim the runtime, or the wire response to deliver
/// inline.
fn prepare_async(input: RequestInput<'_>) -> Result<AsyncClaim, Vec<u8>> {
    let permit = try_acquire_async_permit().ok_or_else(async_overloaded_wire)?;
    let input = own_request(input)?;
    runtime()
        .map(|lease| (input, permit, lease))
        .ok_or_else(runtime_unavailable_wire)
}

/// The spawned async dispatch: poll it [`guarded`] (a handler
/// panic answers a `500` panic wire), deliver (which releases the in-flight
/// slot first, see [`Completion`]), then release the lease so a shutdown
/// drain waits for the callback too.  Dropped mid-await by a shutdown,
/// `completion` (the last parameter) drops before `lease`: same order.
async fn run_async(input: Vec<u8>, lease: RuntimeLease, mut completion: Completion) {
    // Pinned in place: the spawned task is already heap-allocated.
    let mut dispatch = std::pin::pin!(crate::dispatch_from_bytes_async(input));
    let wire = std::future::poll_fn(|cx| {
        guarded(|| dispatch.as_mut().poll(cx)).unwrap_or_else(|| Poll::Ready(panic_wire()))
    })
    .await;
    completion.deliver(wire);
    drop(lease);
}

/// `int vespera_dispatch_async(const uint8_t*, size_t, vespera_callback,
/// void*)` — see `include/vespera.h`.
///
/// `callback` may run before this returns: inline for an early rejection
/// (in-flight cap `503`, NULL / oversized-length request `400`, size cap
/// `413`, shut down `503`), and a runtime worker may finish a fast dispatch
/// first too — the host must not hold a lock across the call that the
/// callback takes.
///
/// # Safety
///
/// `request` must be readable for `request_len` bytes (or `request_len ==
/// 0`) for the duration of this call (it is copied before returning);
/// `callback` must be a non-NULL function honouring the `vespera_callback`
/// contract (a NULL callback is rejected with `VESPERA_ERR_INVALID_ARGUMENT`);
/// `user_data` must be usable from any thread until the callback has run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vespera_dispatch_async(
    request: *const u8,
    request_len: usize,
    callback: Option<VesperaCallback>,
    user_data: *mut c_void,
) -> c_int {
    let Some(callback) = callback else {
        return VESPERA_ERR_INVALID_ARGUMENT;
    };
    let mut completion = Completion {
        target: Some((callback, user_data)),
        permit: None,
    };
    // SAFETY: the caller's contract on `request`.
    let input = unsafe { request_slice(request, request_len) };
    match guarded(|| prepare_async(input)).unwrap_or_else(|| Err(panic_wire())) {
        Err(wire) => completion.deliver(wire),
        Ok((input, permit, lease)) => {
            completion.permit = Some(permit);
            drop(lease.handle().spawn(run_async(input, lease, completion)));
        }
    }
    VESPERA_OK
}

/// `void vespera_free(uint8_t*, size_t)` — release a response returned by
/// `vespera_dispatch` or handed to a `vespera_callback`.
///
/// # Safety
///
/// `ptr` must be NULL or a pointer returned by this library together with
/// `len`, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vespera_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: `ptr`/`len` came from `into_raw_wire` (a leaked
        // `Box<[u8]>` of exactly `len` bytes) per the caller's contract.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }
}

/// `int vespera_shutdown(uint64_t timeout_ms)` — see `include/vespera.h`.
#[unsafe(no_mangle)]
pub extern "C" fn vespera_shutdown(timeout_ms: u64) -> c_int {
    guarded(|| {
        if shutdown_runtime(Duration::from_millis(timeout_ms)) {
            VESPERA_OK
        } else {
            VESPERA_ERR_RUNTIME
        }
    })
    .unwrap_or(VESPERA_ERR_PANIC)
}

/// Export `vespera_init` registering one **default** app — sugar for
/// `ffi_apps! { "_default" => factory }`.  Use once, in the cdylib root.
///
/// ```ignore
/// vespera::ffi_app!(create_app);
/// ```
#[macro_export]
macro_rules! ffi_app {
    ($factory:expr) => {
        $crate::ffi_apps! { "_default" => $factory }
    };
}

/// Export `vespera_init` registering **named apps** (the C-ABI twin of
/// `jni_apps!`).  Names are checked at compile time (non-empty, ≤ 64 bytes,
/// `[A-Za-z0-9_-]`, unique); a request's wire `"app"` field selects one
/// (absent → `"_default"`).  Exactly one `ffi_app!` / `ffi_apps!` per cdylib
/// (a second one is a duplicate-symbol error).  `vespera_init` returns
/// `VESPERA_ERR_REGISTRATION` (reason on stderr) when a registration fails
/// and `VESPERA_ERR_PANIC` when a factory panics.
///
/// ```ignore
/// vespera::ffi_apps! {
///     "_default" => create_app,
///     "admin"    => admin_app,
/// }
/// ```
#[macro_export]
macro_rules! ffi_apps {
    ( $( $name:literal => $factory:expr ),+ $(,)? ) => {
        const _: () = {
            ::std::assert!($crate::__app_names_valid(&[$($name),+]), "ffi_apps!: every app name must be non-empty, at most 64 bytes, and only contain [A-Za-z0-9_-]");
            ::std::assert!($crate::__app_names_unique(&[$($name),+]), "ffi_apps!: duplicate app name — each app may be registered only once");
        };

        /// C ABI: register this cdylib's apps and start the shared runtime
        /// (idempotent).  See `vespera.h`.
        #[unsafe(no_mangle)]
        pub extern "C" fn vespera_init() -> ::std::ffi::c_int {
            $crate::ffi::__init(|| {
                $( if let ::std::result::Result::Err(err) = $crate::try_register_app_named($name, $factory) { $crate::__warn(::std::format_args!("vespera: ffi_apps! failed to register app {:?}: {}", $name, err)); return false; } )+
                true
            })
        }
    };
}

#[cfg(test)]
mod tests {
    //! Pointer-contract checks that never start the runtime (Miri-friendly).
    use super::*;

    #[test]
    fn request_slice_contract() {
        // SAFETY: NULL/len-0 and NULL/len>0 never dereference; the last
        // case borrows a live array.
        unsafe {
            assert_eq!(request_slice(std::ptr::null(), 0), Ok(&[][..]));
            assert_eq!(request_slice(std::ptr::null(), 3), Err(NULL_REQUEST_MSG));
            assert_eq!(
                request_slice(std::ptr::NonNull::<u8>::dangling().as_ptr(), usize::MAX),
                Err(REQUEST_LEN_TOO_LARGE_MSG)
            );
            assert_eq!(
                request_slice(std::ptr::null(), usize::MAX),
                Err(REQUEST_LEN_TOO_LARGE_MSG)
            );
            let bytes = [1u8, 2, 3];
            assert_eq!(request_slice(bytes.as_ptr(), 2), Ok(&bytes[..2]));
        }
    }

    #[test]
    fn overlap_rules() {
        assert!(ranges_overlap(10, 5, 14, 1));
        assert!(!ranges_overlap(10, 5, 15, 1));
        assert!(!ranges_overlap(10, 0, 10, 5));
        assert!(!ranges_overlap(10, 5, 12, 0));
        assert!(ranges_overlap(usize::MAX - 4, 2, usize::MAX - 5, 4));
    }

    #[test]
    fn raw_wire_round_trips_through_free() {
        let (ptr, len) = into_raw_wire(vec![7u8; 9]);
        // SAFETY: just leaked by `into_raw_wire`.
        unsafe {
            assert_eq!(std::slice::from_raw_parts(ptr, len), &[7u8; 9]);
            vespera_free(ptr, len);
            vespera_free(std::ptr::null_mut(), 0);
        }
        let (ptr, len) = into_raw_wire(Vec::new());
        // SAFETY: zero-length leaked box.
        unsafe { vespera_free(ptr, len) };
    }

    /// A response built in a buffer of its exact size goes to the host in
    /// that buffer: the hand-over costs no reallocation.  One with room to
    /// spare is shrunk to what `vespera_free` is given back.
    #[test]
    fn an_exact_response_is_handed_over_in_its_buffer() {
        let wire = vec![7u8; 300];
        assert_eq!(wire.capacity(), wire.len());
        let built_in = wire.as_ptr();
        let (ptr, len) = into_raw_wire(wire);
        assert!(std::ptr::eq(ptr, built_in));
        // SAFETY: just leaked by `into_raw_wire`.
        unsafe { vespera_free(ptr, len) };

        let mut wire = Vec::with_capacity(1000);
        wire.extend_from_slice(&[7u8; 300]);
        let (ptr, len) = into_raw_wire(wire);
        // SAFETY: as above.
        unsafe {
            assert_eq!(std::slice::from_raw_parts(ptr, len), &[7u8; 300]);
            vespera_free(ptr, len);
        }
    }

    /// The payload of a caught panic is dropped inside the guard, and a panic
    /// of that drop ends there too: out of an `extern "C"` function it would
    /// abort the host process.
    #[test]
    fn a_payload_that_panics_when_dropped_stays_inside_the_guard() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                // Leaked where it is caught: without a size Miri has no complaint.
                std::panic::panic_any(());
            }
        }
        assert_eq!(guarded(|| 7), Some(7));
        assert_eq!(guarded::<i32>(|| panic!("an ordinary payload")), None);
        assert_eq!(guarded::<i32>(|| std::panic::panic_any(Bomb)), None);
        assert_eq!(
            __init(|| std::panic::panic_any(Bomb)),
            VESPERA_ERR_PANIC,
            "a factory's panic"
        );
    }

    #[test]
    fn misuse_is_rejected_without_writing() {
        let mut out = std::ptr::null_mut();
        let mut out_len = 0usize;
        let mut buf = [0u8; 8];
        let mut written = 0usize;
        // SAFETY: every call is rejected before touching the buffers.
        unsafe {
            assert_eq!(
                vespera_dispatch(std::ptr::null(), 0, std::ptr::null_mut(), &raw mut out_len),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch(std::ptr::null(), 0, &raw mut out, std::ptr::null_mut()),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    0,
                    buf.as_mut_ptr(),
                    buf.len(),
                    std::ptr::null_mut()
                ),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    8,
                    &raw mut written
                ),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            // A NULL `out` with a sub-minimum but non-zero capacity is still
            // an argument error (check 1 runs before the size rule).
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    512,
                    &raw mut written
                ),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    0,
                    buf.as_mut_ptr(),
                    usize::MAX,
                    &raw mut written
                ),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch_into(
                    buf.as_ptr(),
                    4,
                    buf.as_mut_ptr().add(2),
                    6,
                    &raw mut written
                ),
                VESPERA_ERR_INVALID_ARGUMENT
            );
            assert_eq!(
                vespera_dispatch_async(std::ptr::null(), 0, None, std::ptr::null_mut()),
                VESPERA_ERR_INVALID_ARGUMENT
            );
        }
        assert!(out.is_null());
        assert_eq!((out_len, written), (0, 0));
        assert_eq!(vespera_abi_version(), VESPERA_ABI_VERSION);
    }

    /// An `out` below `MIN_DIRECT_OUT_BYTES` (the NULL / 0 size probe
    /// included) is answered with `OVERFLOW` + exactly the minimum, without
    /// dispatching — the request is not even looked at.
    #[test]
    fn undersized_out_overflows_without_dispatching() {
        let mut buf = [0xAAu8; 16];
        let mut written = 0usize;
        // SAFETY: live, disjoint buffers; a NULL request with a non-zero
        // length is never read on this path.
        unsafe {
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    7,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &raw mut written
                ),
                VESPERA_OVERFLOW
            );
            assert_eq!(written, MIN_DIRECT_OUT_BYTES);
            written = 0;
            assert_eq!(
                vespera_dispatch_into(
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    &raw mut written
                ),
                VESPERA_OVERFLOW
            );
        }
        assert_eq!(written, MIN_DIRECT_OUT_BYTES);
        assert_eq!(buf, [0xAAu8; 16]);
    }

    /// A `request_len` above `isize::MAX` is a `400` wire whatever the
    /// buffer addresses: it never counts as overlapping `out`.
    #[test]
    fn oversized_request_len_is_a_400_not_an_overlap() {
        let mut buf = vec![0u8; MIN_DIRECT_OUT_BYTES];
        let mut written = 0usize;
        let out = buf.as_mut_ptr();
        // SAFETY: `request` aliases `out` but its length is rejected before
        // any read; `out` is live for its capacity.
        let code = unsafe {
            vespera_dispatch_into(
                out.cast_const(),
                usize::MAX,
                out,
                buf.len(),
                &raw mut written,
            )
        };
        assert_eq!(code, VESPERA_OK);
        let wire = &buf[..written];
        assert!(wire.ends_with(REQUEST_LEN_TOO_LARGE_MSG.as_bytes()));
        assert!(
            std::str::from_utf8(wire)
                .unwrap()
                .contains("\"status\":400")
        );
    }
    /// A NULL `request` with a non-zero length is a `400` wire whatever the
    /// buffer addresses: its `[0, request_len)` range never counts as
    /// overlapping `out`, even when `out` lies inside it.
    #[test]
    fn null_request_is_a_400_not_an_overlap() {
        let mut buf = vec![0u8; MIN_DIRECT_OUT_BYTES];
        let mut written = 0usize;
        let out = buf.as_mut_ptr();
        // `[0, out + 1)` contains `out`; still `<= isize::MAX` on every host.
        let request_len = out.addr() + 1;
        assert!(isize::try_from(request_len).is_ok());
        // SAFETY: the NULL request is rejected before any read; `out` is
        // live for its capacity.
        let code = unsafe {
            vespera_dispatch_into(
                std::ptr::null(),
                request_len,
                out,
                buf.len(),
                &raw mut written,
            )
        };
        assert_eq!(code, VESPERA_OK);
        let wire = &buf[..written];
        assert!(wire.ends_with(NULL_REQUEST_MSG.as_bytes()));
        assert!(
            std::str::from_utf8(wire)
                .unwrap()
                .contains("\"status\":400")
        );
    }

    /// A `written` pointer inside `out` or inside the request is rejected
    /// before anything is read or written: storing the size there would
    /// corrupt the response (or the caller's request).
    #[test]
    fn written_inside_a_buffer_is_rejected() {
        // `usize` storage, so a `written` pointer into either buffer is aligned.
        let words = MIN_DIRECT_OUT_BYTES / size_of::<usize>();
        let mut buf = vec![usize::MAX; words];
        let mut request = vec![0usize; 8];
        let out = buf.as_mut_ptr();
        let req = request.as_mut_ptr();
        // SAFETY: every pointer is live; the call is rejected before any
        // read or write.
        let codes = unsafe {
            [
                vespera_dispatch_into(
                    req.cast_const().cast::<u8>(),
                    request.len() * size_of::<usize>(),
                    out.cast::<u8>(),
                    MIN_DIRECT_OUT_BYTES,
                    out.add(1),
                ),
                vespera_dispatch_into(
                    req.cast_const().cast::<u8>(),
                    request.len() * size_of::<usize>(),
                    out.cast::<u8>(),
                    MIN_DIRECT_OUT_BYTES,
                    req.add(1),
                ),
            ]
        };
        assert_eq!(codes, [VESPERA_ERR_INVALID_ARGUMENT; 2]);
        assert!(buf.iter().all(|&w| w == usize::MAX));
        assert!(request.iter().all(|&w| w == 0));
    }

    /// A delivered completion builds no `503` on drop (it used to build one
    /// and, under `tracing`, log it as a WARN for every successful call); an
    /// undelivered one still answers the `503` (and logs it once).
    #[cfg(feature = "tracing")]
    #[test]
    fn delivered_completion_builds_no_503_on_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

        static EVENTS: AtomicUsize = AtomicUsize::new(0);
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        struct CountEvents;
        impl<S: tracing::Subscriber> Layer<S> for CountEvents {
            fn on_event(&self, _: &tracing::Event<'_>, _: Context<'_, S>) {
                EVENTS.fetch_add(1, Ordering::SeqCst);
            }
        }
        unsafe extern "C" fn sink(_: *mut c_void, response: *mut u8, len: usize) {
            CALLS.fetch_add(1, Ordering::SeqCst);
            // SAFETY: the callback owns the response handed to it.
            unsafe { vespera_free(response, len) };
        }
        let completion = || Completion {
            target: Some((sink as VesperaCallback, std::ptr::null_mut())),
            permit: None,
        };
        let subscriber = tracing_subscriber::registry().with(CountEvents);
        tracing::subscriber::with_default(subscriber, || {
            let mut delivered = completion();
            delivered.deliver(vec![0u8; 4]);
            drop(delivered);
            assert_eq!(EVENTS.load(Ordering::SeqCst), 0, "no spurious 503 WARN");
            assert_eq!(CALLS.load(Ordering::SeqCst), 1);
            drop(completion());
            assert_eq!(EVENTS.load(Ordering::SeqCst), 1, "the dropped task's 503");
            assert_eq!(CALLS.load(Ordering::SeqCst), 2);
        });
    }
}
