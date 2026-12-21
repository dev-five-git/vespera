//! Direct-buffer (zero JNI region copy) synchronous dispatch.
//!
//! The `dispatchDirect0` JNI symbol and its helpers, split out of
//! `jni_impl.rs` to keep that file within the project's 1000-line
//! source cap.  Semantics are unchanged; `block_on_shared_runtime` is
//! reused from the parent module.
//!
//! # Trust boundary of the address natives
//!
//! Two kinds of entry point live here and in the stash child module:
//!
//! * **`dispatchDirect0(ByteBuffer, int, ByteBuffer)`** — the public path
//!   (behind the validating `VesperaBridge.dispatchDirect`).  The native side
//!   resolves address and capacity itself (`GetDirectBufferAddress` /
//!   `GetDirectBufferCapacity`) and bounds every access by them, so a caller
//!   can at worst corrupt the buffers it passed.
//! * **`DirectStash.dispatchResumableAt0(long, int, long, int)` and
//!   `DirectStash.fetchAt0(long, long, int)`** — the pooled hot path.  They
//!   take raw `(address, length)` pairs and dereference them.  Nothing about
//!   such a pair can be validated natively: an address is just a number, and
//!   the only checks possible are the ones made (`0` / negative address,
//!   negative length, overlap of the two regions).  **Their memory safety
//!   rests entirely on the Java caller** (the five points on
//!   [`run_address_symbol`]): whoever can call them can read and write
//!   arbitrary memory of the process.
//!
//! The second kind is therefore not an API.  The natives are package-private
//! `static native` members of the package-private, `final`
//! `com.devfive.vespera.bridge.DirectStash`, called only by the bridge's own pooled-buffer code
//! (`VesperaDirectBufferPool`, `BridgeThreadState`) with the addresses of buffers it allocated and
//! keeps reachable.  Code that reaches them anyway — reflection with
//! `setAccessible`, `MethodHandles.privateLookupIn`, a hand-written JNI
//! `CallStatic*` — already holds a capability equivalent to arbitrary memory
//! access (`Unsafe`, JNI), so they add nothing for it.  The one path that
//! needs no such capability is a **split package**: on the class path, any
//! JAR may define its own class in `com.devfive.vespera.bridge` and call the
//! package-private natives directly.  The bridge JAR must therefore seal the
//! package (`Sealed: true` in its manifest; on the module path strong
//! encapsulation already closes it) — the JVM then refuses a class of that
//! package from any other code source.  That manifest entry is part of this
//! contract: without it the boundary is a convention, not an enforcement.

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JByteBuffer, JClass};
use jni::sys::{jint, jlong};

use super::{
    block_on_shared_runtime, clear_pending_exception, discard_panic_payload, panic_wire,
    runtime_unavailable_wire, streaming_buffer::drain_graveyard,
};

// Overflow stash + the resumable / fetch / discard symbols bound to
// `com.devfive.vespera.bridge.DirectStash` (`stream0` lives in
// `jni_impl_streaming_header.rs`).
#[path = "jni_impl_direct_stash.rs"]
pub mod stash;

/// Sentinel for [`Java_..._dispatchDirect`]: the response (or its
/// required size) cannot be represented in the `jint` return value
/// (> `i32::MAX` bytes).
///
/// `jint::MIN` is the only value the `-(required_size)` protocol can
/// never produce: `required_size <= i32::MAX`, so the most negative
/// legitimate return is `-(i32::MAX) == jint::MIN + 1`.
const DIRECT_UNREPRESENTABLE: jint = jint::MIN;

// Compile-time proof that the sentinel cannot collide with any
// legitimate `-(required_size)` value.
const _: () = assert!(DIRECT_UNREPRESENTABLE < -i32::MAX);

/// Encode a successful `dispatchDirect0` outcome: the non-negative number
/// of bytes written, or [`DIRECT_UNREPRESENTABLE`] when it exceeds
/// `i32::MAX`.
///
/// In practice `written <= out_cap` and Java buffer capacities are
/// `jint`-bounded, so the fallback is unreachable; it exists so the ABI
/// stays total instead of panicking.
fn direct_complete_code(written: usize) -> jint {
    jint::try_from(written).unwrap_or(DIRECT_UNREPRESENTABLE)
}

