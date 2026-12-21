package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;

/**
 * Everything the bridge keeps per (platform) thread, behind ONE
 * {@link ThreadLocal}: the wire-header encode buffer
 * ({@link VesperaWireCodec}), the response-header / string scratch
 * ({@link WireHeaderStringSupport}, {@link WireResponseWriter}), the pooled
 * direct request / response buffers and the response-body copy scratch
 * ({@link VesperaDirectBufferPool}). A DIRECT proxy request looks it up once
 * and passes it down.
 *
 * <p>Retention: every buffer starts at a small floor and grows on demand; a
 * grown buffer shrinks back after {@link #DECAY_DISPATCHES} consecutive uses
 * that needed at most a quarter of it (to the smallest power of two holding
 * twice the largest of those uses, never below the floor), so one large
 * request does not pin its buffers for the thread's lifetime.
 *
 * <p>Virtual threads never create one (the callers check first): a
 * {@code ThreadLocal} binds to the virtual thread, so each would get its own
 * buffers and drop them with the thread.
 */
final class BridgeThreadState {
    private static final ThreadLocal<BridgeThreadState> CURRENT = new ThreadLocal<>();

    /** Consecutive small uses before a grown buffer shrinks. */
    static final int DECAY_DISPATCHES = 8;

    /** The wire-header encode buffer; {@code null} until first use. */
    ExposedByteArrayOutputStream header;
    final Decay headerDecay = new Decay();

    /** The pooled response-header reader ({@link WireHeaderReader#applyPooled}); {@code null} until first use. */
    WireHeaderReader reader;
    /**
     * The pooled response-header accumulator of the DIRECT path (a
     * {@code HeaderPolicy.ResponseHeaderAccumulator}, typed {@code Object} so
     * this class stays loadable without the servlet API); {@code null} until
     * first use or while lent.
     */
    Object accumulator;

    /** Response-header JSON copy / direct string scratch; {@code null} until first use. */
    byte[] scratch;
    /** Set while {@link #scratch} holds a header being parsed (re-entrant callers get a fresh one). */
    boolean scratchInUse;
    final Decay scratchDecay = new Decay();

    /** Index 0 = request buffer, index 1 = response buffer; {@code null} until first use. */
    ByteBuffer[] pool;
    final Decay requestDecay = new Decay();
    final Decay responseDecay = new Decay();

    /** Response-body copy scratch; {@code null} until first use. */
    byte[] bodyScratch;
    final Decay bodyDecay = new Decay();

    /*
     * Native addresses of the pooled direct buffers (DirectStash.address0, one
     * JNI call per buffer allocation), so the resumable DIRECT natives take
     * (address, length) pairs and resolve nothing per dispatch. An address is
     * valid exactly while its buffer is the one recorded next to it: the
     * buffer field holds the buffer strongly (its native memory is freed only
     * once it is unreachable, and allocateDirect memory never moves), and a
     * lookup with any other buffer re-resolves. forgetAddress drops a buffer
     * the pool replaced so the cache never retains it.
     */
    private ByteBuffer addressedRequest;
    private long requestAddress;
    private ByteBuffer addressedResponse;
    private long responseAddress;

    private BridgeThreadState() {}

    /** The native address of {@code buf} (the pooled request buffer), cached per buffer. */
    long requestAddress(ByteBuffer buf) {
        if (buf != addressedRequest) {
            requestAddress = DirectStash.address(buf);
            addressedRequest = buf;
        }
        return requestAddress;
    }

    /** The native address of {@code buf} (the pooled response buffer), cached per buffer. */
    long responseAddress(ByteBuffer buf) {
        if (buf != addressedResponse) {
            responseAddress = DirectStash.address(buf);
            addressedResponse = buf;
        }
        return responseAddress;
    }

    /** Stop caching {@code buf}'s address (the pool replaced it): the cache must not retain it. */
    void forgetAddress(ByteBuffer buf) {
        if (buf == addressedRequest) {
            addressedRequest = null;
            requestAddress = 0;
        }
        if (buf == addressedResponse) {
            addressedResponse = null;
            responseAddress = 0;
        }
    }

    /** This thread's state, created on first use. Callers must not be on a virtual thread. */
    static BridgeThreadState current() {
        BridgeThreadState state = CURRENT.get();
        if (state == null) {
            state = new BridgeThreadState();
            CURRENT.set(state);
        }
        return state;
    }

    /** This thread's state, or {@code null} when it has none (never creates one). */
    static BridgeThreadState peek() {
        return CURRENT.get();
    }

    /** Drop everything this thread keeps (shutdown / redeploy hooks, tests). */
    static void clear() {
        CURRENT.remove();
    }

    /**
     * A scratch of at least {@code required} bytes for one header parse: this
     * thread's (grown when needed) and marked in use, or a fresh array when it
     * is already in use (a re-entrant parse from a header callback). Pair with
     * {@link #releaseScratch(byte[], int)}.
     */
    byte[] acquireScratch(int required, int floor) {
        if (scratchInUse) {
            return new byte[required];
        }
        byte[] s = scratch;
        if (s == null || s.length < required) {
            s = scratch = new byte[Math.max(floor, Decay.powerOfTwoAtLeast(required))];
        }
        scratchInUse = true;
        return s;
    }

    /** End the parse that used {@code s} ({@code used} bytes of it). */
    void releaseScratch(byte[] s, int used, int floor) {
        if (s != scratch) {
            return;
        }
        scratchInUse = false;
        int target = scratchDecay.observe(s.length, used, floor, Integer.MAX_VALUE);
        if (target != s.length) {
            scratch = new byte[target];
        }
    }

    /**
     * Shrink bookkeeping for one pooled buffer: {@link #observe} returns the
     * capacity the buffer should have after a use of {@code used} bytes.
     */
    static final class Decay {
        private int streak;
        private int highWater;

        /**
         * @param capacity  the buffer's current capacity
         * @param used      bytes this use needed
         * @param floor     the smallest capacity ever kept
         * @param retainCap a capacity above which a use up to {@code retainCap}
         *                  also counts as small (the legacy
         *                  {@code vespera.direct.maxRetainedBytes} rule)
         * @return {@code capacity} to keep it, else the smaller capacity to shrink to
         */
        int observe(int capacity, int used, int floor, int retainCap) {
            if (capacity <= floor) {
                streak = 0;
                highWater = 0;
                return capacity;
            }
            boolean small = used <= capacity / 4 || (capacity > retainCap && used <= retainCap);
            if (!small) {
                streak = 0;
                highWater = 0;
                return capacity;
            }
            highWater = Math.max(highWater, used);
            if (++streak < DECAY_DISPATCHES) {
                return capacity;
            }
            int target = Math.max(floor, powerOfTwoAtLeast(Math.max(1, highWater) * 2L));
            if (capacity > retainCap) {
                target = Math.min(target, Math.max(floor, retainCap));
            }
            streak = 0;
            highWater = 0;
            return target < capacity ? target : capacity;
        }

        /** Smallest power of two {@code >= n}, saturating at {@code 1 << 30}. */
        static int powerOfTwoAtLeast(long n) {
            if (n >= (1 << 30)) {
                return 1 << 30;
            }
            int v = (int) Math.max(1, n);
            int p = Integer.highestOneBit(v);
            return p == v ? v : p << 1;
        }
    }
}
