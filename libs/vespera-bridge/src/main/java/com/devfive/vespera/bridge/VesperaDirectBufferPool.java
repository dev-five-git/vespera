package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.Map;
import java.util.Objects;

import com.devfive.vespera.bridge.VesperaBridge.BufferTooSmallException;
import com.devfive.vespera.bridge.VesperaBridge.HeaderSource;
import com.devfive.vespera.bridge.VesperaWireCodec.ExposedByteArrayOutputStream;

/**
 * Per-thread reusable <strong>direct</strong> {@link ByteBuffer} pool
 * for the {@link VesperaBridge#dispatchDirect(ByteBuffer, int, ByteBuffer)}
 * fast path — the allocation-amortising layer that backs the public
 * {@code dispatchDirectPooled} entry points.
 *
 * <p>Split out of {@link VesperaBridge} (which owns only JNI-symbol-bound
 * native methods + library loading): this class holds the off-heap buffer
 * pooling, adaptive retention, virtual-thread fallback, and overflow-retry
 * policy.  It calls {@link VesperaBridge#dispatchDirect} /
 * {@link VesperaBridge#dispatchBytes} for the actual native dispatch and
 * {@link VesperaWireCodec} for wire encoding.
 *
 * <p><strong>Virtual thread (Project Loom) limitation:</strong> the pool
 * is backed by {@link ThreadLocal}, which binds to the <em>virtual</em>
 * thread (not the carrier) in Java 21+.  {@link #currentThreadIsVirtual()}
 * detects this and routes virtual threads to the GC-managed heap path
 * ({@link ParkingDispatch#park}, which parks instead of pinning the carrier)
 * so off-heap memory does not accumulate per vthread.
 */
final class VesperaDirectBufferPool {

    private VesperaDirectBufferPool() {}

    /** Initial per-thread direct buffer capacity (64 KiB). */
    private static final int DIRECT_INITIAL_CAPACITY = 64 * 1024;

    /**
     * Maximum per-thread direct buffer capacity (default 4 MiB,
     * overridable via the {@code vespera.direct.maxBufferBytes} system
     * property, clamped to 64 KiB–256 MiB). Payloads beyond the cap use the
     * configured {@code vespera.direct.oversize-policy}: the default
     * {@code heap-fallback} dispatches through the heap path ({@link VesperaBridge#dispatchBytes(byte[])}
     * on a platform thread; fully heap-buffered, not streaming), while {@code throw} rejects before
     * native dispatch.
     */
    private static final int DIRECT_MAX_HARD_CAPACITY = 256 * 1024 * 1024;
    private static final int DIRECT_MAX_CAPACITY = directMaxCapacity();

    private static int directMaxCapacity() {
        return directKnob("vespera.direct.maxBufferBytes", 4 * 1024 * 1024,
                DIRECT_INITIAL_CAPACITY, DIRECT_MAX_HARD_CAPACITY);
    }

    /**
     * A direct-pool size knob, read like every other numeric property of the
     * bridge ({@link VesperaNativeConfig#longProperty}: a leading zero is
     * decimal, a malformed value logs a WARNING and keeps the fallback), then
     * clamped to {@code [min, max]}.
     */
    static int directKnob(String property, int fallback, int min, int max) {
        long configured = VesperaNativeConfig.longProperty(property, fallback);
        return (int) Math.max(min, Math.min(max, configured));
    }

    /**
     * Per-thread <strong>hard retention cap</strong> for the pooled
     * direct buffers (system property
     * {@code vespera.direct.maxRetainedBytes}, default 2 MiB; clamped
     * to [{@link #DIRECT_INITIAL_CAPACITY}, {@link #DIRECT_MAX_CAPACITY}]).
     *
     * <p>A buffer that a large dispatch grew beyond this cap is shrunk
     * back to {@link #DIRECT_INITIAL_CAPACITY} <strong>adaptively</strong>
     * — only after {@link #DIRECT_SHRINK_IDLE_DISPATCHES} consecutive
     * dispatches stayed under the cap (so a repeatedly-large idempotent
     * endpoint keeps its buffer instead of shrink/overflow/re-run on
     * every call), yet a thread that stops handling large responses
     * still releases the off-heap memory.  Transient growth up to
     * {@link #DIRECT_MAX_CAPACITY} for an individual request is always
     * allowed — only steady-state retention is capped.
     */
    private static final int DIRECT_RETAIN_CAPACITY = directKnob(
            "vespera.direct.maxRetainedBytes", 2 * 1024 * 1024,
            DIRECT_INITIAL_CAPACITY, DIRECT_MAX_CAPACITY);