/// Encode an overflowing `dispatchDirect0` outcome: `-(required)`, or
/// [`DIRECT_UNREPRESENTABLE`] when `required` exceeds `i32::MAX`.
///
/// `-required` cannot overflow: `required <= i32::MAX` on this branch, so
/// the most negative result is `-i32::MAX == jint::MIN + 1`, which the
/// sentinel assertion above proves is distinct from `jint::MIN`.
fn direct_overflow_code(required: usize) -> jint {
    jint::try_from(required).map_or(DIRECT_UNREPRESENTABLE, |r: jint| -r)
}

/// `-(MIN_DIRECT_OUT_BYTES)` for an `out` buffer below
/// [`vespera_inprocess::MIN_DIRECT_OUT_BYTES`], else `None`.
///
/// Such a buffer could not hold a synthesized panic / timeout wire, and
/// the caller's overflow retry would re-run the failing handler, so
/// `dispatchDirect0` asks for the minimum before dispatching at all.
fn undersized_out_code(out_len: usize) -> Option<jint> {
    (out_len < vespera_inprocess::MIN_DIRECT_OUT_BYTES)
        .then(|| direct_overflow_code(vespera_inprocess::MIN_DIRECT_OUT_BYTES))
}

/// Whether `[a0, a0+a_len)` and `[b0, b0+b_len)` overlap (addresses as
/// `usize`; empty ranges never do).  Used to reject aliasing `in_buf` /
/// `out_buf` direct-buffer ranges in [`Java_..._dispatchDirect0`] before
/// creating a shared `&[u8]` and an exclusive `&mut [u8]` over them (SEC-1).
/// `saturating_add` keeps the bound arithmetic panic-free for any address.
fn ranges_overlap(a0: usize, a_len: usize, b0: usize, b_len: usize) -> bool {
    let a1 = a0.saturating_add(a_len);
    let b1 = b0.saturating_add(b_len);
    a_len != 0 && b_len != 0 && a0 < b1 && b0 < a1
}

/// Address and capacity of a direct `ByteBuffer`: `GetDirectBufferAddress` +
/// `GetDirectBufferCapacity`, ONE raw JNI call each (the `jni` wrappers add a
/// pending-exception pre-check to each: 4 calls).  Same errors as those
/// wrappers: `NullPtr` for a null reference or a `NULL` address (a heap /
/// non-direct buffer), `JniCall(Unknown)` for capacity `-1`.  Neither query
/// throws, so the thread stays clean on every path.
///
/// Callers run it on a native-method thread before any other JNI call of
/// that method (or after ones that left the thread clean), which is the
/// `CLEAN` precondition of [`crate::raw_jni`].
fn direct_region(
    env: &jni::Env<'_>,
    buf: &JByteBuffer<'_>,
) -> jni::errors::Result<(*mut u8, usize)> {
    if buf.is_null() {
        return Err(jni::errors::Error::NullPtr("direct buffer argument"));
    }
    let env_ptr = env.get_raw();
    let raw = buf.as_raw();
    // SAFETY: `env_ptr` is the current thread's env, no exception is pending
    // (see above), and `raw` is the non-null `ByteBuffer` local ref the JVM
    // passed to the native method.
    let addr = unsafe { crate::raw_jni::direct_buffer_address(env_ptr, raw) }
        .ok_or(jni::errors::Error::NullPtr("GetDirectBufferAddress result"))?;
    // SAFETY: as above.
    let cap = unsafe { crate::raw_jni::direct_buffer_capacity(env_ptr, raw) }
        .ok_or(jni::errors::Error::JniCall(jni::errors::JniError::Unknown))?;
    Ok((addr, cap))
}

