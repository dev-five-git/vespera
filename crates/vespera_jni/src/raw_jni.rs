//! Thin, audited wrappers over the raw JNI function table for the dispatch
//! hot paths.
//!
//! # Why
//!
//! Every safe `jni` 0.22 wrapper brackets the real JNI call with an
//! `ExceptionCheck` before it (`jni_call_no_post_check_ex!`) and often one
//! after it (`jni_call_post_check_ex!`): `JByteArray::len` is 2 raw calls,
//! `new_byte_array` 3, `set_region` 3, `call_method_unchecked` 3 (plus a TLS
//! `assert_top`), `get_direct_buffer_address` / `_capacity` 2 each.  The
//! pre-check guards against calling a JNI function with an exception in
//! flight; on the paths below that can never happen (see the invariant), so
//! each helper here issues the JNI function itself and — for the calls that
//! can run Java code — exactly ONE `ExceptionCheck` afterwards.
//!
//! # Module invariant (`CLEAN`)
//!
//! Every helper here, and every caller that uses them, returns with **no
//! pending Java exception** on the current thread: a call that may throw is
//! followed by one `ExceptionCheck`, and a thrown exception is cleared at
//! once (reported as [`Thrown`]).  Together with the JNI rule that a native
//! method is entered with no pending exception, this is what makes the
//! skipped pre-checks redundant: a helper is only ever called on a thread
//! whose previous JNI interaction left it clean.  The functions that cannot
//! throw at all for the arguments their callers prove ([`array_length`] of a
//! non-null array, [`set_byte_array_region`] / [`get_byte_array_region`]
//! inside the array's bounds, [`delete_local_ref`], [`delete_global_ref`], the
//! direct-buffer queries) are issued with no check.
//!
//! # Common safety contract
//!
//! Each `unsafe fn` here requires, in addition to what it lists itself:
//!
//! * `env` is the valid `JNIEnv` of the **current** OS thread, which is
//!   attached for the whole call (a native method's own env, or one resolved
//!   with `GetEnv` / `AttachCurrentThreadAsDaemon` by `crate::daemon_env`);
//! * no Java exception is pending (the `CLEAN` invariant above);
//! * every `jobject` argument is a live local or global reference (or `NULL`
//!   where the helper says so) of the type the JNI function expects.
//!
//! `jni::Env` is never constructed here, so none of `jni`'s own TLS frame
//! bookkeeping is involved: a local reference created by a helper belongs to
//! the current JNI local frame exactly as one created through `jni` would.

use jni::sys::{
    JNIEnv, JNINativeInterface_, jarray, jbyte, jbyteArray, jint, jmethodID, jobject, jsize, jvalue,
};

/// A Java method invoked through one of the `call_*` helpers threw; the
/// exception has already been cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thrown;

/// The JNI function table of `env`.
///
/// # Safety
///
/// `env` is a valid `JNIEnv` pointer of the current thread.
#[inline]
unsafe fn table<'a>(env: *mut JNIEnv) -> &'a JNINativeInterface_ {
    // SAFETY: a valid `JNIEnv` points at a non-null pointer to the VM's
    // function table, which lives for the whole VM lifetime.
    unsafe { &**env }
}

/// `ExceptionCheck`.
///
/// # Safety
///
/// `env` is the current thread's valid `JNIEnv` (allowed with an exception
/// pending: `ExceptionCheck` is one of the exception-safe JNI functions).
#[inline]
pub unsafe fn exception_check(env: *mut JNIEnv) -> bool {
    // SAFETY: see the function contract.
    unsafe { (table(env).v1_2.ExceptionCheck)(env) }
}

/// `ExceptionCheck` + `ExceptionClear` when one is pending: whether an
/// exception was pending (and therefore cleared).  Restores `CLEAN`.
///
/// # Safety
///
/// As [`exception_check`].
#[inline]
pub unsafe fn take_exception(env: *mut JNIEnv) -> bool {
    // SAFETY: `ExceptionCheck` and `ExceptionClear` are exception-safe JNI
    // functions on the current thread's env.
    unsafe {
        if exception_check(env) {
            (table(env).v1_1.ExceptionClear)(env);
            true
        } else {
            false
        }
    }
}

/// `GetArrayLength` of a **non-null** array.  It cannot throw (the JNI spec
/// lists no exception), so it is issued without a check.
///
/// # Safety
///
/// Common contract; `array` is a non-null array reference.
#[inline]
pub unsafe fn array_length(env: *mut JNIEnv, array: jarray) -> jsize {
    // SAFETY: see the function contract.
    unsafe { (table(env).v1_1.GetArrayLength)(env, array) }
}

