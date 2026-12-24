//! The caller-thread response-body sink ([`LocalPush`]) of the streaming
//! symbols — a child module of `streaming_closures` (split out to keep that
//! file within the 1000-line source cap), so it shares the parent's private
//! method cache and cold-path helpers.

use std::cell::Cell;
use std::ops::ControlFlow;

use jni::objects::{JByteArray, JObject};
use jni::sys::{JNIEnv, jbyteArray, jint, jobject};
use jni::{JValue, jni_sig, jni_str};

use super::{LocalEnv, MethodCache, fallback_result, with_env_view};
use crate::jni_impl::clear_pending_exception;
use crate::jni_impl::streaming_buffer::{PushArray, Retained, StreamingChunkBuffer, retain_array};
use crate::raw_jni::{self, Thrown, int_arg, obj_arg};

/// The response-body sink shared by every streaming JNI entry point that
/// writes a response body (`dispatchStreaming`, `dispatchFullStreaming`, the
/// two `*WithHeader` symbols and `DirectStash.stream0`).
///
/// Runs on the Java caller thread only (see the module docs): it uses the
/// native method's env and the caller's **local** `OutputStream` reference.
/// Per segment: `SetByteArrayRegion` + `CallVoidMethodA` + one
/// `ExceptionCheck` (3 raw JNI calls); per flush hint (an **empty** chunk
/// from the header-first dispatchers): `CallVoidMethodA` + one
/// `ExceptionCheck` (2).
///
/// The Java-side buffer starts at the pooled per-thread array (initially
/// `streaming_buffer::MIN_STREAMING_BUFFER_BYTES`) and grows — straight to the next power of two
/// that holds the frame, capped at the configured chunk size — the first
/// time a frame does not fit, so a large body still crosses JNI in
/// chunk-sized segments while an SSE stream of small events keeps a 16 KiB
/// array.  A grown array is a local reference of the native frame; [`Self::finish`]
/// hands it to the per-thread pool.
///
/// `reached` (when given) is set as soon as the sink accepts ANY segment of
/// a chunk, so the non-header symbols can tell "bytes reached Java" apart
/// from the returned `ControlFlow` (a chunk split into several segments can
/// fail after its first segment was already written).
pub struct LocalPush<'a> {
    env: LocalEnv<'a>,
    stream: jobject,
    methods: Option<&'static MethodCache>,
    /// The array segments are written through.
    array: jbyteArray,
    array_len: usize,
    /// Keeps the pooled global alive while `array` may point at it.
    _pooled: Option<StreamingChunkBuffer>,
    /// `array` is a local ref of the native frame (a weakly pooled or a grown
    /// one): deleted when superseded, else freed with the frame.
    is_local: bool,
    /// `array` replaced the checked-out one: [`Self::finish`] pools it.
    grown: bool,
    chunk_size: usize,
    /// Largest frame this dispatch asked to write (capped at `chunk_size`):
    /// the pool's shrink policy input.
    needed: usize,
    reached: Option<&'a Cell<bool>>,
    /// Latches once the Java `OutputStream` errors (e.g. the client
    /// disconnected mid-download): later frames are a cheap no-op instead of
    /// crossing JNI into a broken sink again.
    failed: bool,
}

/// What a finished [`LocalPush`] reports to the per-thread buffer pool.
pub struct PushReport {
    /// Largest frame the dispatch wrote (bytes, `<= chunk size`).
    pub needed: usize,
    /// The grown array, as the reference the per-thread pool keeps (strong
    /// up to 64 KiB, weak above: `streaming_buffer::retain_array`) for the next
    /// dispatch on this thread.
    pub grown: Option<(Retained, usize)>,
}

