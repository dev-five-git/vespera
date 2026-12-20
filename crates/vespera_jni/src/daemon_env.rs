//! Thread-local cached daemon attachment to the JVM.
//!
//! Every JNI callback into the JVM needs a `JNIEnv` valid for the
//! calling OS thread.  Non-JVM threads (Tokio workers, `spawn_blocking`
//! pool threads) are not attached, so each callback would otherwise
//! `AttachCurrentThread` + detach — paying that cost **per call**.  On
//! the streaming hot path that is once per body chunk (≈ 4096 times for
//! a 1 GiB / 256 KiB stream), and for async completion once per
//! dispatch.
//!
//! [`with_cached_daemon_raw_env`] asks the JVM for the current thread's
//! `JNIEnv` with `GetEnv` on **every** call (a cheap, non-attaching
//! lookup) and only attaches when the thread is not attached:
//!
//! * If the thread is **already attached** (e.g. a JVM-owned servlet
//!   request thread driving `Runtime::block_on`), its env is *borrowed*
//!   for this one call and **never cached** — the JVM owns that
//!   attachment and may detach and later re-attach the thread, after
//!   which a cached `JNIEnv` pointer would dangle (use-after-detach UB).
//! * Otherwise the thread is attached as a **daemon**
//!   (`AttachCurrentThreadAsDaemon`, so it never blocks JVM shutdown)
//!   and the attachment is *owned*: only that ownership record is kept
//!   in TLS, and it releases the attachment with `DetachCurrentThread`
//!   from the thread-local destructor when the OS thread exits (e.g. a
//!   `spawn_blocking` worker reaped after its idle timeout).  Workers of
//!   the shared runtime stopped by `shutdown_runtime` exit normally and
//!   detach through the same destructor.  Threads still alive when the
//!   process exits never run it, which is harmless at process teardown.
//!   The attach cost is therefore still paid once per thread
//!   (the expensive part); the per-call `GetEnv` is a pointer lookup.
//!
//! # Safety invariant
//!
//! No `*mut jni::sys::JNIEnv` outlives the call that obtained it: the
//! pointer is produced by `GetEnv` / `AttachCurrentThreadAsDaemon` *for
//! the current thread* inside [`with_cached_daemon_raw_env`] and dereferenced
//! only within that same call, while the thread is provably attached.
//! The raw pointer is `!Send`/`!Sync`, and the copy handed to the callback
//! never escapes the closure.  The TLS record only remembers that THIS
//! module owns the thread's attachment (and for which `JavaVM`), so the
//! detach on thread exit targets the right VM; a record for a different VM
//! is replaced (detaching the old one) before attaching to the new one.
//!
//! A future polled across `.await` points may resume on a different
//! worker thread; that thread finds its own thread-local cell (empty, or
//! holding that thread's own record) and resolves its env there, so
//! correctness does not depend on thread affinity — only the amortised
//! attach count does.

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;

use jni::errors::jni_error_code_to_result;

/// Record of a daemon attachment THIS module created on the current
/// thread.  Dropped from the thread-local destructor on thread exit (or
/// when replaced for a different VM), detaching the thread.  Borrowed
/// (JVM-owned) attachments are never recorded.
struct OwnedAttachment {
    vm_ptr: *mut jni::sys::JavaVM,
    jvm: jni::JavaVM,
}

impl Drop for OwnedAttachment {
    fn drop(&mut self) {
        let raw_vm = self.jvm.get_raw();
        // SAFETY: `raw_vm` is a valid JavaVM pointer for this process.
        // `DetachCurrentThread` runs on the exact OS thread whose daemon
        // attachment we created in `resolve_current_env`, releasing the
        // JVM's per-thread state as that thread exits.
        unsafe {
            ((*(*raw_vm)).v1_1.DetachCurrentThread)(raw_vm);
        }
    }
}

thread_local! {
    /// Ownership record of this module's daemon attachment of the current
    /// OS thread (empty for unattached or JVM-owned threads).
    static DAEMON_ENV: RefCell<Option<OwnedAttachment>> = const { RefCell::new(None) };
}

/// Attach the current OS thread to the JVM as a daemon and return its
/// `JNIEnv`.
fn attach_daemon_thread(jvm: &jni::JavaVM) -> jni::errors::Result<*mut jni::sys::JNIEnv> {
    let raw_vm = jvm.get_raw();
    let mut env_ptr = ptr::null_mut::<c_void>();
    let mut args = jni::sys::JavaVMAttachArgs {
        version: jni::JNIVersion::V1_4.into(),
        name: ptr::null_mut(),
        group: ptr::null_mut(),
    };

    // SAFETY: `raw_vm` comes from `Env::get_java_vm()` and is therefore a
    // valid JavaVM pointer for this process.  JNI 1.4 provides
    // `AttachCurrentThreadAsDaemon`; the returned `JNIEnv` is valid only
    // on the current OS thread.  The sole caller below keeps only the
    // `OwnedAttachment` record (for the detach on thread exit) in
    // thread-local storage; the env pointer itself never outlives that
    // call and is re-resolved with `GetEnv` on every use.
    let res = unsafe {
        ((*(*raw_vm)).v1_4.AttachCurrentThreadAsDaemon)(
            raw_vm,
            &raw mut env_ptr,
            (&raw mut args).cast::<c_void>(),
        )
    };
    jni_error_code_to_result(res)?;
    if env_ptr.is_null() {
        return Err(jni::errors::Error::NullPtr("AttachCurrentThreadAsDaemon"));
    }

    Ok(env_ptr.cast())
}