/// Copy `response` into the caller's direct out buffer, returning the
/// `dispatchDirect0` code (`>= 0` bytes written, `-(required)` on overflow,
/// [`DIRECT_UNREPRESENTABLE`] when the size exceeds `i32::MAX`).
///
/// # Safety
///
/// `out_addr` must point to a writable region of at least `out_cap` bytes
/// that stays valid for the whole call (a JNI direct buffer pinned by a
/// live `JByteBuffer` local ref) and must NOT alias `response` (callers
/// pass a Rust-owned wire `Vec`).  Encoded as `unsafe fn` so every call
/// site acknowledges the raw-pointer contract instead of it being an
/// unchecked promise on a safe function.
unsafe fn write_response_to_out(out_addr: *mut u8, out_cap: usize, response: &[u8]) -> jint {
    if response.len() <= out_cap {
        // SAFETY: `response.len() <= out_cap` and the caller's `# Safety`
        // contract guarantees `out_addr..out_addr+out_cap` is writable and
        // non-aliasing with `response` (a Rust-owned Vec → a Java direct
        // buffer).
        unsafe {
            std::ptr::copy_nonoverlapping(response.as_ptr(), out_addr, response.len());
        }
        // Java buffer capacities are jint-bounded, so len <= cap
        // always fits i32.
        direct_complete_code(response.len())
    } else {
        direct_overflow_code(response.len())
    }
}

/// [`write_response_to_out`] for a synthesized error wire of
/// [`run_direct_symbol`]: on an overflow it also zeroes the first
/// [`stash::STASH_HANDLE_LEN`] bytes of `out` (what fits), so the resumable
/// `DirectStash.dispatchResumableAt0` caller — which reads an overflow handle
/// from there — never takes stale bytes (a previous overflow's token) for
/// this call's.  `dispatchDirect0` leaves `out` undefined on an overflow
/// anyway.
///
/// # Safety
///
/// As [`write_response_to_out`].
unsafe fn write_error_to_out(out_addr: *mut u8, out_cap: usize, response: &[u8]) -> jint {
    // SAFETY: the caller's contract, forwarded.
    let code = unsafe { write_response_to_out(out_addr, out_cap, response) };
    if code < 0 {
        // SAFETY: `min(out_cap, STASH_HANDLE_LEN)` bytes of the writable
        // `out` region (caller contract).
        unsafe { std::ptr::write_bytes(out_addr, 0, out_cap.min(stash::STASH_HANDLE_LEN)) };
    }
    code
}

