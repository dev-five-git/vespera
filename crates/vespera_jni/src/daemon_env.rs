//! Daemon attachment of native threads to the JVM.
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
//!   and the attachment is *owned*: [`detach_on_thread_exit`] releases it
//!   with `DetachCurrentThread` when the OS thread exits (e.g. a
//!   `spawn_blocking` worker reaped after its idle timeout, or the workers
//!   of the shared runtime stopped by `shutdown_runtime`).  Threads still
//!   alive when the process exits never run it, which is harmless at
//!   process teardown.
//!   The attach cost is therefore still paid once per thread
//!   (the expensive part); the per-call `GetEnv` is a pointer lookup.
//!
//! # Safety invariant
//!
//! No `*mut jni::sys::JNIEnv` outlives the call that obtained it: the
//! pointer is produced by `GetEnv` / `AttachCurrentThreadAsDaemon` *for
//! the current thread* inside [`with_cached_daemon_raw_env`] and dereferenced
//! only within that same call, while the thread is provably attached.
//! The callback gets it as a [`LocalEnv`] of a lifetime of its own, so no copy
//! escapes the closure.
//!
//! A future polled across `.await` points may resume on a different
//! worker thread; that thread resolves its own env, so correctness does not
//! depend on thread affinity — only the amortised attach count does.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;

use jni::errors::jni_error_code_to_result;
use jni::sys::{JNIEnv, jobject};

use crate::raw_jni::{self, LocalEnv};

/// Release this module's attachment of the current, exiting thread.
///
/// # Safety
///
/// `vm` is the process's `JavaVM`.
unsafe fn detach_current_thread(vm: *mut jni::sys::JavaVM) {
    // SAFETY: forwarded.  Runs on the exiting OS thread itself; a thread
    // detached meanwhile by other code is a no-op for the JVM.
    unsafe { ((*(*vm)).v1_1.DetachCurrentThread)(vm) };
}

/// Have the current thread detached from `vm` when it exits; `false` when
/// that could not be arranged.
///
/// Windows: a fiber-local-storage callback, NOT a `thread_local!`
/// destructor.  Older standard libraries (Rust 1.88, this crate's MSRV, for
/// one) run those under the loader lock, where `DetachCurrentThread` can stop
/// the whole JVM: it waits for a running safepoint, the safepoint waits for a
/// Java thread that is just starting, and that thread waits for the loader lock
/// (<https://github.com/jni-rs/jni-rs/issues/701>).  FLS callbacks run
/// before the lock is taken.
#[cfg(windows)]
fn detach_on_thread_exit(vm: *mut jni::sys::JavaVM) -> bool {
    use std::sync::OnceLock;

    type Callback = unsafe extern "system" fn(*const c_void);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FlsAlloc(callback: Option<Callback>) -> u32;
        fn FlsSetValue(index: u32, value: *const c_void) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlDllShutdownInProgress() -> u8;
    }

    /// Runs on the exiting thread, only when its value (the VM) is set.
    unsafe extern "system" fn detach(vm: *const c_void) {
        // SAFETY: `vm` is the pointer stored below.  In a thread that calls
        // `exit` every other thread is already gone, along with whatever VM
        // lock it held: detaching could block for ever.
        unsafe {
            if RtlDllShutdownInProgress() == 0 {
                detach_current_thread(vm.cast_mut().cast());
            }
        }
    }

    const FLS_OUT_OF_INDEXES: u32 = u32::MAX;
    static INDEX: OnceLock<u32> = OnceLock::new();
    // SAFETY: `detach` lives as long as the library, which is never unloaded
    // while a thread of its runtime runs.
    let index = *INDEX.get_or_init(|| unsafe { FlsAlloc(Some(detach)) });
    // SAFETY: a valid index; the value is only read by `detach`.
    index != FLS_OUT_OF_INDEXES && unsafe { FlsSetValue(index, vm.cast_const().cast()) } != 0
}

/// Have the current thread detached from `vm` when it exits (from a
/// thread-local destructor); `false` when that could not be arranged.
#[cfg(not(windows))]
fn detach_on_thread_exit(vm: *mut jni::sys::JavaVM) -> bool {
    struct Attached(*mut jni::sys::JavaVM);

    impl Drop for Attached {
        fn drop(&mut self) {
            // SAFETY: the process's VM (below).
            unsafe { detach_current_thread(self.0) };
        }
    }

    thread_local! {
        static ATTACHED: std::cell::OnceCell<Attached> = const { std::cell::OnceCell::new() };
    }
    ATTACHED
        .try_with(|attached| {
            attached.get_or_init(|| Attached(vm));
        })
        .is_ok()
}

