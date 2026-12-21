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
 * <p>Retention: every buffer starts at a small floor and grows on demand. A
 * grown buffer shrinks back only after a <em>sustained</em> quiet period
 * ({@link Decay}): no use above a quarter of it for at least
 * {@link Decay#QUIET_NANOS} (30 s) <em>and</em> {@link #DECAY_DISPATCHES}
 * uses, and a shrink that is followed by a regrow doubles the next quiet
 * period (up to 8 min). A replaced direct buffer is only freed by GC, so the
 * policy replaces rarely: a thread that serves one large response among many
 * small ones keeps its grown buffer instead of reallocating per large
 * response. The floor-sized direct buffers are kept as spares, so shrinking
 * back to the floor allocates nothing.
 *
 * <p>Virtual threads never create one (the callers check first): a
 * {@code ThreadLocal} binds to the virtual thread, so each would get its own
 * buffers and drop them with the thread.
 */
final class BridgeThreadState {
    private static final ThreadLocal<BridgeThreadState> CURRENT = new ThreadLocal<>();

    /**
     * Least number of small uses (within the quiet period) before a grown
     * buffer shrinks; the time is looked at once per this many. A power of two.
     */
    static final int DECAY_DISPATCHES = 64;

    /** {@link System#nanoTime}; the default {@link #clock}. */
    private static final java.util.function.LongSupplier NANO_TIME = System::nanoTime;

    /**
     * Monotonic time source of the decay bookkeeping (a test seam). Read only
     * while a buffer is above its floor, so the common dispatch never takes
     * the time.
     */
    java.util.function.LongSupplier clock = NANO_TIME;

    /** {@link ByteBuffer#allocateDirect}; the default {@link #directAllocator}. */
    private static final java.util.function.IntFunction<ByteBuffer> ALLOCATE_DIRECT = ByteBuffer::allocateDirect;

    /** Allocates every pooled direct buffer of this thread (a test seam: counting, failing). */
    java.util.function.IntFunction<ByteBuffer> directAllocator = ALLOCATE_DIRECT;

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
    /**
     * The floor-sized direct buffers this thread allocated first, kept while a
     * grown one is in {@link #pool}: shrinking back to the floor reuses them
     * instead of allocating (a replaced direct buffer is freed only by GC).
     */
    ByteBuffer requestFloorSpare;
    ByteBuffer responseFloorSpare;
    final Decay requestDecay = new Decay();
    final Decay responseDecay = new Decay();

    /** Response-body copy scratch (fixed size); {@code null} until first use. */
    byte[] bodyScratch;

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
        int target = scratchDecay.observe(s.length, used, floor, Integer.MAX_VALUE, clock);
        if (target != s.length) {
            scratch = new byte[target];
        }
    }

    /**
     * Shrink bookkeeping for one pooled buffer: {@link #observe} returns the
     * capacity the buffer should have after a use of {@code used} bytes.
     *
     * <p>A use is <em>small</em> when it needed at most a quarter of the
     * buffer. The buffer shrinks once every use for a whole quiet period was
     * small — at least {@link #QUIET_NANOS} long and {@link #DECAY_DISPATCHES}
     * uses — to the smallest power of two holding twice the largest of them.
     * One larger use restarts the period, so a buffer that is still needed now
     * and then is never dropped and reallocated. When a shrink turns out wrong
     * (the buffer has to grow again), the next quiet period is twice as long
     * (at most {@code QUIET_NANOS << MAX_BACKOFF_SHIFT}); a shrink that held
     * until the next one halves it again.
     */
    static final class Decay {
        /** Shortest quiet period before a grown buffer shrinks. */
        static final long QUIET_NANOS = 30_000_000_000L;
        /** The quiet period doubles at most this many times (30 s -> 8 min). */
        static final int MAX_BACKOFF_SHIFT = 4;

        /** Small uses in the current quiet period ({@code 0}: none running). */
        private int quietUses;
        /** {@code clock} value at the first use of the current quiet period. */
        private long quietSince;
        private int highWater;
        /** The capacity seen by the previous {@link #observe}. */
        private int lastCapacity;
        /** Set by a shrink, cleared when that shrink is judged (regrown, or held until the next). */
        private boolean shrunk;
        private int backoffShift;

        /**
         * @param capacity  the buffer's current capacity
         * @param used      bytes this use needed
         * @param floor     the smallest capacity ever kept
         * @param retainCap a capacity above which a use up to {@code retainCap}
         *                  also counts as small (the
         *                  {@code vespera.direct.maxRetainedBytes} rule)
         * @param clock     monotonic nanoseconds; read only above the floor
         * @return {@code capacity} to keep it, else the smaller capacity to shrink to
         */
        int observe(int capacity, int used, int floor, int retainCap, java.util.function.LongSupplier clock) {
            if (capacity > lastCapacity && shrunk) {
                // The last shrink was wrong: the buffer had to grow again.
                shrunk = false;
                if (backoffShift < MAX_BACKOFF_SHIFT) {
                    backoffShift++;
                }
            }
            lastCapacity = capacity;
            if (capacity <= floor) {
                quietUses = 0;
                return capacity;
            }
            boolean small = used <= capacity / 4 || (capacity > retainCap && used <= retainCap);
            if (!small) {
                quietUses = 0;
                return capacity;
            }
            if (quietUses == 0) {
                quietSince = clock.getAsLong();
                highWater = used;
                quietUses = 1;
                return capacity;
            }
            highWater = Math.max(highWater, used);
            if ((++quietUses & (DECAY_DISPATCHES - 1)) != 0) {
                return capacity;
            }
            if (quietUses < 0) {
                quietUses = DECAY_DISPATCHES;
            }
            if (clock.getAsLong() - quietSince < QUIET_NANOS << backoffShift) {
                return capacity;
            }
            int target = Math.max(floor, powerOfTwoAtLeast(Math.max(1, highWater) * 2L));
            if (capacity > retainCap) {
                target = Math.min(target, Math.max(floor, retainCap));
            }
            quietUses = 0;
            if (target >= capacity) {
                return capacity;
            }
            if (shrunk && backoffShift > 0) {
                // The previous shrink held until this one.
                backoffShift--;
            }
            shrunk = true;
            lastCapacity = target;
            return target;
        }

        /** The current quiet period in nanoseconds (tests). */
        long quietNanosForTest() {
            return QUIET_NANOS << backoffShift;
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