impl<'a> LocalPush<'a> {
    /// A sink writing to `stream` (non-null) through the pooled `buf` of
    /// `buf_len` bytes.
    pub fn new(
        env: LocalEnv<'a>,
        stream: &JObject<'_>,
        buf: PushArray,
        buf_len: usize,
        methods: Option<&'static MethodCache>,
        reached: Option<&'a Cell<bool>>,
    ) -> Self {
        let (array, pooled) = match buf {
            PushArray::Global(global) => (global.as_raw(), Some(global)),
            PushArray::Local(local) => (local, None),
        };
        Self {
            env,
            stream: stream.as_raw(),
            methods,
            array,
            array_len: buf_len,
            is_local: pooled.is_none(),
            _pooled: pooled,
            grown: false,
            chunk_size: crate::jni_impl::streaming_chunk_size().max(buf_len),
            needed: 0,
            reached,
            failed: false,
        }
    }

    /// Deliver one response chunk (an empty one is a flush hint).
    pub fn push(&mut self, chunk: &[u8]) -> ControlFlow<()> {
        if self.failed {
            return ControlFlow::Break(());
        }
        let outcome = if chunk.is_empty() {
            self.flush()
        } else {
            self.needed = self.needed.max(chunk.len().min(self.chunk_size));
            self.ensure_capacity(chunk.len());
            let seg_len = self.array_len;
            let (env, stream, array, methods) =
                (self.env.ptr, self.stream, self.array, self.methods);
            write_segments(chunk, seg_len, self.reached, |seg| {
                // SAFETY: caller thread inside the native method (`LocalEnv`),
                // clean on entry; `array` is a live `byte[]` of `seg_len`
                // elements and `seg.len() <= seg_len`, so the region write is
                // in bounds and cannot throw; `stream` is the caller's
                // non-null local `OutputStream` ref.
                unsafe {
                    raw_jni::set_byte_array_region(env, array, 0, seg);
                    output_stream_write(env, methods, stream, array, seg.len())
                }
            })
        };
        if outcome.is_err() {
            self.failed = true;
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    fn flush(&self) -> Result<(), Thrown> {
        if let Some(cache) = self.methods {
            // SAFETY: as in `push`; `flush()V` takes no arguments.
            return unsafe {
                raw_jni::call_void_method(
                    self.env.ptr,
                    self.stream,
                    cache.output_stream_flush.raw(),
                    &[],
                )
            };
        }
        // SAFETY: as in `push` (cold by-name fallback).
        unsafe {
            with_env_view(self.env.ptr, |env| {
                let stream = JObject::from_raw(env, self.stream);
                let flushed = env.call_method(&stream, jni_str!("flush"), jni_sig!("()V"), &[]);
                fallback_result(env, flushed.map(|_| ()))
            })
        }
    }

    /// Grow the array so a `frame_len` frame crosses JNI in one segment,
    /// up to the chunk size.  An allocation failure keeps the current array
    /// (the frame is then written in smaller segments).
    fn ensure_capacity(&mut self, frame_len: usize) {
        let target = grown_push_len(self.array_len, frame_len, self.chunk_size);
        if target <= self.array_len {
            return;
        }
        let Ok(len) = jint::try_from(target) else {
            return;
        };
        // SAFETY: caller thread inside the native method, clean on entry.
        let Some(array) = (unsafe { raw_jni::new_byte_array(self.env.ptr, len) }) else {
            // OOM: clear it (`CLEAN`) and keep writing through the old array.
            // SAFETY: as above.
            let _ = unsafe { raw_jni::take_exception(self.env.ptr) };
            return;
        };
        if self.is_local {
            // SAFETY: a local ref of this native frame that only this sink
            // holds, and no longer uses.
            unsafe { raw_jni::delete_local_ref(self.env.ptr, self.array) };
        }
        self.array = array;
        self.array_len = target;
        self.is_local = true;
        self.grown = true;
    }

    /// End of the dispatch (it returned normally): promote a grown array to the
    /// pool's (strong or weak) global ref.  Its local ref goes with the native
    /// frame, which ends right after.
    pub fn finish(self, env: &mut jni::Env<'_>) -> PushReport {
        let mut grown = None;
        if self.grown {
            // SAFETY: a live local `byte[]` ref of this native frame created
            // by `ensure_capacity`; the wrapper does not own it.
            let array = unsafe { JByteArray::from_raw(env, self.array) };
            match retain_array(env, &array, self.array_len, None) {
                Ok(retained) => grown = Some((retained, self.array_len)),
                Err(_) => clear_pending_exception(env),
            }
        }
        PushReport {
            needed: self.needed,
            grown,
        }
    }
}

/// The length a push array grows to for a `frame_len` frame: unchanged when
/// the frame fits (or the array is already at `chunk_size`), else the next
/// power of two holding the frame — at least double — capped at `chunk_size`.
pub fn grown_push_len(current: usize, frame_len: usize, chunk_size: usize) -> usize {
    if frame_len <= current || current >= chunk_size {
        return current;
    }
    frame_len
        .checked_next_power_of_two()
        .unwrap_or(usize::MAX)
        .max(current.saturating_mul(2))
        .min(chunk_size)
}

/// `OutputStream.write(byte[], 0, len)`.
///
/// # Safety
///
/// `raw_jni` common contract; `stream` is a non-null `OutputStream`, `array`
/// a non-null `byte[]` of at least `len` elements.
unsafe fn output_stream_write(
    env: *mut JNIEnv,
    methods: Option<&'static MethodCache>,
    stream: jobject,
    array: jbyteArray,
    len: usize,
) -> Result<(), Thrown> {
    // `len` <= the array length, itself a `jsize`.
    let len = jint::try_from(len).map_err(|_| Thrown)?;
    if let Some(cache) = methods {
        // SAFETY: resolved on `java.io.OutputStream` as `([BII)V` (class
        // pinned); the three arguments match that signature.
        return unsafe {
            raw_jni::call_void_method(
                env,
                stream,
                cache.output_stream_write.raw(),
                &[obj_arg(array), int_arg(0), int_arg(len)],
            )
        };
    }
    // SAFETY: forwarded (cold by-name fallback).
    unsafe {
        with_env_view(env, |env| {
            let stream = JObject::from_raw(env, stream);
            let array = JObject::from_raw(env, array);
            let written = env.call_method(
                &stream,
                jni_str!("write"),
                jni_sig!("([BII)V"),
                &[JValue::Object(&array), JValue::Int(0), JValue::Int(len)],
            );
            fallback_result(env, written.map(|_| ()))
        })
    }
}

/// Writes `chunk` through `write_segment` in `seg_len` pieces, latching
/// `reached` after each piece the sink accepted.  The first failing piece
/// stops the loop (the remaining segments are never attempted), and an
/// earlier accepted piece keeps `reached` set.
pub fn write_segments<E>(
    chunk: &[u8],
    seg_len: usize,
    reached: Option<&Cell<bool>>,
    mut write_segment: impl FnMut(&[u8]) -> Result<(), E>,
) -> Result<(), E> {
    for seg in chunk.chunks(seg_len.max(1)) {
        write_segment(seg)?;
        if let Some(reached) = reached {
            reached.set(true);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::grown_push_len;

    #[rstest]
    #[case::fits(16_384, 100, 262_144, 16_384)]
    #[case::exact_fit(16_384, 16_384, 262_144, 16_384)]
    #[case::doubles_at_least(16_384, 16_385, 262_144, 32_768)]
    #[case::jumps_to_the_frame(16_384, 65_536, 262_144, 65_536)]
    #[case::capped_at_chunk(16_384, 1_000_000, 262_144, 262_144)]
    #[case::already_at_chunk(262_144, 1_000_000, 262_144, 262_144)]
    #[case::small_chunk_config(16_384, 20_000, 4_096, 16_384)]
    fn push_buffer_growth(
        #[case] current: usize,
        #[case] frame: usize,
        #[case] chunk: usize,
        #[case] expected: usize,
    ) {
        assert_eq!(grown_push_len(current, frame, chunk), expected);
    }
}