/// `com.devfive.vespera.bridge.VesperaBridge.dispatchDirect0(ByteBuffer, int, ByteBuffer) -> int`
/// (private native; the public Java wrapper `dispatchDirect` validates
/// buffer directness and writability before crossing JNI)
///
/// **Direct-buffer** synchronous dispatch — the zero-JNI-region-copy
/// sibling of [`Java_...dispatchBytes`].
///
/// Contract (mirrored in the Java wrapper's javadoc):
/// * `in_buf` / `out_buf` MUST be **direct, writable** `ByteBuffer`s.
///   The public Java wrapper is the authoritative guard: it rejects
///   non-direct and read-only buffers before crossing JNI.  This private
///   native symbol deliberately does NOT call back into Java (for example,
///   `ByteBuffer.isReadOnly()`) because this ~2 µs direct path is selected
///   specifically to avoid per-request JNI calls beyond raw-address/capacity
///   resolution.  Callers that bypass the Java wrapper violate this ABI
///   contract and may hand Rust a read-only page as `&mut [u8]`.
/// * The wire request is read from `in_buf[0..in_len]` — explicit
///   `in_len`, **never** the buffer's position/limit (eliminates
///   the classic "forgot to flip()" corruption).
/// * Return `>= 0`: a complete wire response was written to
///   `out_buf[0..n]`.
/// * Return `< 0`: `-(required_size)` — the response did not fit.
///   `out_buf` contents are **undefined** (a prefix may have been
///   written).  `required_size` is exact, but retrying re-runs the
///   dispatch, so the Java side only auto-retries idempotent
///   methods.
/// * An `out_buf` smaller than [`vespera_inprocess::MIN_DIRECT_OUT_BYTES`]
///   (1 KiB) returns `-(MIN_DIRECT_OUT_BYTES)` **without dispatching**:
///   every wire synthesized after the handler ran (panic `500`, `504`
///   timeout, …) fits that minimum, so a retry never re-runs a handler
///   whose failure response merely overflowed.  The input checks run
///   first, so a request whose `in_len` is out of range or whose buffers
///   overlap is answered with its `400` wire instead, whatever the size of
///   `out_buf`; that wire is written only when it fits, else the call
///   returns its `-(required)` size as usual.
/// * `Integer.MIN_VALUE`: response size exceeds `i32::MAX`.
///
/// Compared with `dispatchBytes`, this path removes BOTH JNI
/// region copies (Java `byte[]` ↔ Rust), the per-call Java heap
/// array allocations, AND — via
/// [`vespera_inprocess::dispatch_into_async_borrowed`] — the
/// intermediate response `Vec` AND the request-side input copy: the
/// wire header is parsed **in place** from the borrowed `in_buf`, and
/// only a non-empty request body is copied into an owned `Bytes`
/// (axum's `Body` requires `'static` ownership), so a bodyless `GET`
/// copies nothing on the request side.  On the success path the wire
/// header and each body frame are written straight into `out_buf`.
/// `422` responses are materialised internally to preserve
/// `validation_errors` hoisting.
///
/// # Safety invariants (comment-locked)
///
/// 1. `in_buf` / `out_buf` stay rooted as live local refs for the
///    whole call — HotSpot neither moves nor frees the backing
///    memory of a direct buffer while its object is reachable.
/// 2. The raw addresses derived from them are used **only within
///    this function body** — never captured by closures, spawned
///    tasks, or returned structs.
/// 3. The input is read through a **borrowed** slice for the duration
///    of the synchronous `block_on` (no `Vec` copy).  Invariant 1
///    keeps the backing memory valid throughout and the borrow never
///    escapes the `block_on`, so nothing borrowed from the buffer
///    outlives the call.
/// 4. `in_buf` and `out_buf` are proven **non-overlapping** (SEC-1)
///    before the shared `&[u8]` / exclusive `&mut [u8]` are created, so
///    they never alias the same memory.
/// 5. `out_buf` is **writable** and covers at least `out_cap` bytes.  This is
///    an explicit ABI precondition of this private symbol, enforced by the
///    public Java wrapper's `isReadOnly()` checks (SEC-2).  Re-checking here
///    would add a hot-path JNI call, so the native side documents and trusts
///    that wrapper contract for speed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_VesperaBridge_dispatchDirect0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    in_buf: JByteBuffer<'local>,
    in_len: jint,
    out_buf: JByteBuffer<'local>,
) -> jint {
    run_direct_symbol(unowned_env, &in_buf, in_len, &out_buf, |input, out| {
        if let Some(code) = undersized_out_code(out.len()) {
            return Some(code);
        }
        block_on_shared_runtime(vespera_inprocess::dispatch_into_async_borrowed(input, out)).map(
            |dispatched| match dispatched {
                // n <= out_cap, and Java buffer capacities are jint-bounded,
                // so this always fits i32.
                vespera_inprocess::DirectWriteResult::Complete(n) => direct_complete_code(n),
                vespera_inprocess::DirectWriteResult::Overflow(required) => {
                    direct_overflow_code(required)
                }
            },
        )
    })
}