    /**
     * Index 0 = request buffer, index 1 = response buffer.
     *
     * <p>Held strongly per platform thread so baseline direct buffers stay
     * resident on the hot DIRECT path. Oversized buffers are shrunk
     * deterministically by {@link #recordDirectPoolUse(ByteBuffer[], int, int)}
     * after an idle streak instead of relying on heap-pressure-driven soft
     * reference clearing to manage off-heap memory.
     */
    private static final ThreadLocal<ThreadBuffers> THREAD_BUFFERS =
            ThreadLocal.withInitial(ThreadBuffers::new);

    /**
     * Everything this class keeps per thread, behind one {@link ThreadLocal}
     * lookup: the pooled direct buffers and the response-body copy scratch,
     * with their idle streaks as plain {@code int}s (no boxed
     * {@code Integer} get/set per request).
     */
    private static final class ThreadBuffers {
        /** Index 0 = request buffer, index 1 = response buffer; {@code null} until first use. */
        ByteBuffer[] pool;
        int underRetainStreak;
        /** {@code null} until first use ({@link #DIRECT_BODY_SCRATCH_INITIAL} bytes). */
        byte[] bodyScratch;
        int smallWriteStreak;

        byte[] bodyScratch() {
            byte[] scratch = bodyScratch;
            if (scratch == null) {
                scratch = bodyScratch = new byte[DIRECT_BODY_SCRATCH_INITIAL];
            }
            return scratch;
        }
    }

    private static final int DIRECT_SHRINK_IDLE_DISPATCHES = 8;

    private enum OversizePolicy { HEAP_FALLBACK, THROW }

    /**
     * Startup check for {@code vespera.direct.oversize-policy}: fails with the
     * same {@link IllegalArgumentException} the oversized dispatch would raise,
     * but when the proxy is created instead of on the first request that
     * needs the heap fallback.
     */
    static void validateOversizePolicy() {
        oversizePolicy();
    }

    @FunctionalInterface
    interface DirectDispatcher {
        int dispatch(ByteBuffer in, int inLen, ByteBuffer out);
    }

    @FunctionalInterface
    interface HeapDispatcher {
        byte[] dispatch(byte[] wireRequest);
    }

    /**
     * The buffered fallback for a request that cannot use the pool: on a
     * virtual thread it parks ({@link ParkingDispatch#park}) instead of
     * pinning the carrier inside {@code dispatchBytes}.
     */
    static HeapDispatcher heapDispatcher(boolean currentThreadIsVirtual) {
        return currentThreadIsVirtual ? ParkingDispatch::park : VesperaBridge::dispatchBytes;
    }

    private static OversizePolicy oversizePolicy() {
        String configured = System.getProperty("vespera.direct.oversize-policy", "heap-fallback");
        if ("throw".equalsIgnoreCase(configured)) {
            return OversizePolicy.THROW;
        }
        if ("heap-fallback".equalsIgnoreCase(configured)) {
            return OversizePolicy.HEAP_FALLBACK;
        }
        throw new IllegalArgumentException(
                "Unrecognized vespera.direct.oversize-policy '" + configured
                        + "'. Valid values: 'heap-fallback', 'throw'.");
    }

    private static void rejectPooledFallback(String reason, int required) {
        throw new PooledFallbackRejectedException(required, reason
                + " cannot use pooled DIRECT under vespera.direct.oversize-policy=throw");
    }