/// The current thread's `JNIEnv` if it is attached to `jvm` right now.
fn current_env(jvm: &jni::JavaVM) -> Option<*mut jni::sys::JNIEnv> {
    let raw_vm = jvm.get_raw();
    let mut env_ptr = ptr::null_mut::<c_void>();
    let version: jni::sys::jint = jni::JNIVersion::V1_4.into();

    // SAFETY: `raw_vm` is a valid JavaVM pointer.  `GetEnv` reports
    // whether the current thread is already attached without creating a
    // new attachment.
    let res = unsafe { ((*(*raw_vm)).v1_2.GetEnv)(raw_vm, &raw mut env_ptr, version) };
    (res == jni::sys::JNI_OK && !env_ptr.is_null()).then(|| env_ptr.cast())
}

/// Resolve a `JNIEnv` valid for the current thread for the duration of
/// one call: `GetEnv` first (borrowed or our own still-live attachment),
/// else attach as a daemon and record ownership in `slot`.
fn resolve_current_env(
    jvm: &jni::JavaVM,
    slot: &mut Option<OwnedAttachment>,
) -> jni::errors::Result<*mut jni::sys::JNIEnv> {
    if let Some(env_ptr) = current_env(jvm) {
        return Ok(env_ptr);
    }
    // Not attached (Tokio worker / spawn_blocking thread).  Drop a record
    // for a DIFFERENT VM first (detaching that attachment), then attach as
    // a daemon and take ownership of the attachment lifecycle.  A record
    // for the SAME VM means our own attachment was released behind our
    // back; re-attaching under the existing record is correct.
    let requested_vm = jvm.get_raw();
    if slot
        .as_ref()
        .is_some_and(|owned| owned.vm_ptr != requested_vm)
    {
        *slot = None;
    }
    let env_ptr = attach_daemon_thread(jvm)?;
    if slot.is_none() {
        *slot = Some(OwnedAttachment {
            vm_ptr: requested_vm,
            jvm: jvm.clone(),
        });
    }
    Ok(env_ptr)
}

/// Run `callback` with the raw `JNIEnv` of the current thread, attaching it
/// as a daemon on first use (once per thread) and reusing that attachment
/// thereafter; the `JNIEnv` itself is re-resolved with `GetEnv` per call
/// (ONE raw JNI call on the hot path).
///
/// Used by the two callbacks that run off the Java caller thread — the
/// request-body pull (a `spawn_blocking` thread) and the `dispatchAsync`
/// completion (a Tokio worker) — through the raw helpers of
/// [`crate::raw_jni`].  No `jni::Env` / `AttachGuard` is built, so none of
/// `jni`'s TLS guard-level bookkeeping runs per call, and no local frame is
/// pushed: a callback deletes the (at most one) local reference it creates
/// itself.
///
/// # Callback contract (`CLEAN`)
///
/// The callback must return with no Java exception pending (every
/// `raw_jni` call that can throw is followed by one `ExceptionCheck` that
/// clears it), so no trailing `ExceptionCheck` is spent here on the hot path
/// (debug builds assert it).  A panic out of the callback cannot uphold
/// that, so on unwind the exception state is scrubbed before the panic is
/// resumed (unwinding still cannot cross the FFI boundary uncaught at the JNI
/// entry point).  Local references a panicking callback leaked stay in the
/// thread's base frame until the next one is deleted or the thread detaches;
/// a panic here is already a bug path.
///
/// # Safety argument
///
/// The pointer handed to `callback` was produced by `GetEnv` /
/// `AttachCurrentThreadAsDaemon` for THIS thread inside this call and is
/// valid until the thread detaches, which nothing on this thread does while
/// the callback runs; `callback` only borrows it for the call (it is a plain
/// `*mut`, so a callback that stashed it would itself need `unsafe` to use
/// it).  See the module-level safety invariant.
pub fn with_cached_daemon_raw_env<F, T>(jvm: &jni::JavaVM, callback: F) -> jni::errors::Result<T>
where
    F: FnOnce(*mut jni::sys::JNIEnv) -> T,
{
    DAEMON_ENV.with(|cell| {
        // Resolve under a short-lived borrow, then release it before
        // running the callback so a nested call on the same thread cannot
        // double-borrow the cell.
        let env_ptr = resolve_current_env(jvm, &mut cell.borrow_mut())?;
        match catch_unwind(AssertUnwindSafe(|| callback(env_ptr))) {
            Ok(value) => {
                // SAFETY: `env_ptr` is this thread's attached env (above);
                // `ExceptionCheck` is exception-safe.
                debug_assert!(
                    !unsafe { crate::raw_jni::exception_check(env_ptr) },
                    "a raw daemon-env callback left a Java exception pending"
                );
                Ok(value)
            }
            Err(payload) => {
                // SAFETY: as above; `take_exception` only checks and clears.
                let _ = unsafe { crate::raw_jni::take_exception(env_ptr) };
                resume_unwind(payload)
            }
        }
    })
}