/// `NewByteArray(len)`: a new local `byte[]`, or `None` when the VM could
/// not allocate it — then an `OutOfMemoryError` is PENDING and the caller
/// must clear it (or hand it to Java) before its next JNI call.
///
/// # Safety
///
/// Common contract; `len >= 0`.
#[inline]
pub unsafe fn new_byte_array(env: *mut JNIEnv, len: jsize) -> Option<jbyteArray> {
    // SAFETY: see the function contract.
    let array = unsafe { (table(env).v1_1.NewByteArray)(env, len) };
    (!array.is_null()).then_some(array)
}

/// `SetByteArrayRegion(array, start, src.len(), src)`.  Its only exception
/// is `ArrayIndexOutOfBoundsException` for a region outside the array, so a
/// region the caller proves in bounds is issued without a check.
///
/// # Safety
///
/// Common contract; `array` is a non-null `byte[]` and
/// `start + src.len() <= length(array)` (so `src.len()` fits a `jsize`).
#[inline]
pub unsafe fn set_byte_array_region(env: *mut JNIEnv, array: jbyteArray, start: jsize, src: &[u8]) {
    // In bounds by the contract, so the length fits `jsize`; the cast is
    // lossless.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let len = src.len() as jsize;
    // SAFETY: see the function contract; `src` is valid for `len` reads and
    // `u8` / `jbyte` share size and alignment.
    unsafe {
        (table(env).v1_1.SetByteArrayRegion)(env, array, start, len, src.as_ptr().cast::<jbyte>());
    }
}

/// `GetByteArrayRegion(array, 0, len, dst)` without a check (see
/// [`set_byte_array_region`] for why an in-bounds region cannot throw).
///
/// # Safety
///
/// Common contract; `array` is a non-null `byte[]` with
/// `len <= length(array)`, and `dst` is valid for `len` writes.  On return
/// all `len` bytes at `dst` are initialised.
#[inline]
pub unsafe fn get_byte_array_region(env: *mut JNIEnv, array: jbyteArray, len: jsize, dst: *mut u8) {
    // SAFETY: see the function contract.
    unsafe {
        (table(env).v1_1.GetByteArrayRegion)(env, array, 0, len, dst.cast::<jbyte>());
    }
}

/// A new local `byte[]` holding a copy of `bytes`: `NewByteArray` +
/// `SetByteArrayRegion` (2 raw calls; the region is the whole array that was
/// just allocated with this exact length, so it cannot throw).
///
/// `Err(JavaException)` when the allocation failed — the
/// `OutOfMemoryError` is left PENDING, as `jni`'s `byte_array_from_slice`
/// leaves it, so each caller keeps its existing policy (clear and fall back,
/// or let the guard hand it to Java).  `Err(InvalidArguments)` (nothing
/// pending, no JNI call made) when `bytes` is longer than a Java array can be.
///
/// # Safety
///
/// Common contract.
pub unsafe fn byte_array_from_slice(
    env: *mut JNIEnv,
    bytes: &[u8],
) -> jni::errors::Result<jbyteArray> {
    let len = jsize::try_from(bytes.len())
        .map_err(|_| jni::errors::Error::JniCall(jni::errors::JniError::InvalidArguments))?;
    // SAFETY: common contract; `len >= 0`.
    let Some(array) = (unsafe { new_byte_array(env, len) }) else {
        return Err(jni::errors::Error::JavaException);
    };
    // SAFETY: `array` was just allocated with exactly `bytes.len()` elements,
    // so `[0, len)` is in bounds.
    unsafe { set_byte_array_region(env, array, 0, bytes) };
    Ok(array)
}

/// `DeleteLocalRef` (cannot throw; `NULL` is a no-op for the JVM, skipped
/// here anyway).
///
/// # Safety
///
/// Common contract; `obj` is a LOCAL reference of the current frame (or
/// `NULL`) that the caller owns and never uses again.
#[inline]
pub unsafe fn delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() {
        return;
    }
    // SAFETY: see the function contract.
    unsafe { (table(env).v1_1.DeleteLocalRef)(env, obj) }
}

/// `NewGlobalRef`: `None` when the JVM is out of memory, or `obj` is a weak
/// reference whose object was collected.  It raises no exception either way.
///
/// # Safety
///
/// Common contract; `obj` is a non-null reference.
#[inline]
pub unsafe fn new_global_ref(env: *mut JNIEnv, obj: jobject) -> Option<jobject> {
    // SAFETY: see the function contract.
    let global = unsafe { (table(env).v1_1.NewGlobalRef)(env, obj) };
    (!global.is_null()).then_some(global)
}