    /**
     * {@code vespera.direct.oversize-policy=throw} refused the heap fallback
     * (a virtual thread, or a request larger than the pool cap) <em>before
     * anything was dispatched</em>: no handler ran, and
     * {@link #requiredSize()} is the <em>request</em> size, not a response
     * size.  A {@link BufferTooSmallException} for callers that already
     * catch that; the proxy streams such a request instead of treating it
     * as a response overflow.
     */
    static final class PooledFallbackRejectedException extends BufferTooSmallException {
        private static final long serialVersionUID = 1L;

        PooledFallbackRejectedException(int requestSize, String message) {
            super(requestSize, message);
        }

        @Override
        public boolean dispatched() {
            return false;
        }
    }

    /**
     * Handle to {@code Thread.isVirtual()} (final API since Java 21),
     * resolved reflectively so this library still compiles and runs on
     * the Java 17 baseline.  {@code null} on pre-21 runtimes, where no
     * thread is ever virtual.
     */
    private static final java.lang.invoke.MethodHandle IS_VIRTUAL = resolveIsVirtual();

    private static java.lang.invoke.MethodHandle resolveIsVirtual() {
        return resolveThreadBooleanMethod("isVirtual");
    }

    static java.lang.invoke.MethodHandle resolveThreadBooleanMethod(String methodName) {
        try {
            return java.lang.invoke.MethodHandles.lookup()
                    .findVirtual(Thread.class, methodName,
                            java.lang.invoke.MethodType.methodType(boolean.class));
        } catch (ReflectiveOperationException pre21Runtime) {
            return null;
        }
    }

    /**
     * Whether the calling thread is a virtual thread (Java 21+); always
     * {@code false} on the Java 17 baseline runtime.
     *
     * <p>The pooled direct-buffer fast path is backed by
     * {@link ThreadLocal}, which binds to the <em>virtual</em> thread
     * (not its carrier) in Java 21+ — so on a virtual-thread-per-request
     * server every dispatch would allocate a fresh direct buffer and
     * accumulate off-heap memory until GC.  {@link #dispatchDirectPooled}
     * detects this and routes virtual threads to the GC-managed heap path
     * ({@link ParkingDispatch#park}) instead.
     */
    static boolean currentThreadIsVirtual() {
        return invokeThreadBooleanMethod(IS_VIRTUAL, Thread.currentThread());
    }

    static boolean invokeThreadBooleanMethod(
            java.lang.invoke.MethodHandle method, Thread thread) {
        if (method == null) {
            return false;
        }
        try {
            return (boolean) method.invokeExact(thread);
        } catch (RuntimeException | Error fatalMustPropagate) {
            // JVM Errors (OutOfMemoryError, StackOverflowError, …) and runtime
            // exceptions are never the reflective-fallback case — let them
            // propagate instead of silently reporting "not virtual".
            throw fatalMustPropagate;
        } catch (Throwable checkedFailure) {
            // Only a checked Throwable reaches here (Errors and runtime
            // exceptions were rethrown above). MethodHandle.invokeExact is
            // declared `throws Throwable`, but the real Thread.isVirtual handle
            // never throws one; this is the seam's policy for a checked failure:
            // treat the thread as not virtual (pooled path). A resolution
            // failure is not handled here: resolveThreadBooleanMethod yields a
            // null handle, which the null check above answers with false.
            return false;
        }
    }

    static String pooledFallbackReason(boolean currentThreadIsVirtual) {
        return currentThreadIsVirtual ? "virtual thread" : "oversized request";
    }

    static void requireExpectedWrite(int written, int expected) {
        if (written != expected) {
            throw new IllegalStateException(
                    "assembleInto wrote " + written + ", expected " + expected);
        }
    }

    static ByteBuffer dispatchHeap(byte[] wireRequest, HeapDispatcher dispatcher) {
        return ByteBuffer.wrap(dispatcher.dispatch(wireRequest)).asReadOnlyBuffer();
    }

    /**
     * Resolve the calling thread's pooled direct buffers, (re)allocating
     * a baseline pair when none exists for this thread.
     */
    private static ByteBuffer[] directPool() {
        return directBuffers().pool;
    }

