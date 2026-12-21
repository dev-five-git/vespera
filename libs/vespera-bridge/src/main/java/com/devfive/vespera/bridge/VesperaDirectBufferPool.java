package com.devfive.vespera.bridge;

import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.Map;
import java.util.Objects;

import com.devfive.vespera.bridge.VesperaBridge.BufferTooSmallException;
import com.devfive.vespera.bridge.VesperaBridge.HeaderSource;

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

    /**
     * Lower clamp of the {@code vespera.direct.*} size knobs (64 KiB, the
     * pre-0.7 initial buffer size): the knobs keep their meaning.
     */
    private static final int DIRECT_KNOB_MIN = 64 * 1024;

    /**
     * Starting (and smallest kept) per-thread request buffer: 8 KiB. The
     * request size is known before dispatch, so growing it is free (no
     * re-run, no stash fetch).
     */
    static final int DIRECT_REQUEST_FLOOR = 8 * 1024;

    /**
     * Starting (and smallest kept) per-thread response buffer: 16 KiB, which
     * holds a typical JSON API response with its wire header. A larger
     * response is kept natively (the overflow stash) and fetched into a grown
     * buffer — the handler still runs once.
     */
    static final int DIRECT_RESPONSE_FLOOR = 16 * 1024;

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
                DIRECT_KNOB_MIN, DIRECT_MAX_HARD_CAPACITY);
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
     * to [64 KiB, {@link #DIRECT_MAX_CAPACITY}]).
     *
     * <p>A buffer grown beyond this cap shrinks, to at most the cap, once a
     * whole quiet period ({@link BridgeThreadState.Decay}: at least 30 s and
     * {@link BridgeThreadState#DECAY_DISPATCHES} dispatches) stayed under the
     * cap. Independently, ANY grown buffer shrinks after a quiet period whose
     * dispatches each used at most a quarter of it, never below its floor
     * ({@link #DIRECT_REQUEST_FLOOR} / {@link #DIRECT_RESPONSE_FLOOR}). A
     * thread that serves a large response now and then therefore keeps its
     * buffer (a replaced direct buffer is freed only by GC, so replacing it
     * per large response would pile up dead off-heap memory), while a thread
     * that stopped serving large responses releases the memory. Transient
     * growth up to {@link #DIRECT_MAX_CAPACITY} for an individual request is
     * always allowed — only steady-state retention is capped.
     */
    private static final int DIRECT_RETAIN_CAPACITY = directKnob(
            "vespera.direct.maxRetainedBytes", 2 * 1024 * 1024,
            DIRECT_KNOB_MIN, DIRECT_MAX_CAPACITY);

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

        /**
         * {@link #dispatch(ByteBuffer, int, ByteBuffer)} over {@code state}'s
         * pooled buffers: the native implementation ({@link DirectStash#RESUMABLE})
         * passes their cached native addresses instead of the buffers.
         */
        default int dispatch(BridgeThreadState state, ByteBuffer in, int inLen, ByteBuffer out) {
            return dispatch(in, inLen, out);
        }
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
     * {@link #dispatchHeap} for the proxy: the response array wrapped as is
     * (writable, {@code hasArray()}), so its body is written from the array
     * instead of being copied out of a read-only view.
     */
    private static ByteBuffer dispatchHeapForProxy(byte[] wireRequest, HeapDispatcher dispatcher) {
        return ByteBuffer.wrap(dispatcher.dispatch(wireRequest));
    }

    /**
     * Resolve the calling thread's pooled direct buffers, (re)allocating
     * a baseline pair when none exists for this thread.
     */
    private static ByteBuffer[] directPool() {
        return directPool(BridgeThreadState.current());
    }

    /** {@code state}'s pooled pair, allocated at the floors when absent. */
    private static ByteBuffer[] directPool(BridgeThreadState state) {
        // Before the first read of the pool's entries (BridgeThreadState.gate).
        state.lease();
        ByteBuffer[] pool = state.pool;
        if (pool == null) {
            ByteBuffer request = state.directAllocator.apply(DIRECT_REQUEST_FLOOR);
            ByteBuffer response = state.directAllocator.apply(DIRECT_RESPONSE_FLOOR);
            state.requestFloorSpare = request;
            state.responseFloorSpare = response;
            pool = state.pool = new ByteBuffer[] {request, response};
        }
        return pool;
    }

    /**
     * Shrink bookkeeping after one dispatch through {@code pool} (see
     * {@link BridgeThreadState}): each buffer decays on its own quiet period.
     */
    private static void recordDirectPoolUse(
            BridgeThreadState state, ByteBuffer[] pool, int requestLen, int responseLen) {
        int requestCap = pool[0].capacity();
        int requestTarget = state.requestDecay.observe(
                requestCap, requestLen, DIRECT_REQUEST_FLOOR, DIRECT_RETAIN_CAPACITY, state.clock);
        if (requestTarget != requestCap) {
            pool[0] = shrunk(state, pool[0], requestTarget, state.requestFloorSpare);
        }
        int responseCap = pool[1].capacity();
        int responseTarget = state.responseDecay.observe(
                responseCap, responseLen, DIRECT_RESPONSE_FLOOR, DIRECT_RETAIN_CAPACITY, state.clock);
        if (responseTarget != responseCap) {
            pool[1] = shrunk(state, pool[1], responseTarget, state.responseFloorSpare);
        }
    }

    /**
     * The buffer replacing {@code current} after a decay to {@code target}
     * bytes: this thread's floor spare when it has that size (no allocation),
     * else a new one. Shrinking is optional, so when direct memory is
     * exhausted {@code current} is simply kept.
     */
    private static ByteBuffer shrunk(
            BridgeThreadState state, ByteBuffer current, int target, ByteBuffer floorSpare) {
        ByteBuffer smaller;
        if (floorSpare != null && floorSpare != current && floorSpare.capacity() == target) {
            smaller = floorSpare;
        } else {
            try {
                smaller = state.directAllocator.apply(target);
            } catch (OutOfMemoryError directMemoryExhausted) {
                return current;
            }
        }
        state.forgetAddress(current);
        return smaller;
    }

    /** Replace the pooled request buffer by one that holds {@code needed} bytes. */
    private static void growRequest(BridgeThreadState state, ByteBuffer[] pool, int needed) {
        ByteBuffer grown = state.directAllocator.apply(grownCapacity(DIRECT_REQUEST_FLOOR, needed));
        state.forgetAddress(pool[0]);
        pool[0] = grown;
    }

    /** Replace the pooled response buffer by one that holds {@code needed} bytes. */
    private static void growResponse(BridgeThreadState state, ByteBuffer[] pool, int needed) {
        ByteBuffer grown = state.directAllocator.apply(grownCapacity(DIRECT_RESPONSE_FLOOR, needed));
        state.forgetAddress(pool[1]);
        pool[1] = grown;
    }

    static void clearCurrentThreadBuffers() {
        BridgeThreadState.clear();
    }

    // ── DIRECT response-body copy scratch ─────────────────────────────────
    // Per-thread heap scratch for copying a direct-buffer response body into
    // the servlet OutputStream (Channels.newChannel would allocate its own
    // temporary heap buffer per write). Lives here — not in the Spring-typed
    // WireResponseWriter — so clearCurrentThreadBuffers() stays loadable
    // without Spring on the classpath.

    /**
     * The body scratch: a fixed 16 KiB, filled and written in a loop. It never
     * grows to the body, so a large response neither allocates a body-sized
     * array nor leaves one behind.
     */
    static final int DIRECT_BODY_SCRATCH = 16 * 1024;

    /** {@link #writeDirectBody(ByteBuffer, OutputStream, BridgeThreadState)} for a caller without the state. */
    static void writeDirectBody(ByteBuffer body, OutputStream out) throws IOException {
        writeDirectBody(body, out,
                body.hasArray() || currentThreadIsVirtual() ? null : BridgeThreadState.current());
    }

    /**
     * Write {@code body}'s remaining bytes to {@code out}. {@code state}: this
     * thread's, or {@code null} (a virtual thread, which never gets one: the
     * copy then uses a scratch of its own).
     */
    static void writeDirectBody(ByteBuffer body, OutputStream out, BridgeThreadState state) throws IOException {
        if (body.hasArray()) {
            // A heap response (the virtual-thread / oversized fallback): no copy.
            out.write(body.array(), body.arrayOffset() + body.position(), body.remaining());
            body.position(body.limit());
            return;
        }
        if (ServletByteBufferWrite.tryWrite(out, body)) {
            // Servlet 6.1: the direct buffer went straight to the container.
            return;
        }
        byte[] scratch;
        if (state == null) {
            scratch = new byte[Math.min(body.remaining(), DIRECT_BODY_SCRATCH)];
        } else {
            scratch = state.bodyScratch;
            if (scratch == null) {
                scratch = state.bodyScratch = new byte[DIRECT_BODY_SCRATCH];
            }
        }
        while (body.hasRemaining()) {
            int n = Math.min(body.remaining(), scratch.length);
            body.get(scratch, 0, n);
            out.write(scratch, 0, n);
        }
    }

    /** This thread's body scratch size, {@code 0} when it has none (tests). */
    static int directBodyScratchCapacityForTest() {
        BridgeThreadState state = BridgeThreadState.peek();
        return state == null || state.bodyScratch == null ? 0 : state.bodyScratch.length;
    }

    static boolean directPoolPresentForTest() {
        BridgeThreadState state = BridgeThreadState.peek();
        return state != null && state.pool != null;
    }

    static ByteBuffer[] directPoolForTest() {
        return directPool();
    }

    static void recordDirectPoolUseForTest(ByteBuffer[] pool, int requestLen, int responseLen) {
        recordDirectPoolUse(BridgeThreadState.current(), pool, requestLen, responseLen);
    }

    /** Smallest power-of-two growth of {@code floor} that holds {@code needed}, capped (or exactly {@code needed}). */
    private static int grownCapacity(int floor, int needed) {
        int cap = floor;
        while (cap < needed) {
            cap = Math.min(cap * 2, DIRECT_MAX_CAPACITY);
            if (cap == DIRECT_MAX_CAPACITY) break;
        }
        return Math.max(cap, needed);
    }

    /**
     * Pooled convenience around {@link VesperaBridge#dispatchDirect(ByteBuffer,
     * int, ByteBuffer)} using per-thread reusable direct buffers (8 KiB
     * request / 16 KiB response initially, doubling up to {@code vespera.direct.maxBufferBytes},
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
        BridgeThreadState state = BridgeThreadState.current();
        ByteBuffer[] pool = directPool(state);
        if (pool[0].capacity() < wireRequest.length) {
            growRequest(state, pool, wireRequest.length);
        }
        ByteBuffer in = pool[0];
        in.clear();
        in.put(wireRequest);

        return dispatchViaPoolRaw(state, pool, wireRequest.length, retryOnOverflow,
                DirectStash.RESUMABLE, DirectStash.NATIVE, false).asReadOnlyBuffer();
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
            int headerLen = hdr.length();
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
            BridgeThreadState state = BridgeThreadState.current();
            ByteBuffer[] pool = directPool(state);
            if (pool[0].capacity() < total) {
                growRequest(state, pool, total);
            }
            // Consume the reusable header buffer into the pooled direct buffer.
            int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
            requireExpectedWrite(written, total);
            return dispatchViaPoolRaw(state, pool, total, retryOnOverflow,
                    DirectStash.RESUMABLE, DirectStash.NATIVE, false).asReadOnlyBuffer();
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
        ByteBuffer response = dispatchProxyPooled(currentThreadIsVirtual ? null : BridgeThreadState.current(),
                appName, method, path, query, headers, body, retryOnOverflow, currentThreadIsVirtual,
                heapDispatcher, DirectStash.RESUMABLE, DirectStash.NATIVE, keepStash);
        return response.isReadOnly() ? response : response.asReadOnlyBuffer();
    }

    /**
     * The proxy's pooled {@link HeaderSource} dispatch: encodes into
     * {@code state}'s buffers ({@code null} on a virtual thread, which takes
     * the heap fallback) and returns the response wire positioned at
     * {@code [0, length)} — on the pooled path the pooled response buffer
     * ITSELF (no read-only view object), valid until this thread's next
     * dispatch; on the heap fallback the response array wrapped as is.
     * Public callers get a read-only view instead.
     */
    static ByteBuffer dispatchProxyPooled(
            BridgeThreadState state,
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        byte[] bodyBytes = body != null ? body : VesperaWireCodec.EMPTY_BODY;
        ExposedByteArrayOutputStream hdr =
                VesperaWireCodec.fillHeaderJson(state, appName, method, path, query, headers);
        try {
            int headerLen = hdr.length();
            int total = VesperaWireCodec.wireTotalLength(headerLen, bodyBytes.length);
            if (currentThreadIsVirtual || state == null || total > DIRECT_MAX_CAPACITY) {
                if (oversizePolicy() == OversizePolicy.THROW) {
                    rejectPooledFallback(
                            pooledFallbackReason(currentThreadIsVirtual),
                            total);
                }
                byte[] wire = VesperaWireCodec.assembleWire(hdr.backingArray(), headerLen, bodyBytes);
                return dispatchHeapForProxy(wire, heapDispatcher);
            }
            ByteBuffer[] pool = directPool(state);
            if (pool[0].capacity() < total) {
                growRequest(state, pool, total);
            }
            int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
            requireExpectedWrite(written, total);
            return dispatchViaPoolRaw(state, pool, total, retryOnOverflow, dispatcher, stash, keepStash);
        } finally {
            VesperaWireCodec.shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /**
     * Bench seam ({@code bench/ProxyPathBench.java}): the proxy's pooled
     * {@link HeaderSource} dispatch with {@code dispatcher} standing in for the
     * native call (no overflow stash).
     */
    static ByteBuffer dispatchDirectPooledForBench(BridgeThreadState state,
            String appName, String method, String path, String query,
            HeaderSource headers, byte[] body, boolean retryOnOverflow, DirectDispatcher dispatcher) {
        return dispatchProxyPooled(state, appName, method, path, query, headers, body, retryOnOverflow,
                false, VesperaBridge::dispatchBytes, dispatcher, null, false);
    }

    /** {@link #dispatchDirectPooledForBench(BridgeThreadState, String, String, String, String, HeaderSource, byte[], boolean, DirectDispatcher)} on this thread's state. */
    static ByteBuffer dispatchDirectPooledForBench(
            String appName, String method, String path, String query,
            HeaderSource headers, byte[] body, boolean retryOnOverflow, DirectDispatcher dispatcher) {
        return dispatchDirectPooledForBench(BridgeThreadState.current(), appName, method, path, query,
                headers, body, retryOnOverflow, dispatcher);
    }

    /** Bench seam: bytes this thread's pooled buffers and scratches keep. */
    static long retainedBytesForBench() {
        BridgeThreadState state = BridgeThreadState.peek();
        if (state == null) {
            return 0;
        }
        long total = 0;
        if (state.header != null) {
            total += state.header.capacity();
        }
        if (state.scratch != null) {
            total += state.scratch.length;
        }
        if (state.pool != null) {
            total += state.pool[0].capacity() + state.pool[1].capacity();
        }
        if (state.bodyScratch != null) {
            total += state.bodyScratch.length;
        }
        if (state.pool != null) {
            // The floor spares, while a grown buffer stands in for them.
            if (state.requestFloorSpare != null && state.requestFloorSpare != state.pool[0]) {
                total += state.requestFloorSpare.capacity();
            }
            if (state.responseFloorSpare != null && state.responseFloorSpare != state.pool[1]) {
                total += state.responseFloorSpare.capacity();
            }
        }
        return total;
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
     * {@code retryOnOverflow}.  Returns a read-only view.
     */
    static ByteBuffer dispatchViaPool(
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        return dispatchViaPoolRaw(BridgeThreadState.current(), pool, reqLen, retryOnOverflow,
                dispatcher, stash, keepStash).asReadOnlyBuffer();
    }

    /**
     * {@link #dispatchViaPool(ByteBuffer[], int, boolean, DirectDispatcher, DirectStash.Ops, boolean)}
     * returning the buffer that holds the response itself, positioned at
     * {@code [0, length)}; {@code state} (this thread's) keeps the decay streaks.
     */
    private static ByteBuffer dispatchViaPoolRaw(
            BridgeThreadState state,
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        // A caller that kept the pool array across dispatches (the seams) did
        // not come through directPool: take the buffers here too (a no-op when
        // this thread already holds them).
        state.lease();
        boolean outermost = !state.dispatching;
        state.dispatching = true;
        boolean recorded = false;
        try {
            // A previous proxy dispatch left this buffer limited to its response.
            pool[1].clear();
            int n = dispatcher.dispatch(state, pool[0], reqLen, pool[1]);
            if (n == Integer.MIN_VALUE) {
                throw responseExceedsTwoGiBException();
            }
            long token = n < 0 && stash != null ? DirectStash.token(pool[1]) : 0L;
            if (token != 0L) {
                n = fetchStashed(state, pool, -n, token, DirectStash.flags(pool[1]), stash, keepStash);
            } else if (n < 0) {
                n = redispatch(state, pool, reqLen, -n, retryOnOverflow, dispatcher, stash);
            }
            // Captured before the decay below may replace pool[1].
            ByteBuffer response = pool[1];
            response.limit(n);
            recordDirectPoolUse(state, pool, reqLen, n);
            recorded = true;
            return response;
        } finally {
            if (!recorded) {
                recordDirectPoolUse(state, pool, reqLen, 0);
            }
            if (outermost) {
                state.dispatching = false;
                handOver(state, pool);
            }
        }
    }

    /**
     * The pooled dispatch is over: while a buffer is above its floor, hand the
     * pair to {@link DirectIdleSweep} until this thread's next dispatch, so a
     * thread that stops dispatching does not keep it for good. At the floors
     * (the common case) this is two capacity reads and one flag read.
     */
    private static void handOver(BridgeThreadState state, ByteBuffer[] pool) {
        if (pool[0].capacity() > DIRECT_REQUEST_FLOOR || pool[1].capacity() > DIRECT_RESPONSE_FLOOR) {
            if (DirectIdleSweep.ENABLED) {
                state.park();
            }
        } else if (state.watched()) {
            state.unwatch();
        }
    }

    /**
     * Copy a stashed overflow into a grown {@code pool[1]}; returns its length.
     * When the grown buffer cannot be allocated (direct memory exhausted) the
     * entry is kept and handed to the caller like a response beyond the pool
     * cap: the proxy streams it from the stash through heap chunks, so the
     * response of a handler that already ran is still delivered.
     */
    private static int fetchStashed(
            BridgeThreadState state, ByteBuffer[] pool, int required, long token, int flags,
            DirectStash.Ops stash, boolean keepStash) {
        boolean eventStream = (flags & DirectStash.FLAG_STREAM) != 0;
        OutOfMemoryError directMemoryExhausted = null;
        try {
            while (!eventStream && required <= DIRECT_MAX_CAPACITY) {
                if (pool[1].capacity() < required) {
                    try {
                        growResponse(state, pool, required);
                    } catch (OutOfMemoryError exhausted) {
                        directMemoryExhausted = exhausted;
                        break;
                    }
                }
                int n = stash.fetch(state, token, pool[1]);
                if (n >= 0) {
                    return n;
                }
                if (n == Integer.MIN_VALUE) {
                    throw new ResponseLostException(
                            "vespera DIRECT overflow stash entry expired before it was fetched");
                }
                // An inexact (lower-bound) size can stay short of the real
                // length; at the cap there is no bigger buffer to try.
                required = pool[1].capacity() == DIRECT_MAX_CAPACITY
                        ? Math.max(-n, DIRECT_MAX_CAPACITY + 1)
                        : Math.max(-n, pool[1].capacity() + 1);
            }
        } catch (Throwable failure) {
            // A failing fetch...: nobody will fetch this entry any more, so
            // free the finished response natively now instead of holding it
            // until its TTL.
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
        try {
            stashed.discard();
        } catch (Throwable discardFailure) {
            if (directMemoryExhausted == null) {
                throw discardFailure;
            }
            directMemoryExhausted.addSuppressed(discardFailure);
        }
        if (directMemoryExhausted != null) {
            // No caller to stream it (the public pooled API): the Error stands.
            throw directMemoryExhausted;
        }
        throw new BufferTooSmallException(required);
    }

    /**
     * The handler ran but its response can no longer be delivered (the stash
     * entry expired before the fetch): the proxy flags the request as
     * {@code handler_ran}, so an unsafe one is not retried blindly.
     */
    static final class ResponseLostException extends IllegalStateException {
        private static final long serialVersionUID = 1L;

        ResponseLostException(String message) {
            super(message);
        }

        ResponseLostException(String message, Throwable cause) {
            super(message, cause);
        }
    }

    /** Legacy overflow: re-run the dispatch into a grown buffer when permitted. */
    private static int redispatch(
            BridgeThreadState state, ByteBuffer[] pool, int reqLen, int required, boolean retryOnOverflow,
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
        try {
            growResponse(state, pool, required);
        } catch (OutOfMemoryError directMemoryExhausted) {
            // Nothing re-ran yet: let the caller stream the re-run instead.
            BufferTooSmallException overflow = new BufferTooSmallException(required);
            overflow.addSuppressed(directMemoryExhausted);
            throw overflow;
        }
        int n = dispatcher.dispatch(state, pool[0], reqLen, pool[1]);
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