/// Shared body of the `ByteBuffer`-taking direct symbol (`dispatchDirect0`,
/// the public entry for untrusted callers): buffer resolution, then
/// [`dispatch_regions`] (validation, the SEC-1 overlap check, the panic
/// guard).  `dispatch` receives the borrowed input and the exclusive output
/// slice (see the safety invariants on
/// [`Java_com_devfive_vespera_bridge_VesperaBridge_dispatchDirect0`]) and
/// returns the `jint` code, or `None` when the runtime is unavailable.
fn run_direct_symbol<'local>(
    mut unowned_env: EnvUnowned<'local>,
    in_buf: &JByteBuffer<'local>,
    in_len: jint,
    out_buf: &JByteBuffer<'local>,
    dispatch: impl FnOnce(&[u8], &mut [u8]) -> Option<jint>,
) -> jint {
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                drain_graveyard();
                if in_buf.is_null() || out_buf.is_null() {
                    let _ = env.throw_new(
                        jni::jni_str!("java/lang/IllegalArgumentException"),
                        jni::jni_str!("in and out direct buffers must not be null"),
                    );
                    return Ok(DIRECT_UNREPRESENTABLE);
                }
                // Resolve the OUTPUT buffer FIRST, so any *later* failure
                // (notably an invalid `in_buf`) can still write a decodable
                // wire response into it instead of throwing — upholding the
                // dispatch* family contract that every failure yields a wire
                // response.  An output-resolution failure (null ⇒ heap buffer,
                // or JVM trouble) has no buffer to write into, so it propagates
                // via `?` → the RuntimeException `resolve` maps it to (defense
                // in depth behind the Java-side isDirect()/isReadOnly() guard).
                let (out_addr, out_cap) = direct_region(env, out_buf)?;
                debug_assert!(
                    !out_addr.is_null(),
                    "JNI direct output buffer address must be non-null"
                );
                // An address-level failure of a non-null `in_buf` (a heap /
                // non-direct buffer) becomes the `400` wire of
                // `dispatch_regions`.  GetDirectBufferAddress returns NULL
                // without raising a Java exception, but clear defensively so
                // the wire response is delivered with no exception in flight.
                let input = direct_region(env, in_buf).map_or_else(
                    |_| {
                        clear_pending_exception(env);
                        None
                    },
                    |(addr, cap)| Some((addr.cast_const(), cap)),
                );
                // SAFETY: both regions were just resolved from direct buffers
                // pinned by their live `in_buf` / `out_buf` local refs for the
                // whole call (invariant 1 of `dispatchDirect0`); `out_buf` is
                // writable by the Java wrapper's `isReadOnly()` guard (SEC-2).
                Ok(unsafe { dispatch_regions(input, in_len, out_addr, out_cap, dispatch) })
            })
            .resolve::<ThrowRuntimeExAndDefault>()
    }));
    guarded.unwrap_or_else(|payload| {
        discard_panic_payload(payload);
        DIRECT_UNREPRESENTABLE
    })
}

/// The JNI-free body of every direct symbol (buffer- and address-taking):
/// validate the input region, reject overlapping regions (SEC-1), run
/// `dispatch` over the borrowed input / exclusive output slices, and turn a
/// panic into the `500` panic wire written into `out` (the handler may have
/// run, so the caller must get a decodable response, not an exception).
///
/// `input` is `None` for an input buffer that could not be resolved (a heap
/// buffer, a `0` address): answered with a `400` wire.  `in_len` must lie
/// within the input region's length, else a `400` wire.
///
/// # Safety
///
/// * `out_addr` is non-null and `out_addr..out_addr+out_cap` is writable
///   memory that stays valid (not freed, not moved) for the whole call and
///   is not accessed by anyone else meanwhile (the Java caller is blocked in
///   the native method);
/// * when `input` is `Some((in_addr, in_cap))`, `in_addr..in_addr+in_cap` is
///   readable memory valid for the whole call.
///
/// Overlap between the two regions is checked here, so it is not part of the
/// contract.
unsafe fn dispatch_regions(
    input: Option<(*const u8, usize)>,
    in_len: jint,
    out_addr: *mut u8,
    out_cap: usize,
    dispatch: impl FnOnce(&[u8], &mut [u8]) -> Option<jint>,
) -> jint {
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some((in_addr, in_cap)) = input else {
            let err = vespera_inprocess::error_wire(
                400,
                "invalid in_buf (null, heap, or non-direct ByteBuffer)",
            );
            // SAFETY: the caller's contract on `out`; `err` is a Rust-owned Vec.
            return unsafe { write_error_to_out(out_addr, out_cap, &err) };
        };
        // Validate in_len against the region's real length — every failure
        // still produces a valid wire response in `out`, per the dispatch*
        // family contract.
        let Some(in_len) = usize::try_from(in_len).ok().filter(|&len| len <= in_cap) else {
            let err = vespera_inprocess::error_wire(
                400,
                "invalid in_len (negative or exceeds buffer capacity)",
            );
            // SAFETY: as above.
            return unsafe { write_error_to_out(out_addr, out_cap, &err) };
        };
        // SEC-1: reject overlapping input / output ranges.  Below we create a
        // shared `&[u8]` over the input and an exclusive `&mut [u8]` over the
        // output; if they alias (the caller passed the same buffer, or
        // overlapping `slice()`/`duplicate()` views, or overlapping addresses)
        // that is instant UB.  The Java wrapper cannot detect this for the
        // public `ByteBuffer` entry (it has no native address), so the check
        // lives here, for every entry point.
        if ranges_overlap(in_addr as usize, in_len, out_addr as usize, out_cap) {
            let err = vespera_inprocess::error_wire(
                400,
                "in_buf and out_buf must not overlap (aliasing would be undefined behavior)",
            );
            // SAFETY: as above.
            return unsafe { write_error_to_out(out_addr, out_cap, &err) };
        }
        // SAFETY: the caller's contract: `in_addr..in_addr+in_len`
        // (`in_len <= in_cap`) is readable and `out_addr..out_addr+out_cap`
        // writable for the whole call, and SEC-1 above proved the two do not
        // overlap.  The Java caller is blocked for the whole call, so both
        // stay valid throughout; the slices never escape `dispatch` (a
        // synchronous `block_on`).
        let input = unsafe { std::slice::from_raw_parts(in_addr, in_len) };
        let out = unsafe { std::slice::from_raw_parts_mut(out_addr, out_cap) };
        dispatch(input, out).unwrap_or_else(|| {
            let err = runtime_unavailable_wire();
            // SAFETY: as above; the slices are no longer used.
            unsafe { write_error_to_out(out_addr, out_cap, &err) }
        })
    }));
    // Not itself guarded: both callers run this under their own outer
    // `catch_unwind`, which is what catches a panic of this landing pad (the
    // panic wire's allocation).
    guarded.unwrap_or_else(|payload| {
        discard_panic_payload(payload);
        let err = panic_wire();
        // SAFETY: the caller's contract on `out`; `err` is a Rust-owned Vec
        // that cannot alias that memory.
        unsafe { write_error_to_out(out_addr, out_cap, &err) }
    })
}