    /** This thread's buffers, with the pooled pair (re)allocated when absent. */
    private static ThreadBuffers directBuffers() {
        ThreadBuffers buffers = THREAD_BUFFERS.get();
        if (buffers.pool == null) {
            buffers.pool = new ByteBuffer[] {
                    ByteBuffer.allocateDirect(DIRECT_INITIAL_CAPACITY),
                    ByteBuffer.allocateDirect(DIRECT_INITIAL_CAPACITY)};
            buffers.underRetainStreak = 0;
        }
        return buffers;
    }

    private static void recordDirectPoolUse(ByteBuffer[] pool, int requestLen, int responseLen) {
        recordDirectPoolUse(THREAD_BUFFERS.get(), pool, requestLen, responseLen);
    }

    private static void recordDirectPoolUse(
            ThreadBuffers buffers, ByteBuffer[] pool, int requestLen, int responseLen) {
        if (requestLen > DIRECT_RETAIN_CAPACITY || responseLen > DIRECT_RETAIN_CAPACITY) {
            buffers.underRetainStreak = 0;
            return;
        }
        int streak = buffers.underRetainStreak + 1;
        if (streak < DIRECT_SHRINK_IDLE_DISPATCHES) {
            buffers.underRetainStreak = streak;
            return;
        }
        boolean requestGrown = pool[0].capacity() > DIRECT_RETAIN_CAPACITY;
        boolean responseGrown = pool[1].capacity() > DIRECT_RETAIN_CAPACITY;
        if (requestGrown) {
            pool[0] = ByteBuffer.allocateDirect(DIRECT_INITIAL_CAPACITY);
        }
        if (responseGrown) {
            pool[1] = ByteBuffer.allocateDirect(DIRECT_INITIAL_CAPACITY);
        }
        buffers.underRetainStreak = 0;
    }

    static void clearCurrentThreadBuffers() {
        THREAD_BUFFERS.remove();
    }

    // ── DIRECT response-body copy scratch ─────────────────────────────────
    // Per-thread heap scratch for copying a direct-buffer response body into
    // the servlet OutputStream (Channels.newChannel would allocate its own
    // temporary heap buffer per write). Lives here — not in the Spring-typed
    // WireResponseWriter — so clearCurrentThreadBuffers() stays loadable
    // without Spring on the classpath.

    private static final int DIRECT_BODY_SCRATCH_INITIAL = 16 * 1024;
    private static final int DIRECT_BODY_COPY_CHUNK = 1024 * 1024;
    private static final int DIRECT_BODY_SCRATCH_RETAIN_CAPACITY = 256 * 1024;
    private static final int DIRECT_BODY_SCRATCH_SHRINK_IDLE_WRITES = 8;

    static void writeDirectBody(ByteBuffer body, OutputStream out) throws IOException {
        int initialRemaining = body.remaining();
        // One ThreadLocal lookup for the scratch and its idle streak.
        ThreadBuffers buffers = THREAD_BUFFERS.get();
        try {
            byte[] scratch = directBodyScratch(buffers, Math.min(initialRemaining, DIRECT_BODY_COPY_CHUNK));
            while (body.hasRemaining()) {
                int n = Math.min(body.remaining(), scratch.length);
                body.get(scratch, 0, n);
                out.write(scratch, 0, n);
            }
        } finally {
            shrinkDirectBodyScratchIfIdle(buffers, initialRemaining);
        }
    }

    private static byte[] directBodyScratch(ThreadBuffers buffers, int required) {
        byte[] scratch = buffers.bodyScratch();
        if (scratch.length < required) {
            scratch = new byte[Math.min(DIRECT_BODY_COPY_CHUNK, required)];
            buffers.bodyScratch = scratch;
        }
        return scratch;
    }