/// Attach the current OS thread to the JVM as a daemon until it exits
/// ([`detach_on_thread_exit`]) and return its `JNIEnv`.
fn attach_daemon_thread(jvm: &jni::JavaVM) -> jni::errors::Result<*mut jni::sys::JNIEnv> {
    let raw_vm = jvm.get_raw();
    let mut env_ptr = ptr::null_mut::<c_void>();
    let mut args = jni::sys::JavaVMAttachArgs {
        version: jni::JNIVersion::V1_4.into(),
        name: ptr::null_mut(),
        group: ptr::null_mut(),
    };

    // SAFETY: `raw_vm` is the process's JavaVM ([`java_vm`]).  JNI 1.4 provides
    // `AttachCurrentThreadAsDaemon`; the returned `JNIEnv` is valid only
    // on the current OS thread, is used only within the calling
    // `with_cached_daemon_raw_env` and re-resolved with `GetEnv` on every
    // later use.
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
    if !detach_on_thread_exit(raw_vm) {
        // The JVM would keep the exited thread attached for ever.
        // SAFETY: the process's VM; attached just above.
        unsafe { detach_current_thread(raw_vm) };
        return Err(jni::errors::Error::JniCall(jni::errors::JniError::Unknown));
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

/// The current thread's `JNIEnv`, attaching it as a daemon when it is not.
fn attached_env(jvm: &jni::JavaVM) -> jni::errors::Result<*mut JNIEnv> {
    current_env(jvm).map_or_else(|| attach_daemon_thread(jvm), Ok)
}

/// The process's `JavaVM`, `None` when the JVM refuses it.
fn java_vm(env: LocalEnv<'_>) -> Option<jni::JavaVM> {
    // Set when the JVM loaded the library (`mark_jni_loaded`), except by a
    // hand-written `JNI_OnLoad`.
    jni::JavaVM::singleton().ok().or_else(|| {
        // SAFETY: the current thread's env; the VM it names is valid as long
        // as the process.
        unsafe { raw_jni::java_vm(env.raw()).map(|vm| jni::JavaVM::from_raw(vm)) }
    })
}

/// Run `callback` with the raw `JNIEnv` of the current thread, attaching it
/// as a daemon on first use (once per thread) and reusing that attachment
/// thereafter; the `JNIEnv` itself is re-resolved with `GetEnv` per call
/// (ONE raw JNI call and no thread-local access of ours on the hot path).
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
/// the callback runs; `callback` only borrows it for the call (the lifetime of
/// the [`LocalEnv`]).  See the module-level safety invariant.
pub fn with_cached_daemon_raw_env<F, T>(jvm: &jni::JavaVM, callback: F) -> jni::errors::Result<T>
where
    F: FnOnce(LocalEnv<'_>) -> T,
{
    let env_ptr = attached_env(jvm)?;
    // SAFETY: this thread's env, attached at least until the callback returned.
    let env = unsafe { LocalEnv::from_raw(env_ptr) };
    match catch_unwind(AssertUnwindSafe(|| callback(env))) {
        Ok(value) => {
            // SAFETY: `env_ptr` is this thread's attached env (above);
            // `ExceptionCheck` is exception-safe.
            debug_assert!(
                !unsafe { raw_jni::exception_check(env_ptr) },
                "a raw daemon-env callback left a Java exception pending"
            );
            Ok(value)
        }
        Err(payload) => {
            env.clear_exception();
            resume_unwind(payload)
        }
    }
}

/// An owned global reference (a weak one: [`WeakRef`]) to an object a dispatch
/// hands to another thread (the `InputStream` a producer reads, the future a
/// worker completes) or keeps for the next dispatch, with the VM to reach it
/// from there.
///
/// Created with ONE raw JNI call and released with one ([`Self::delete`], or
/// on drop from any thread); `jni::refs::Global` spends an `ExceptionCheck`
/// more on creation and builds an attach guard to drop.
pub struct GlobalRef<const WEAK: bool = false> {
    vm: jni::JavaVM,
    raw: jobject,
}

/// A weak global reference: the collector may clear it, so the object is only
/// reached through a new strong one (`raw_jni::new_global_ref` /
/// `raw_jni::new_local_ref` of [`GlobalRef::as_raw`]).
pub type WeakRef = GlobalRef<true>;

// SAFETY: a JNI global reference is valid on, and may be deleted from, any
// thread; `raw` is only used through an env of the thread using it.
unsafe impl<const WEAK: bool> Send for GlobalRef<WEAK> {}
// SAFETY: as above; a shared `GlobalRef` only hands out copies of the handle.
unsafe impl<const WEAK: bool> Sync for GlobalRef<WEAK> {}

impl<const WEAK: bool> GlobalRef<WEAK> {
    /// A global reference to `obj`; `None` (nothing pending) when the JVM is
    /// out of memory, or `obj` a weak reference whose object is gone.
    ///
    /// # Safety
    ///
    /// The common contract of [`crate::raw_jni`]; `obj` is a non-null live
    /// reference.
    pub unsafe fn new(env: LocalEnv<'_>, obj: jobject) -> Option<Self> {
        let vm = java_vm(env)?;
        // SAFETY: forwarded.
        let raw = unsafe {
            if WEAK {
                raw_jni::new_weak_global_ref(env.raw(), obj)
            } else {
                raw_jni::new_global_ref(env.raw(), obj)
            }
        }?;
        Some(Self { vm, raw })
    }

    pub const fn vm(&self) -> &jni::JavaVM {
        &self.vm
    }

    /// The reference itself, valid while `self` lives.
    pub const fn as_raw(&self) -> jobject {
        self.raw
    }

    /// Release the reference on an env already at hand.
    pub fn delete(self, env: LocalEnv<'_>) {
        let owned = std::mem::ManuallyDrop::new(self);
        // SAFETY: owned, and no `Drop` runs.
        unsafe { owned.release(env) };
    }

    /// # Safety
    ///
    /// Called once; the reference is never used again.
    unsafe fn release(&self, env: LocalEnv<'_>) {
        // SAFETY: the current thread's env; `raw` is of the kind `WEAK` says.
        unsafe {
            if WEAK {
                raw_jni::delete_weak_global_ref(env.raw(), self.raw);
            } else {
                raw_jni::delete_global_ref(env.raw(), self.raw);
            }
        }
    }
}

impl<const WEAK: bool> Drop for GlobalRef<WEAK> {
    fn drop(&mut self) {
        // Only a VM that is shutting down refuses the env: nothing to free.
        // Not through `with_cached_daemon_raw_env`: a failed setup drops its
        // reference with the `OutOfMemoryError` still pending, which the
        // deletion allows.
        if let Ok(env) = attached_env(&self.vm) {
            // SAFETY: this thread's env; dropped, so not used again.
            unsafe { self.release(LocalEnv::from_raw(env)) };
        }
    }
}