/// A Java `(long address, int length)` pair as a raw region: `None` for a
/// `0` / negative address or a negative length (nothing is dereferenced).
/// The pointer takes the provenance the JVM exposed for the direct buffer's
/// native memory (`with_exposed_provenance_mut`).
fn address_region(addr: jlong, len: jint) -> Option<(*mut u8, usize)> {
    let len = usize::try_from(len).ok()?;
    let addr = usize::try_from(addr).ok().filter(|&a| a != 0)?;
    Some((std::ptr::with_exposed_provenance_mut::<u8>(addr), len))
}

/// Shared body of the **address-taking** direct symbols
/// (`DirectStash.dispatchResumableAt0`, `DirectStash.fetchAt0`): the same contract as
/// [`run_direct_symbol`] over native addresses the trusted package-private
/// Java caller resolved once per pooled buffer with `DirectStash.address0`
/// and cached next to the buffer (`BridgeThreadState`).  The success path
/// makes no JNI call at all: the `JNIEnv` is used only to throw for an
/// unusable OUTPUT region (no buffer to write a wire into).
///
/// # Safety argument (the Java caller's contract, comment-locked there)
///
/// 1. **Ownership.**  Both regions are the native memory of the calling
///    thread's own pooled direct `ByteBuffer`s (`ByteBuffer.allocateDirect`):
///    off-heap memory the GC never moves, freed only by the buffer's
///    `Cleaner` once the buffer object is unreachable.
/// 2. **Lifetime.**  The Java caller passes the address of a buffer it
///    holds in a local variable and keeps that buffer reachable until the
///    native call returned (`Reference.reachabilityFence`), so the memory
///    cannot be freed during the call; the cached address is re-resolved
///    whenever the pooled buffer is replaced (identity check), so it never
///    names a freed buffer.
/// 3. **Bounds.**  `in_len` is the length of the wire request the caller
///    just wrote into that buffer (`<= capacity`) and `out_cap` is the output
///    buffer's `capacity()`; the region of `[addr, addr + len)` is therefore
///    inside one live allocation.  Only `in_len` bytes of the input are read.
/// 4. **Exclusivity.**  The buffers are thread-confined (per-thread pool) and
///    the thread is blocked in this call; distinct allocations never overlap,
///    and [`dispatch_regions`] checks overlap anyway (SEC-1).
/// 5. **Writability.**  `allocateDirect` buffers are writable.
///
/// `after_panic` runs when the outer guard caught a panic, before the
/// `RuntimeException` is thrown: the caller releases whatever the dispatch
/// left behind for a reply that will now never be read (it must not unwind).
fn run_address_symbol(
    mut unowned_env: EnvUnowned<'_>,
    in_addr: jlong,
    in_len: jint,
    out_addr: jlong,
    out_cap: jint,
    dispatch: impl FnOnce(&[u8], &mut [u8]) -> Option<jint>,
    after_panic: impl FnOnce(),
) -> jint {
    let Some((out_ptr, out_len)) = address_region(out_addr, out_cap) else {
        let _ = unowned_env.with_env(|env| -> jni::errors::Result<()> {
            let _ = env.throw_new(
                jni::jni_str!("java/lang/IllegalArgumentException"),
                jni::jni_str!("invalid direct out address or capacity"),
            );
            Ok(())
        });
        return DIRECT_UNREPRESENTABLE;
    };
    // The input region is `in_len` long: the caller proves `in_len <=
    // capacity` (point 3), so nothing past the request is ever read.
    let input = address_region(in_addr, in_len).map(|(addr, len)| (addr.cast_const(), len));
    // The outer panic guard of this `extern "system"` symbol:
    // `dispatch_regions` catches a panic of the dispatch itself, but its own
    // landing pad (building the panic wire) and the graveyard drain run
    // outside that guard, and nothing may unwind into the JVM.
    let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drain_graveyard();
        // SAFETY: points 1–5 above: the output region is writable, live and
        // unshared for the whole call; the input region is readable and live.
        unsafe { dispatch_regions(input, in_len, out_ptr, out_len, dispatch) }
    }));
    guarded.unwrap_or_else(|payload| {
        discard_panic_payload(payload);
        // The dispatch may have stashed its response before the panic: with
        // the handle zeroed below nobody could ever redeem or discard it.
        after_panic();
        // No wire could be written: report it the way `fetchAt0` does (an
        // exception, not `Integer.MIN_VALUE` alone, which reads as "larger
        // than 2 GiB").  The handle area is zeroed first so a caller that
        // ignored the exception never reads a stale stash token.
        // SAFETY: `min(out_len, STASH_HANDLE_LEN)` bytes of the writable
        // `out` region (points 1–5 above).
        unsafe { std::ptr::write_bytes(out_ptr, 0, out_len.min(stash::STASH_HANDLE_LEN)) };
        let _ = unowned_env.with_env(|env| -> jni::errors::Result<()> {
            let _ = env.throw_new(
                jni::jni_str!("java/lang/RuntimeException"),
                jni::jni_str!("panic in Rust engine during a DIRECT dispatch"),
            );
            Ok(())
        });
        DIRECT_UNREPRESENTABLE
    })
}

/// `com.devfive.vespera.bridge.DirectStash.address0(ByteBuffer) -> long`
///
/// The native address of a direct buffer (`GetDirectBufferAddress`), `0`
/// for `null` or a non-direct buffer.  Called once per pooled buffer
/// allocation; the Java side caches the result next to the buffer (see
/// [`run_address_symbol`]).  One raw JNI call; it throws nothing.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_devfive_vespera_bridge_DirectStash_address0<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    buf: JByteBuffer<'local>,
) -> jlong {
    if buf.is_null() {
        return 0;
    }
    // SAFETY: a native method is entered with no exception pending on the
    // current thread's env (`raw_jni`'s CLEAN precondition), and `buf` is
    // the non-null `ByteBuffer` local ref the JVM passed in.
    unsafe { crate::raw_jni::direct_buffer_address(unowned_env.as_raw(), buf.as_raw()) }
        .map_or(0, |addr| {
            jlong::try_from(addr.expose_provenance()).unwrap_or(0)
        })
}

#[cfg(test)]
#[path = "jni_impl_direct_tests.rs"]
mod direct_tests;