    private static void shrinkDirectBodyScratchIfIdle(ThreadBuffers buffers, int remainingAfterWrite) {
        byte[] scratch = buffers.bodyScratch();
        if (scratch.length <= DIRECT_BODY_SCRATCH_RETAIN_CAPACITY
                || remainingAfterWrite > DIRECT_BODY_SCRATCH_RETAIN_CAPACITY) {
            // Nothing to shrink, or a large write: the idle run (re)starts at 0.
            buffers.smallWriteStreak = 0;
            return;
        }
        int streak = buffers.smallWriteStreak + 1;
        if (streak >= DIRECT_BODY_SCRATCH_SHRINK_IDLE_WRITES) {
            buffers.bodyScratch = new byte[DIRECT_BODY_SCRATCH_INITIAL];
            buffers.smallWriteStreak = 0;
        } else {
            buffers.smallWriteStreak = streak;
        }
    }

    static int directBodyScratchCapacityForTest() {
        return THREAD_BUFFERS.get().bodyScratch().length;
    }

    static boolean directPoolPresentForTest() {
        return THREAD_BUFFERS.get().pool != null;
    }

    static ByteBuffer[] directPoolForTest() {
        return directPool();
    }

    static void recordDirectPoolUseForTest(ByteBuffer[] pool, int requestLen, int responseLen) {
        recordDirectPoolUse(pool, requestLen, responseLen);
    }

    /** Smallest power-of-two-ish growth ≥ {@code needed}, capped. */
    private static int grownCapacity(int needed) {
        int cap = DIRECT_INITIAL_CAPACITY;
        while (cap < needed) {
            cap = Math.min(cap * 2, DIRECT_MAX_CAPACITY);
            if (cap == DIRECT_MAX_CAPACITY) break;
        }
        return Math.max(cap, needed);
    }

    /**
     * Pooled convenience around {@link VesperaBridge#dispatchDirect(ByteBuffer,
     * int, ByteBuffer)} using per-thread reusable direct buffers (64 KiB
     * initial, doubling up to {@code vespera.direct.maxBufferBytes},
     * default 4 MiB).  See {@link VesperaBridge#dispatchDirectPooled(byte[],
     * boolean)} for the full contract.
     */
    static ByteBuffer dispatchDirectPooled(byte[] wireRequest, boolean retryOnOverflow) {
        return dispatchDirectPooled(wireRequest, retryOnOverflow, currentThreadIsVirtual());
    }

    static ByteBuffer dispatchDirectPooled(
            byte[] wireRequest, boolean retryOnOverflow, boolean currentThreadIsVirtual) {
        return dispatchDirectPooled(
                wireRequest, retryOnOverflow, currentThreadIsVirtual, heapDispatcher(currentThreadIsVirtual));
    }