/// `NewLocalRef`: `None` when `obj` is a weak reference whose object was
/// collected (or the JVM is out of memory).  It raises no exception.
///
/// # Safety
///
/// Common contract; `obj` is a non-null reference.
#[inline]
pub unsafe fn new_local_ref(env: *mut JNIEnv, obj: jobject) -> Option<jobject> {
    // SAFETY: see the function contract.
    let local = unsafe { (table(env).v1_2.NewLocalRef)(env, obj) };
    (!local.is_null()).then_some(local)
}

/// `DeleteGlobalRef` (cannot throw, exception-safe, creates no local
/// reference; `NULL` is skipped).
///
/// # Safety
///
/// `env` is the current thread's valid `JNIEnv` (a pending exception is
/// allowed); `obj` is a GLOBAL reference (or `NULL`) that the caller owns and
/// that nothing uses or deletes again — in particular no `jni::refs::Global`
/// wrapper of it may run its `Drop` afterwards.
#[inline]
pub unsafe fn delete_global_ref(env: *mut JNIEnv, obj: jobject) {
    if obj.is_null() {
        return;
    }
    // SAFETY: see the function contract.
    unsafe { (table(env).v1_1.DeleteGlobalRef)(env, obj) }
}

/// One `ExceptionCheck` after a `Call*MethodA`: `Err(Thrown)` (exception
/// cleared) when the Java method threw.
///
/// # Safety
///
/// As [`exception_check`].
#[inline]
unsafe fn after_call(env: *mut JNIEnv) -> Result<(), Thrown> {
    // SAFETY: see the function contract.
    if unsafe { take_exception(env) } {
        Err(Thrown)
    } else {
        Ok(())
    }
}

/// `CallVoidMethodA` + one `ExceptionCheck` (cleared on a throw).
///
/// # Safety
///
/// Common contract; `obj` is a non-null instance of the class `method` was
/// resolved on (or a subclass), `method` is a valid `void` method ID that
/// stays valid (its class pinned), and `args` matches its signature.
#[inline]
pub unsafe fn call_void_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Result<(), Thrown> {
    // SAFETY: see the function contract.
    unsafe {
        (table(env).v1_1.CallVoidMethodA)(env, obj, method, args.as_ptr());
        after_call(env)
    }
}

/// `CallIntMethodA` + one `ExceptionCheck` (cleared on a throw; the value
/// returned with a throw is garbage and never surfaced).
///
/// # Safety
///
/// As [`call_void_method`], for an `int` method.
#[inline]
pub unsafe fn call_int_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Result<jint, Thrown> {
    // SAFETY: see the function contract.
    unsafe {
        let value = (table(env).v1_1.CallIntMethodA)(env, obj, method, args.as_ptr());
        after_call(env).map(|()| value)
    }
}

/// `CallBooleanMethodA` + one `ExceptionCheck` (cleared on a throw).
///
/// # Safety
///
/// As [`call_void_method`], for a `boolean` method.
#[inline]
pub unsafe fn call_boolean_method(
    env: *mut JNIEnv,
    obj: jobject,
    method: jmethodID,
    args: &[jvalue],
) -> Result<bool, Thrown> {
    // SAFETY: see the function contract.
    unsafe {
        let value = (table(env).v1_1.CallBooleanMethodA)(env, obj, method, args.as_ptr());
        after_call(env).map(|()| value)
    }
}

/// `GetDirectBufferAddress`: `None` for a buffer that is not a direct
/// buffer (the JVM returns `NULL`; it throws nothing).
///
/// # Safety
///
/// Common contract; `buf` is a non-null `java.nio.Buffer` reference.
#[inline]
pub unsafe fn direct_buffer_address(env: *mut JNIEnv, buf: jobject) -> Option<*mut u8> {
    // SAFETY: see the function contract.
    let addr = unsafe { (table(env).v1_4.GetDirectBufferAddress)(env, buf) };
    (!addr.is_null()).then_some(addr.cast::<u8>())
}

/// `GetDirectBufferCapacity`: `None` for `-1` (not a direct buffer; it
/// throws nothing) or any other value that is not a valid length.
///
/// # Safety
///
/// Common contract; `buf` is a non-null `java.nio.Buffer` reference.
#[inline]
pub unsafe fn direct_buffer_capacity(env: *mut JNIEnv, buf: jobject) -> Option<usize> {
    // SAFETY: see the function contract.
    let cap = unsafe { (table(env).v1_4.GetDirectBufferCapacity)(env, buf) };
    usize::try_from(cap).ok()
}

/// `jvalue` for an object argument (`l`).
#[inline]
pub const fn obj_arg(obj: jobject) -> jvalue {
    jvalue { l: obj }
}

/// `jvalue` for an `int` argument (`i`).
#[inline]
pub const fn int_arg(value: jint) -> jvalue {
    jvalue { i: value }
}
