package com.devfive.vespera.bridge;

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
    static final int DIRECT_MAX_CAPACITY = directMaxCapacity();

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
     * A request body of known length that the pooled dispatch copies straight
     * into the pooled request buffer, behind the encoded wire header, so no
     * body-sized array is allocated for it ({@link DirectRequestBody}: the
     * servlet request stream).
     */
    interface PooledBody {
        /** The exact number of body bytes. */
        int length();

        /**
         * Copy exactly {@link #length()} bytes to {@code target} at its
         * position, advancing it. A body that cannot be delivered in full
         * (it ended early, the read failed) throws, and nothing is dispatched.
         */
        void writeTo(ByteBuffer target, BridgeThreadState state);

        /**
         * The body as an array, for a path that needs one (the heap fallback,
         * a re-dispatch): read now, or copied back out of the pooled buffer it
         * was written to.
         */
        byte[] toBytes();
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
        Thread current = Thread.currentThread();
        return NativeImage.RUNNING ? classIsVirtual(current) : invokeThreadBooleanMethod(IS_VIRTUAL, current);
    }

    /** {@link #currentThreadIsVirtual} for a native image, which asks several times per request. */
    static boolean classIsVirtual(Thread current) {
        return VIRTUAL.get(current.getClass());
    }

    /** What {@link #IS_VIRTUAL} answers for the threads of a class: it goes by nothing else. */
    private static final ClassValue<Boolean> VIRTUAL = new ClassValue<>() {
        @Override
        protected Boolean computeValue(Class<?> type) {
            // The only class ever asked for is that of the current thread.
            return invokeThreadBooleanMethod(IS_VIRTUAL, Thread.currentThread());
        }
    };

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
            shrink(state, pool, 0, requestTarget, state.requestFloorSpare);
        }
        int responseCap = pool[1].capacity();
        int responseTarget = state.responseDecay.observe(
                responseCap, responseLen, DIRECT_RESPONSE_FLOOR, DIRECT_RETAIN_CAPACITY, state.clock);
        if (responseTarget != responseCap) {
            shrink(state, pool, 1, responseTarget, state.responseFloorSpare);
        }
    }

    /**
     * Replace the buffer at {@code index} after a decay to {@code target}
     * bytes: by this thread's floor spare when it has that size (no
     * allocation), else by a new one. Shrinking is optional, so when direct
     * memory is exhausted the buffer is simply kept.
     */
    private static void shrink(
            BridgeThreadState state, ByteBuffer[] pool, int index, int target, ByteBuffer floorSpare) {
        ByteBuffer current = pool[index];
        ByteBuffer smaller;
        if (floorSpare != null && floorSpare != current && floorSpare.capacity() == target) {
            smaller = floorSpare;
        } else {
            try {
                smaller = state.directAllocator.apply(target);
            } catch (OutOfMemoryError directMemoryExhausted) {
                return;
            }
        }
        state.replace(pool, index, smaller);
    }

    /** Replace the pooled request buffer by one that holds {@code needed} bytes. */
    private static void growRequest(BridgeThreadState state, ByteBuffer[] pool, int needed) {
        state.replace(pool, 0, state.directAllocator.apply(grownCapacity(DIRECT_REQUEST_FLOOR, needed)));
    }

    /** Replace the pooled response buffer by one that holds {@code needed} bytes. */
    static void growResponse(BridgeThreadState state, ByteBuffer[] pool, int needed) {
        state.replace(pool, 1, state.directAllocator.apply(grownCapacity(DIRECT_RESPONSE_FLOOR, needed)));
    }

    static void clearCurrentThreadBuffers() {
        BridgeThreadState.clear();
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
        BridgeThreadState state = BridgeThreadState.current().forNewDispatch();
        ByteBuffer[] pool = directPool(state);
        boolean encoded = false;
        try {
            if (pool[0].capacity() < wireRequest.length) {
                growRequest(state, pool, wireRequest.length);
            }
            ByteBuffer in = pool[0];
            in.clear();
            in.put(wireRequest);
            encoded = true;
        } finally {
            if (!encoded) {
                abandon(state, pool);
            }
        }

        return dispatchViaPoolRaw(state, pool, wireRequest.length, retryOnOverflow,
                DirectStash.RESUMABLE, DirectStash.NATIVE, false, false);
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
            // The encoder just looked this thread's state up (not on re-entry).
            BridgeThreadState state =
                    (hdr.owner != null ? hdr.owner : BridgeThreadState.current()).forNewDispatch();
            ByteBuffer[] pool = directPool(state);
            boolean encoded = false;
            try {
                if (pool[0].capacity() < total) {
                    growRequest(state, pool, total);
                }
                // Consume the reusable header buffer into the pooled direct buffer.
                int written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
                requireExpectedWrite(written, total);
                encoded = true;
            } finally {
                if (!encoded) {
                    abandon(state, pool);
                }
            }
            return dispatchViaPoolRaw(state, pool, total, retryOnOverflow,
                    DirectStash.RESUMABLE, DirectStash.NATIVE, false, false);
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
        ByteBuffer response = dispatchPooled(
                currentThreadIsVirtual ? null : BridgeThreadState.current().forNewDispatch(),
                appName, method, path, query, headers, body != null ? body : VesperaWireCodec.EMPTY_BODY, null,
                retryOnOverflow, currentThreadIsVirtual,
                heapDispatcher, DirectStash.RESUMABLE, DirectStash.NATIVE, keepStash, false);
        return response.isReadOnly() ? response : response.asReadOnlyBuffer();
    }

    /**
     * The proxy's pooled {@link HeaderSource} dispatch: encodes into
     * {@code state}'s buffers ({@code null} on a virtual thread, which takes
     * the heap fallback) and returns the response wire positioned at
     * {@code [0, length)} — on the pooled path the pooled response buffer
     * itself (no object per request), valid until the next dispatch that uses
     * {@code state}; on the heap fallback the response array wrapped as is.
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
        return dispatchProxyPooled(state, appName, method, path, query, headers,
                body != null ? body : VesperaWireCodec.EMPTY_BODY, null, retryOnOverflow,
                currentThreadIsVirtual, heapDispatcher, dispatcher, stash, keepStash);
    }

    /**
     * {@link #dispatchProxyPooled(BridgeThreadState, String, String, String, String, HeaderSource, byte[], boolean, boolean, HeapDispatcher, DirectDispatcher, DirectStash.Ops, boolean)}
     * for a body that is either the array {@code bodyBytes} or, when
     * {@code source} is not {@code null}, written by it straight into the
     * pooled request buffer.
     */
    static ByteBuffer dispatchProxyPooled(
            BridgeThreadState state,
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] bodyBytes,
            PooledBody source,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash) {
        return dispatchPooled(state, appName, method, path, query, headers, bodyBytes, source, retryOnOverflow,
                currentThreadIsVirtual, heapDispatcher, dispatcher, stash, keepStash, true);
    }

    /** The {@link HeaderSource} dispatch of the proxy ({@code proxied}) and of the public API. */
    private static ByteBuffer dispatchPooled(
            BridgeThreadState state,
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] bodyBytes,
            PooledBody source,
            boolean retryOnOverflow,
            boolean currentThreadIsVirtual,
            HeapDispatcher heapDispatcher,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash,
            boolean proxied) {
        int bodyLen = source != null ? source.length() : bodyBytes.length;
        if (state != null) {
            state = state.forNewDispatch();
        }
        ExposedByteArrayOutputStream hdr =
                VesperaWireCodec.fillHeaderJson(state, appName, method, path, query, headers);
        try {
            int headerLen = hdr.length();
            int total = VesperaWireCodec.wireTotalLength(headerLen, bodyLen);
            if (currentThreadIsVirtual || state == null || total > DIRECT_MAX_CAPACITY) {
                if (oversizePolicy() == OversizePolicy.THROW) {
                    rejectPooledFallback(
                            pooledFallbackReason(currentThreadIsVirtual),
                            total);
                }
                byte[] body = bodyBytes;
                if (source != null) {
                    // The request stream is not ours: an encode it makes must
                    // not reuse the buffer that holds this header.
                    hdr.filling = true;
                    try {
                        body = source.toBytes();
                    } finally {
                        hdr.filling = false;
                    }
                }
                byte[] wire = VesperaWireCodec.assembleWire(hdr.backingArray(), headerLen, body);
                return dispatchHeapForProxy(wire, heapDispatcher);
            }
            ByteBuffer[] pool = directPool(state);
            boolean encoded = false;
            try {
                if (pool[0].capacity() < total) {
                    growRequest(state, pool, total);
                }
                int written;
                if (source == null) {
                    written = VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, bodyBytes, pool[0]);
                } else {
                    ByteBuffer in = pool[0];
                    VesperaWireCodec.assembleInto(hdr.backingArray(), headerLen, VesperaWireCodec.EMPTY_BODY, in);
                    // Nor may a dispatch it makes reuse the pooled buffers.
                    state.dispatching = true;
                    try {
                        source.writeTo(in, state);
                    } finally {
                        state.dispatching = false;
                    }
                    written = in.position();
                }
                requireExpectedWrite(written, total);
                encoded = true;
            } finally {
                if (!encoded) {
                    abandon(state, pool);
                }
            }
            return dispatchViaPoolRaw(state, pool, total, retryOnOverflow, dispatcher, stash, keepStash, proxied);
        } finally {
            VesperaWireCodec.shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /**
     * The request could not be encoded into the pooled buffer (it could not
     * grow, the body ended early or failed to read) after this thread took the
     * buffers: hand them over as a finished dispatch does. Without this the
     * thread would hold them until its next dispatch, and one that never
     * dispatches again would keep a grown buffer, and the sweeper thread
     * watching it, for good.
     */
    private static void abandon(BridgeThreadState state, ByteBuffer[] pool) {
        handOver(state, pool);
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

    /** {@link #dispatchDirectPooledForBench(BridgeThreadState, String, String, String, String, HeaderSource, byte[], boolean, DirectDispatcher)} for a {@link PooledBody}. */
    static ByteBuffer dispatchDirectPooledForBench(BridgeThreadState state,
            String appName, String method, String path, String query,
            HeaderSource headers, PooledBody body, boolean retryOnOverflow, DirectDispatcher dispatcher) {
        return dispatchProxyPooled(state, appName, method, path, query, headers, null, body, retryOnOverflow,
                false, VesperaBridge::dispatchBytes, dispatcher, null, false);
    }

    /** {@link #dispatchDirectPooledForBench(BridgeThreadState, String, String, String, String, HeaderSource, byte[], boolean, DirectDispatcher)} on this thread's state. */
    static ByteBuffer dispatchDirectPooledForBench(
            String appName, String method, String path, String query,
            HeaderSource headers, byte[] body, boolean retryOnOverflow, DirectDispatcher dispatcher) {
        return dispatchDirectPooledForBench(BridgeThreadState.current().forNewDispatch(), appName, method, path, query,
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
                dispatcher, stash, keepStash, false);
    }

    /**
     * {@link #dispatchViaPool(ByteBuffer[], int, boolean, DirectDispatcher, DirectStash.Ops, boolean)}
     * at {@code [0, length)}: a new read-only view, or ({@code proxied}) the
     * pooled buffer itself (no object per request). {@code state} (this
     * thread's) keeps the decay streaks.
     */
    private static ByteBuffer dispatchViaPoolRaw(
            BridgeThreadState state,
            ByteBuffer[] pool,
            int reqLen,
            boolean retryOnOverflow,
            DirectDispatcher dispatcher,
            DirectStash.Ops stash,
            boolean keepStash,
            boolean proxied) {
        // A caller that kept the pool array across dispatches (the seams) did
        // not come through directPool: take the buffers here too (a no-op when
        // this thread already holds them).
        state.lease();
        boolean outermost = !state.dispatching;
        state.dispatching = true;
        boolean recorded = false;
        try {
            pool[1].clear();
            int n = dispatcher.dispatch(state, pool[0], reqLen, pool[1]);
            if (n == Integer.MIN_VALUE) {
                throw responseExceedsTwoGiBException();
            }
            long token = n < 0 && stash != null ? DirectStash.token(pool[1]) : 0L;
            if (token != 0L) {
                n = DirectOverflow.fetchStashed(state, pool, -n, token, DirectStash.flags(pool[1]), stash, keepStash);
            } else if (n < 0) {
                n = DirectOverflow.redispatch(state, pool, reqLen, -n, retryOnOverflow, dispatcher, stash);
            }
            // Captured before the decay below may replace pool[1].
            ByteBuffer response = pool[1];
            recordDirectPoolUse(state, pool, reqLen, n);
            recorded = true;
            return (proxied ? response : response.asReadOnlyBuffer()).clear().limit(n);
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

    static IllegalStateException responseExceedsTwoGiBException() {
        return new IllegalStateException(
                "dispatchDirect response exceeds 2 GiB and cannot be represented; use streaming dispatch");
    }
}
