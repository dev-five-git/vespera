package com.devfive.vespera.bridge;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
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
 * <p>The decay runs on the owning thread's dispatches, so on its own it never
 * reaches a thread that stopped dispatching. {@link DirectIdleSweep} covers
 * that case from a background thread, through the {@link #lease} /
 * {@link #park} hand-over described at {@link #gate}.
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

    /** The wire-header encode buffer; {@code null} until first use, and after a shrink until the next one. */
    ExposedByteArrayOutputStream header;
    final Decay headerDecay = new Decay();

    /** The pooled response-header reader ({@link WireHeaderReader#applyPooled}); {@code null} until first use. */
    WireHeaderReader reader;
    /**
     * The pooled response-header accumulator of the servlet proxy (a
     * {@code HeaderPolicy.ResponseHeaderAccumulator}, typed {@code Object} so
     * this class stays loadable without the servlet API); {@code null} until
     * first use or while lent.
     */
    Object accumulator;

    /** Response-header JSON copy / direct string scratch; {@code null} like {@link #header}. */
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

    // ── Hand-over of idle grown direct buffers (DirectIdleSweep) ──────────

    private static final VarHandle GATE;

    static {
        try {
            GATE = MethodHandles.lookup().findVarHandle(BridgeThreadState.class, "gate", long.class);
        } catch (ReflectiveOperationException impossible) {
            throw new ExceptionInInitializerError(impossible);
        }
    }

    /** {@link #gate} value while the sweeper replaces this thread's grown buffers. */
    private static final long SWEEPING = -1L;

    /**
     * Who may touch {@link #pool}'s entries and the address cache: {@code 0} —
     * the owning thread (the sweeper keeps out); a positive <em>stamp</em> —
     * nobody is using them and the sweeper may claim them; {@link #SWEEPING} —
     * the sweeper is replacing them.
     *
     * <p><strong>Protocol.</strong> The owner {@linkplain #lease() leases} the
     * buffers before it reads the pool for a dispatch and {@linkplain #park()
     * parks} them when the pooled dispatch is over, and parks only while a
     * buffer is above its floor: a thread at the floors (the common case)
     * never writes this field and pays one read of the owner-only
     * {@link #parkedStamp} per dispatch. A thread with a grown buffer pays one
     * uncontended compare-and-set (lease) and one ordered store (park) per
     * dispatch.
     * <ul>
     *   <li>park: {@code gate = ++parks}, a stamp no earlier park of this
     *       thread used;</li>
     *   <li>lease: {@code compareAndSet(stamp, 0)}. It fails only when the
     *       sweeper claimed the stamp; the owner then takes this object's
     *       monitor, which the sweeper holds for its whole claim, and sets
     *       {@code 0} itself;</li>
     *   <li>sweep ({@link #releaseIfParked}): under this object's monitor,
     *       {@code compareAndSet(stamp, SWEEPING)} with a stamp the sweeper saw
     *       unchanged for the whole idle period, swap the floor spares in,
     *       {@code gate = 0}.</li>
     * </ul>
     *
     * <p><strong>Why no buffer is released under a thread that uses it.</strong>
     * Lease and claim are compare-and-sets on the same stamp, so exactly one
     * wins: either the owner holds the buffers until its next park and the
     * sweeper (whose claim failed, or will fail: the stamp is gone for good)
     * leaves them alone, or the sweeper swaps them and the owner cannot leave
     * {@code lease} before the swap is complete. The compare-and-set / monitor
     * also orders the two threads' plain accesses to {@link #pool}'s entries
     * and the address cache, so the owner reads either the buffers it parked
     * or the complete swap. Every read of the pool's entries for a dispatch and every
     * use of a cached native address ({@code dispatchResumableAt0},
     * {@code fetchAt0}) lies between a lease and the following park.
     *
     * <p>Parking does not end the use of the <em>response</em>: the proxy
     * still writes the body out of the buffer the dispatch returned, and a
     * caller of the public pooled API holds a read-only view of it. Both hold
     * the buffer (the view through the buffer it was derived from) in a local
     * variable and read it through the {@code ByteBuffer} API, never through
     * a cached address, so a sweep at that point only drops the pool's
     * reference: the memory is freed by the buffer's cleaner once those
     * readers are done and it is unreachable, as for any direct buffer.
     */
    @SuppressWarnings("unused") // read and written through GATE
    private volatile long gate;

    /** Owner-only: the stamp of this thread's current park, {@code 0} while it holds the lease. */
    private long parkedStamp;
    /** Owner-only: parks so far (the last stamp). */
    private long parks;
    /**
     * Owner-only: set while a pooled dispatch of this thread uses the buffers,
     * from the moment its request body is read into them until the native call
     * is over. Only the outermost one parks, and {@link #forNewDispatch} keeps
     * a dispatch made meanwhile off them.
     */
    boolean dispatching;
    /**
     * What the proxy reads its responses from: the pooled response buffer's
     * memory with a position and limit no other dispatch moves, so one made
     * while the proxy still writes the body can tell that there are bytes
     * left. One object per pooled buffer, not per request; {@code null} before
     * the first proxied response and once the pool replaced the buffer.
     */
    private ByteBuffer answer;
    /** The state of the dispatches {@link #forNewDispatch} kept off this one; {@code null} until the first. */
    private BridgeThreadState nested;
    /**
     * Whether {@link #sweepEntry} is registered with {@link DirectIdleSweep}.
     * Read and written by the lease holder (owner or sweeper).
     */
    private boolean watched;
    /** This state's registry entry, created at its first park and kept (it carries the back-off). */
    private DirectIdleSweep.Entry sweepEntry;

    /**
     * Take the pooled direct buffers for a dispatch (see {@link #gate}). Must
     * precede every read of {@link #pool}'s entries; a second call is a no-op.
     */
    void lease() {
        long stamp = parkedStamp;
        if (stamp != 0) {
            reclaim(stamp);
        }
    }

    private void reclaim(long stamp) {
        parkedStamp = 0;
        if (!GATE.compareAndSet(this, stamp, 0L)) {
            // The sweeper claimed this park. It holds the monitor until the
            // swap is complete; whatever it left, the buffers are ours again.
            synchronized (this) {
                GATE.setVolatile(this, 0L);
            }
        }
    }

    /**
     * Hand the pooled direct buffers to the sweeper until the next
     * {@link #lease} (see {@link #gate}): called by the lease holder when a
     * pooled dispatch ended with a buffer above its floor.
     */
    void park() {
        if (!watched) {
            DirectIdleSweep.Entry entry = sweepEntry;
            if (entry == null) {
                entry = sweepEntry = new DirectIdleSweep.Entry(this);
            }
            if (!DirectIdleSweep.watch(entry)) {
                // No sweeper thread could be started: stay leased (as before
                // the sweeper existed) and try again at the next dispatch.
                return;
            }
            watched = true;
        }
        long stamp = ++parks;
        parkedStamp = stamp;
        // Ordered, not volatile: the sweeper may see it late, never wrongly.
        GATE.setRelease(this, stamp);
    }

    /**
     * The owner is back at the floors with nothing for the sweeper to release:
     * stop being watched. Called by the lease holder.
     */
    void unwatch() {
        watched = false;
        DirectIdleSweep.forget(sweepEntry);
    }

    /** Whether this state is registered with the sweeper. Lease holder only. */
    boolean watched() {
        return watched;
    }

    /** The park stamp the sweeper may claim, {@code <= 0} when there is none. */
    long parkedStampForSweep() {
        return (long) GATE.getVolatile(this);
    }

    /**
     * Sweeper thread: if this thread is still parked at {@code stamp}, replace
     * every pooled direct buffer above its floor by the floor spare, drop the
     * cached addresses of the replaced ones and stop watching the state.
     *
     * @return the bytes of direct buffer capacity released, {@code -1} when the
     *         owner leased the buffers first (nothing was touched)
     */
    long releaseIfParked(long stamp) {
        synchronized (this) {
            if (stamp <= 0 || !GATE.compareAndSet(this, stamp, SWEEPING)) {
                return -1;
            }
            long released = 0;
            try {
                ByteBuffer[] p = pool;
                if (p != null) {
                    released += swapFloorSpare(p, 0, requestFloorSpare);
                    released += swapFloorSpare(p, 1, responseFloorSpare);
                }
                watched = false;
                DirectIdleSweep.forget(sweepEntry);
            } finally {
                GATE.setVolatile(this, 0L);
            }
            return released;
        }
    }

    /**
     * The {@code length} bytes the native side wrote into {@code response} (the
     * pooled response buffer of this dispatch) as the proxy reads them, see
     * {@link #answer}. Lease holder only.
     */
    ByteBuffer answer(ByteBuffer response, int length) {
        if (response != pool[1]) {
            // This dispatch ended with a smaller one in its place: only the
            // proxy has it now.
            return response.clear().limit(length);
        }
        ByteBuffer view = answer;
        if (view == null) {
            view = answer = response.duplicate();
        }
        return view.clear().limit(length);
    }

    private long swapFloorSpare(ByteBuffer[] p, int index, ByteBuffer spare) {
        ByteBuffer current = p[index];
        if (spare == null || current == spare) {
            return 0;
        }
        replace(p, index, spare);
        return (long) current.capacity() - spare.capacity();
    }

    /** {@link DirectStash#address}; the default {@link #addressResolver}. */
    private static final java.util.function.ToLongFunction<ByteBuffer> NATIVE_ADDRESS = DirectStash::address;

    /** Resolves a pooled buffer's native address, once per buffer (a test seam: no native library). */
    java.util.function.ToLongFunction<ByteBuffer> addressResolver = NATIVE_ADDRESS;

    /** The native address of {@code buf} (the pooled request buffer), cached per buffer. */
    long requestAddress(ByteBuffer buf) {
        if (buf != addressedRequest) {
            requestAddress = addressResolver.applyAsLong(buf);
            addressedRequest = buf;
        }
        return requestAddress;
    }

    /** The native address of {@code buf} (the pooled response buffer), cached per buffer. */
    long responseAddress(ByteBuffer buf) {
        if (buf != addressedResponse) {
            responseAddress = addressResolver.applyAsLong(buf);
            addressedResponse = buf;
        }
        return responseAddress;
    }

    /**
     * Put {@code buf} into {@link #pool} ({@code p}) instead of the buffer at
     * {@code index}, and keep nothing that would retain that one. Lease holder
     * only.
     */
    void replace(ByteBuffer[] p, int index, ByteBuffer buf) {
        forgetAddress(p[index]);
        if (index == 1) {
            answer = null;
        }
        p[index] = buf;
    }

    /** Stop caching {@code buf}'s address (the pool replaced it): the cache must not retain it. */
    private void forgetAddress(ByteBuffer buf) {
        if (buf == addressedRequest) {
            addressedRequest = null;
            requestAddress = 0;
        }
        if (buf == addressedResponse) {
            addressedResponse = null;
            responseAddress = 0;
        }
    }

    /**
     * The state a pooled dispatch that starts now may use: this one, unless an
     * earlier dispatch of this thread still needs its buffers. The proxy runs
     * code that is not its own in between (a request stream while the body is
     * read into the request buffer; a response wrapper or a commit hook while
     * the response is written out of the response buffer), and a dispatch made
     * there would overwrite the outer request or response. It gets a second
     * state, kept for the next one.
     *
     * <p>A response counts as in use until its last byte was read; one whose
     * write failed, until the next proxied response. Looked at without a
     * {@link #lease}: once the sweeper replaced the buffer either result is
     * safe, the proxy holds the one it writes from.
     */
    BridgeThreadState forNewDispatch() {
        ByteBuffer unread = answer;
        return dispatching || unread != null && unread.hasRemaining() ? inner().forNewDispatch() : this;
    }

    /**
     * {@link #forNewDispatch} for a dispatch of the proxy: it takes an unread
     * response for one whose write failed, so those never add up.
     */
    BridgeThreadState forProxiedDispatch() {
        return dispatching ? inner().forProxiedDispatch() : this;
    }

    private BridgeThreadState inner() {
        BridgeThreadState inner = nested;
        if (inner == null) {
            inner = new BridgeThreadState();
            inner.clock = clock;
            inner.directAllocator = directAllocator;
            inner.addressResolver = addressResolver;
            nested = inner;
        }
        return inner;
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

    /**
     * {@link #peek} for a caller that may run on a virtual thread, where even a
     * lookup that finds nothing would leave a {@code ThreadLocal} entry behind.
     */
    static BridgeThreadState peekPlatform() {
        return VesperaDirectBufferPool.currentThreadIsVirtual() ? null : CURRENT.get();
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
            s = scratch = new byte[Math.max(scratchDecay.shrunkTo(floor), Decay.powerOfTwoAtLeast(required))];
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
        if (scratchDecay.observe(s.length, used, floor, Integer.MAX_VALUE, clock) != s.length) {
            // The handler ran, its response is being delivered: nothing may
            // fail here any more, so the smaller one is allocated by its next use.
            scratch = null;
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

        /** The capacity the last shrink chose for a buffer allocated only when it is next used, else {@code floor}. */
        int shrunkTo(int floor) {
            return shrunk ? lastCapacity : floor;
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
