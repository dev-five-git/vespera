//! Sound, zero-fill-free reads of a Java `byte[]` region into an owned
//! `Vec<u8>`.
//!
//! `JByteArray::get_region` (and `Env::convert_byte_array`) require an
//! already-initialised `&mut [i8]` destination, which forces a
//! `vec![0u8; len]` whose every byte is then immediately overwritten by
//! the JNI copy — wasted work that, on the streaming request path, runs
//! once per body chunk (≈ 4096 times for a 1 GiB / 256 KiB upload).
//!
//! This helper instead hands the raw `GetByteArrayRegion` JNI entry a
//! pointer into the `Vec`'s **uninitialised** spare capacity — exactly
//! how jni's own `convert_byte_array` calls `GetByteArrayRegion`
//! internally — and only `set_len`s after the copy.  No `&mut [i8]`
//! reference over uninitialised memory is ever created, so there is no
//! `slice::from_raw_parts_mut`-over-uninit UB (the precise reason the
//! previous code zero-filled first).  The region is always proven in bounds
//! by the caller, so the read is ONE raw JNI call with no exception check
//! (see [`crate::raw_jni`]).
//!
//! The JNI-free half — [`fill_spare`] (reserve, fill through a raw pointer,
//! `set_len`) — is the only `unsafe` here that does not need a JVM, so it is
//! unit-tested under Miri.

use jni::sys::{JNIEnv, jbyteArray, jsize};

/// Read `array[0..len]` into a fresh `Vec<u8>` of length `len` with ONE raw
/// JNI call (`GetByteArrayRegion`, no exception check, no zero-fill).
///
/// `Err(NoMemory)` when the Rust-side reservation fails (no JNI call is made
/// then, nothing is pending): the request-ingress read (`jni_impl.rs`) maps
/// it to a wire `413`, the streaming chunk pull (`streaming_closures.rs`) to
/// a `RequestChunk::Error`.  `Err(InvalidArguments)` when `len` does not fit
/// a `jsize` (impossible under the contract).
///
/// # Safety
///
/// The common contract of [`crate::raw_jni`] (`env` is the current thread's
/// env, no exception pending), `array` is a non-null `byte[]`, and
/// `len <= length(array)` — the caller proved it (the array's own length, or
/// a read count it checked against that length), so the region read cannot
/// throw and always initialises all `len` bytes.
pub unsafe fn read_byte_array_in_bounds(
    env: *mut JNIEnv,
    array: jbyteArray,
    len: usize,
) -> jni::errors::Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let region_len = jsize::try_from(len)
        .map_err(|_| jni::errors::Error::JniCall(jni::errors::JniError::InvalidArguments))?;
    // SAFETY: `fill` initialises all `len` bytes at `dst` before returning
    // `Ok` — `GetByteArrayRegion` of an in-bounds region (the function
    // contract) copies the whole region and cannot throw.  Only a raw
    // `*mut u8` into the reserved spare capacity is handed to JNI.
    unsafe {
        fill_spare(
            len,
            || jni::errors::Error::JniCall(jni::errors::JniError::NoMemory),
            |dst| {
                crate::raw_jni::get_byte_array_region(env, array, region_len, dst);
                Ok(())
            },
        )
    }
}

/// Build a `Vec<u8>` of exactly `len` bytes without zero-filling it:
/// reserve `len` bytes, let `fill` write them through a raw pointer into
/// the spare capacity, and only then `set_len`.
///
/// The reservation is fallible: a very large `len` (a multi-GB request that
/// passed an unlimited / loose ingress cap, or genuine memory pressure) must
/// NOT reach Rust's infallible-allocation OOM handler, which ABORTS the
/// process — and an abort takes down the host JVM, uncatchable by the
/// `catch_unwind` guards at the JNI entry points.  A failed reservation
/// returns `on_oom()` before `fill` is called, and the caller decides what
/// that means.  When `fill` fails, the `Vec` is dropped at length 0, so no
/// uninitialised byte is ever observable.
///
/// # Safety
///
/// When `fill` returns `Ok(())` it must have initialised all `len` bytes
/// starting at the pointer it was given (valid for `len` writes, and only
/// for the duration of the call).
unsafe fn fill_spare<E>(
    len: usize,
    on_oom: impl FnOnce() -> E,
    fill: impl FnOnce(*mut u8) -> Result<(), E>,
) -> Result<Vec<u8>, E> {
    let mut vec: Vec<u8> = Vec::new();
    vec.try_reserve_exact(len).map_err(|_| on_oom())?;
    fill(vec.as_mut_ptr())?;
    // SAFETY: `try_reserve_exact(len)` made the capacity at least `len`, and
    // the caller's contract says `fill` returning `Ok` initialised all `len`
    // bytes.
    unsafe {
        vec.set_len(len);
    }
    Ok(vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_spare_exposes_exactly_the_filled_bytes() {
        let src = b"vespera wire bytes";
        // SAFETY: the closure writes all `src.len()` bytes before `Ok`.
        let vec = unsafe {
            fill_spare(
                src.len(),
                || "oom",
                |dst| {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len());
                    Ok(())
                },
            )
        }
        .unwrap();
        assert_eq!(vec, src);
        assert!(vec.capacity() >= src.len());
    }

    #[test]
    fn fill_spare_failure_never_exposes_uninit_bytes() {
        // A partial write followed by an error: the half-initialised buffer
        // must be dropped without being read (Miri flags any uninit read).
        // SAFETY: the closure returns `Err`, so nothing is assumed written.
        let result = unsafe {
            fill_spare(
                8,
                || "oom",
                |dst| {
                    dst.write(1);
                    Err("filled 1 of 8")
                },
            )
        };
        assert_eq!(result, Err("filled 1 of 8"));
    }

    #[test]
    fn fill_spare_maps_an_impossible_reservation_to_on_oom() {
        let mut called = false;
        // SAFETY: never reached — the reservation fails first.
        let result = unsafe {
            fill_spare(
                usize::MAX,
                || "oom",
                |_| {
                    called = true;
                    Ok(())
                },
            )
        };
        assert_eq!(result, Err("oom"));
        assert!(!called, "fill must not run without a reservation");
    }
}