    static ByteBuffer dispatchDirectPooled(
            byte[] wireRequest,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher) {
        Objects.requireNonNull(wireRequest, "wireRequest");
        if (currentThreadIsVirtual || wireRequest.length > DIRECT_MAX_CAPACITY) {
            if (oversizePolicy() == OversizePolicy.THROW) {
                rejectPooledFallback(
                        pooledFallbackReason(currentThreadIsVirtual),
                        wireRequest.length);
            }
            // Explicit heap-fallback: virtual threads avoid per-vthread
            // off-heap ThreadLocal retention, and oversized requests cannot fit
            // the direct pool. This fully buffers through the heap dispatcher
            // (ParkingDispatch.park on a virtual thread, else dispatchBytes); it
            // is not a streaming fallback.
            return dispatchHeap(wireRequest, heapDispatcher);
        }
        ThreadBuffers buffers = directBuffers();
        ByteBuffer[] pool = buffers.pool;
        if (pool[0].capacity() < wireRequest.length) {
            pool[0] = ByteBuffer.allocateDirect(grownCapacity(wireRequest.length));
        }
        ByteBuffer in = pool[0];
        in.clear();
        in.put(wireRequest);

        return dispatchViaPool(buffers, pool, wireRequest.length, retryOnOverflow, false);
    }

    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            Map<String, String> headers,
            byte[] body,
            boolean retryOnOverflow) {
        return dispatchDirectPooled(
                appName, method, path, query, headers, body, retryOnOverflow,
                VesperaDirectBufferPool::currentThreadIsVirtual,
                wire -> ParkingDispatch.dispatchBytes(wire, currentThreadIsVirtual()));
    }

    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            Map<String, String> headers,
            byte[] body,
            boolean retryOnOverflow,
            java.util.function.BooleanSupplier virtualThreadSupplier,
            HeapDispatcher heapDispatcher) {
        byte[] bodyBytes = body != null ? body : VesperaWireCodec.EMPTY_BODY;
        ExposedByteArrayOutputStream hdr =
                VesperaWireCodec.fillHeaderJson(appName, method, path, query, headers);
        try {
            int headerLen = hdr.size();
            int total = VesperaWireCodec.wireTotalLength(headerLen, bodyBytes.length);
            if (virtualThreadSupplier.getAsBoolean() || total > DIRECT_MAX_CAPACITY) {
                if (oversizePolicy() == OversizePolicy.THROW) {
                    rejectPooledFallback(
                            pooledFallbackReason(virtualThreadSupplier.getAsBoolean()),
                            total);
                }
                // Explicit heap-fallback: fully buffers through the heap dispatcher
                // (see above), not streaming. The reusable header buffer is consumed
                // here, before any other fillHeaderJson call.
                byte[] wire = VesperaWireCodec.assembleWire(hdr.backingArray(), headerLen, bodyBytes);
                return dispatchHeap(wire, heapDispatcher);
            }
            ThreadBuffers buffers = directBuffers();
            ByteBuffer[] pool = buffers.pool;
            if (pool[0].capacity() < total) {
                pool[0] = ByteBuffer.allocateDirect(grownCapacity(total));
            }
            // Consume the reusable header buffer into the pooled direct buffer.
            int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
            requireExpectedWrite(written, total);
            return dispatchViaPool(buffers, pool, total, retryOnOverflow, false);
        } finally {
            VesperaWireCodec.shrinkHeaderBufferIfOversized(hdr);
        }
    }

    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow) {
        return dispatchDirectPooled(
                appName, method, path, query, headers, body,
                retryOnOverflow, currentThreadIsVirtual());
    }

    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual) {
        return dispatchDirectPooled(
                appName, method, path, query, headers, body,
                retryOnOverflow, currentThreadIsVirtual, heapDispatcher(currentThreadIsVirtual));
    }

    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher) {
        return dispatchDirectPooled(
                appName, method, path, query, headers, body,
                retryOnOverflow, currentThreadIsVirtual, heapDispatcher, false);
    }

    /**
     * {@code keepStash}: an overflow whose response the Rust side kept (an
     * event stream, or larger than the pool cap) surfaces as a
     * {@link StashedOverflowException} the caller must stream or discard —
     * the proxy streams it without re-running the handler.  When
     * {@code false} it is discarded and a plain
     * {@link BufferTooSmallException} is thrown.
     */
    static ByteBuffer dispatchDirectPooled(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher,
            boolean keepStash) {
        byte[] bodyBytes = body != null ? body : VesperaWireCodec.EMPTY_BODY;
        ExposedByteArrayOutputStream hdr =
                VesperaWireCodec.fillHeaderJson(appName, method, path, query, headers);
        try {
            int headerLen = hdr.size();
            int total = VesperaWireCodec.wireTotalLength(headerLen, bodyBytes.length);
            if (currentThreadIsVirtual || total > DIRECT_MAX_CAPACITY) {
                if (oversizePolicy() == OversizePolicy.THROW) {
                    rejectPooledFallback(
                            pooledFallbackReason(currentThreadIsVirtual),
                            total);
                }
                byte[] wire = VesperaWireCodec.assembleWire(hdr.backingArray(), headerLen, bodyBytes);
                return dispatchHeap(wire, heapDispatcher);
            }
            ThreadBuffers buffers = directBuffers();
            ByteBuffer[] pool = buffers.pool;
            if (pool[0].capacity() < total) {
                pool[0] = ByteBuffer.allocateDirect(grownCapacity(total));
            }
            int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
            requireExpectedWrite(written, total);
            return dispatchViaPool(buffers, pool, total, retryOnOverflow, keepStash);
        } finally {
            VesperaWireCodec.shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /**
     * Bench seam ({@code bench/ProxyPathBench.java}): the proxy's pooled
     * {@link HeaderSource} dispatch with {@code dispatcher} standing in for the
     * native call (no overflow stash).
     */
    static ByteBuffer dispatchDirectPooledForBench(
            String appName, String method, String path, String query,
            HeaderSource headers, byte[] body, boolean retryOnOverflow, DirectDispatcher dispatcher) {
        byte[] bodyBytes = body != null ? body : VesperaWireCodec.EMPTY_BODY;
        ExposedByteArrayOutputStream hdr =
                VesperaWireCodec.fillHeaderJson(appName, method, path, query, headers);
        try {
            int headerLen = hdr.size();
            int total = VesperaWireCodec.wireTotalLength(headerLen, bodyBytes.length);
            ThreadBuffers buffers = directBuffers();
            ByteBuffer[] pool = buffers.pool;
            if (pool[0].capacity() < total) {
                pool[0] = ByteBuffer.allocateDirect(grownCapacity(total));
            }
            int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
            requireExpectedWrite(written, total);
            return dispatchViaPool(buffers, pool, total, retryOnOverflow, dispatcher, null, false);
        } finally {
            VesperaWireCodec.shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /** Bench seam: bytes this thread's pooled buffers and scratches keep. */
    static long retainedBytesForBench() {
        ThreadBuffers buffers = THREAD_BUFFERS.get();
        long total = VesperaWireCodec.currentHeaderBufferCapacityForTest()
                + WireHeaderStringSupport.directStringScratch(0).length;
        if (buffers.pool != null) {
            total += buffers.pool[0].capacity() + buffers.pool[1].capacity();
        }
        if (buffers.bodyScratch != null) {
            total += buffers.bodyScratch.length;
        }
        return total;
    }

    /**
     * Dispatch the request already prepared in the pooled in-buffer
     * ({@code pool[0][0..reqLen]}) through the resumable native and apply
     * the response-overflow policy (see
     * {@link #dispatchViaPool(ByteBuffer[], int, boolean, DirectDispatcher, DirectStash.Ops, boolean)}).
     */
    private static ByteBuffer dispatchViaPool(ThreadBuffers buffers,
            ByteBuffer[] pool, int reqLen, boolean retryOnOverflow, boolean keepStash) {
        return dispatchViaPool(buffers, pool, reqLen, retryOnOverflow,
                DirectStash::dispatchResumable, DirectStash.NATIVE, keepStash);
    }

    /** Legacy (stash-less) seam: every overflow is handled by re-dispatching. */
    static ByteBuffer dispatchViaPool(
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher) {
        return dispatchViaPool(pool, reqLen, retryOnOverflow, dispatcher, null, false);
    }

    /**
     * Overflow policy.  When the dispatcher left a stash handle in
     * {@code pool[1]} (resumable native, {@code stash != null}), the finished
     * response is fetched into a grown buffer <strong>without re-running the
     * handler</strong> — for every method, regardless of
     * {@code retryOnOverflow}.  An event stream, or a response beyond the
     * pool cap, raises {@link StashedOverflowException} ({@code keepStash})
     * or is discarded into a plain {@link BufferTooSmallException}.  Without
     * a handle the legacy policy applies: re-dispatch only when
     * {@code retryOnOverflow}.
     */
    static ByteBuffer dispatchViaPool(
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        return dispatchViaPool(THREAD_BUFFERS.get(), pool, reqLen, retryOnOverflow, dispatcher, stash, keepStash);
    }

    /** {@code buffers}: this thread's state, already looked up by the caller (its idle streak). */
    private static ByteBuffer dispatchViaPool(
            ThreadBuffers buffers,
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        boolean recorded = false;
        try {
            int n = dispatcher.dispatch(pool[0], reqLen, pool[1]);
            if (n == Integer.MIN_VALUE) {
                throw responseExceedsTwoGiBException();
            }
            long token = n < 0 && stash != null ? DirectStash.token(pool[1]) : 0L;
            if (token != 0L) {
                n = fetchStashed(pool, -n, token, DirectStash.flags(pool[1]), stash, keepStash);
            } else if (n < 0) {
                n = redispatch(pool, reqLen, -n, retryOnOverflow, dispatcher, stash);
            }
            ByteBuffer view = pool[1].asReadOnlyBuffer();
            view.position(0).limit(n);
            recordDirectPoolUse(buffers, pool, reqLen, n);
            recorded = true;
            return view;
        } finally {
            if (!recorded) {
                recordDirectPoolUse(buffers, pool, reqLen, 0);
            }
        }
    }

    /** Copy a stashed overflow into a grown {@code pool[1]}; returns its length. */
    private static int fetchStashed(
            ByteBuffer[] pool, int required, long token, int flags,
            DirectStash.Ops stash, boolean keepStash) {
        boolean eventStream = (flags & DirectStash.FLAG_STREAM) != 0;
        try {
            while (!eventStream && required <= DIRECT_MAX_CAPACITY) {
                if (pool[1].capacity() < required) {
                    pool[1] = ByteBuffer.allocateDirect(grownCapacity(required));
                }
                int n = stash.fetch(token, pool[1]);
                if (n >= 0) {
                    return n;
                }
                if (n == Integer.MIN_VALUE) {
                    throw new IllegalStateException(
                            "vespera DIRECT overflow stash entry expired before it was fetched");
                }
                // An inexact (lower-bound) size can stay short of the real
                // length; at the cap there is no bigger buffer to try.
                required = pool[1].capacity() == DIRECT_MAX_CAPACITY
                        ? Math.max(-n, DIRECT_MAX_CAPACITY + 1)
                        : Math.max(-n, pool[1].capacity() + 1);
            }
        } catch (Throwable failure) {
            // allocateDirect OOM (direct memory exhausted), a failing fetch...:
            // nobody will fetch this entry any more, so free the finished
            // response natively now instead of holding it until its TTL.
            try {
                stash.discard(token);
            } catch (Throwable discardFailure) {
                failure.addSuppressed(discardFailure);
            }
            throw failure;
        }
        StashedOverflowException stashed =
                new StashedOverflowException(required, token, eventStream, stash);
        if (keepStash) {
            throw stashed;
        }
        stashed.discard();
        throw new BufferTooSmallException(required);
    }

    /** Legacy overflow: re-run the dispatch into a grown buffer when permitted. */
    private static int redispatch(
            ByteBuffer[] pool, int reqLen, int required, boolean retryOnOverflow,
            DirectDispatcher dispatcher, DirectStash.Ops stash) {
        if (!retryOnOverflow) {
            throw new BufferTooSmallException(required);
        }
        if (required > DIRECT_MAX_CAPACITY) {
            // Response exceeds the pooled direct buffer's hard cap. Do NOT
            // heap-buffer the whole response via dispatchBytes — that
            // defeats streaming and risks an OOM spike on large downloads.
            // Surface the overflow so the caller re-routes this request
            // through response streaming.
            throw new BufferTooSmallException(required);
        }
        pool[1] = ByteBuffer.allocateDirect(grownCapacity(required));
        int n = dispatcher.dispatch(pool[0], reqLen, pool[1]);
        if (n == Integer.MIN_VALUE) {
            throw responseExceedsTwoGiBException();
        }
        if (n < 0) {
            // A second overflow is legitimate: the retry re-ran the
            // handler, and a non-deterministic handler may produce a
            // larger response this time.  Surface the new exact size
            // instead of retrying unboundedly. A stash handle the retry left
            // is released now, as fetchStashed does, not held until its TTL.
            if (stash != null && DirectStash.token(pool[1]) != 0L) {
                stash.discard(DirectStash.token(pool[1]));
            }
            throw new BufferTooSmallException(-n);
        }
        return n;
    }

    static IllegalStateException responseExceedsTwoGiBException() {
        return new IllegalStateException(
                "dispatchDirect response exceeds 2 GiB and cannot be represented; use streaming dispatch");
    }
}
