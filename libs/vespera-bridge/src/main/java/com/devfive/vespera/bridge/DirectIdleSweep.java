package com.devfive.vespera.bridge;

import java.lang.ref.WeakReference;
import java.util.HashSet;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Releases the grown pooled direct buffers of threads that stopped
 * dispatching.
 *
 * <p>The pool's own shrink policy ({@link BridgeThreadState.Decay}) runs on the
 * owning thread's dispatches. A thread that served one large response and then
 * went idle (a worker of a fixed-size pool after a burst) would therefore keep
 * up to {@code vespera.direct.maxBufferBytes} for each of its two buffers for
 * as long as it lives: with the defaults, up to 8 MiB of direct memory per
 * thread that nothing uses.
 *
 * <p>While at least one thread holds a buffer above its floor, one low-priority
 * daemon thread ({@value #THREAD_NAME}) looks at the watched threads every
 * {@link #INTERVAL_MILLIS}. A thread whose buffers stayed parked — no pooled
 * dispatch started — for a whole idle period
 * ({@code vespera.direct.idleReleaseMillis}, default 60 s, {@code 0} turns the
 * sweeper off) gets its floor buffers back; the grown ones become unreachable
 * and their memory is freed by the next garbage collection that processes
 * their cleaners, as for every direct buffer (the bridge never frees one
 * explicitly: a reader may still hold it). The sweeper thread ends when
 * nothing is left to watch and is started again by the next thread that grows
 * a buffer.
 *
 * <p><strong>Safety</strong> is the hand-over protocol of
 * {@link BridgeThreadState} (see its {@code gate} field): the sweeper swaps
 * only buffers their owner parked, and only by winning a compare-and-set
 * against the owner's next lease. A dispatching thread is never looked at
 * twice with the same stamp, so it is never swept.
 *
 * <p><strong>No churn.</strong> A released buffer has to be allocated again
 * when the thread next needs it, and the dead one lingers until a GC. So a
 * release that turns out wrong backs off, like the decay: when a thread is
 * swept again within {@value #REGROW_PERIODS} idle periods of its previous
 * sweep, its idle period doubles (at most {@value #MAX_BACKOFF_SHIFT} times:
 * 60 s -> 16 min), and a sweep that held for longer halves it again. A thread
 * that serves a large response every few minutes thus keeps its buffer; only
 * one that really stopped gives it back. At most one buffer pair per thread
 * and idle period is ever released.
 *
 * <p><strong>Shutdown.</strong> The thread is a daemon and ends by itself once
 * nothing is watched, which without help is up to one (backed-off) idle period
 * after the last grown buffer was used: up to 16 minutes in which it would keep
 * the class loader of a stopped web application alive. {@link #drain()},
 * called when the last Spring context that uses the bridge closes, makes it
 * release every parked pair at once and end as soon as nothing is left.
 *
 * <p>Cost on the dispatch path: none for a thread at the floors beyond a read
 * of two owner-only fields; one uncontended compare-and-set and one ordered
 * store per dispatch for a thread that holds a grown buffer.
 */
final class DirectIdleSweep {
    private DirectIdleSweep() {}

    static final String THREAD_NAME = "vespera-direct-sweep";

    /** Lower / upper clamp of {@code vespera.direct.idleReleaseMillis} (when not {@code 0}). */
    private static final long MIN_IDLE_MILLIS = 100;
    private static final long MAX_IDLE_MILLIS = TimeUnit.DAYS.toMillis(1);

    /**
     * The idle period in milliseconds: {@code vespera.direct.idleReleaseMillis},
     * default 60 s, clamped to 100 ms – 1 day; {@code 0} (or a negative value)
     * disables the sweeper.
     */
    static final long IDLE_MILLIS = idleMillis(VesperaNativeConfig.longProperty(
            "vespera.direct.idleReleaseMillis", 60_000));

    static long idleMillis(long configured) {
        return configured <= 0 ? 0 : Math.max(MIN_IDLE_MILLIS, Math.min(MAX_IDLE_MILLIS, configured));
    }

    /** Whether idle grown buffers are released at all. */
    static final boolean ENABLED = IDLE_MILLIS > 0;

    static final long IDLE_NANOS = TimeUnit.MILLISECONDS.toNanos(IDLE_MILLIS);

    /** Pause between two passes: a quarter of the idle period, at most 5 s. */
    static final long INTERVAL_MILLIS = Math.max(10, Math.min(5_000, IDLE_MILLIS / 4));

    /** A thread swept again within this many idle periods of its last sweep needed the buffer: back off. */
    static final int REGROW_PERIODS = 4;
    /** The idle period doubles at most this many times. */
    static final int MAX_BACKOFF_SHIFT = 4;

    /** How long {@link #drain()} keeps the sweeper releasing at once, and how often it then looks. */
    static final long DRAIN_NANOS = TimeUnit.SECONDS.toNanos(5);
    static final long DRAIN_INTERVAL_MILLIS = 20;

    /** Pause before another attempt to start the sweeper thread after one failed. */
    private static final long START_RETRY_NANOS = TimeUnit.SECONDS.toNanos(10);

    /**
     * One watched thread state. Weak: a state belongs to its thread (through
     * the {@code ThreadLocal}) and must die with it. Everything but the
     * referent is touched only inside a pass.
     */
    static final class Entry extends WeakReference<BridgeThreadState> {
        /** The park stamp seen by the previous pass, {@code 0} when the buffers were not parked. */
        private long seenStamp;
        /** When {@link #seenStamp} was first seen. */
        private long seenAt;
        private boolean swept;
        private long sweptAt;
        private int backoffShift;

        Entry(BridgeThreadState state) {
            super(state);
        }

        /** The idle period this entry currently needs, in nanoseconds (tests). */
        long idleNanosForTest() {
            return IDLE_NANOS << backoffShift;
        }
    }

    /** Guards {@link #ENTRIES}, {@link #thread} and {@link #nextStartAttempt}. Never held while a state's monitor is taken. */
    private static final Object LOCK = new Object();
    private static final HashSet<Entry> ENTRIES = new HashSet<>();
    private static Thread thread;
    private static long nextStartAttempt;
    private static boolean startFailed;
    /** Set by {@link #drain()} until {@link #drainUntil} (or until the thread ends). Guarded by {@link #LOCK}. */
    private static boolean draining;
    private static long drainUntil;

    /** Serialises passes (the background thread and a test calling {@link #pass}). */
    private static final Object PASS = new Object();

    private static final AtomicLong RELEASED_BYTES = new AtomicLong();

    /** Direct buffer capacity released so far, in bytes (diagnostics, tests). */
    static long releasedBytes() {
        return RELEASED_BYTES.get();
    }

    /**
     * Start watching {@code entry} (its thread parked a grown buffer), starting
     * the sweeper thread when none runs.
     *
     * @return {@code false} when no sweeper thread could be started; the entry
     *         is then not registered
     */
    static boolean watch(Entry entry) {
        synchronized (LOCK) {
            if (thread == null) {
                long now = System.nanoTime();
                if (startFailed && now - nextStartAttempt < 0) {
                    return false;
                }
                Thread started = start();
                if (started == null) {
                    startFailed = true;
                    nextStartAttempt = now + START_RETRY_NANOS;
                    return false;
                }
                startFailed = false;
                thread = started;
            }
            ENTRIES.add(entry);
            return true;
        }
    }

    /** Stop watching {@code entry}; a no-op when it is not registered. */
    static void forget(Entry entry) {
        if (entry == null) {
            return;
        }
        synchronized (LOCK) {
            ENTRIES.remove(entry);
        }
    }

    /**
     * Release every parked grown pair now instead of after its idle period,
     * and let the sweeper thread end as soon as nothing is watched (see the
     * class comment). The buffers of a thread that is dispatching right now
     * are released when it parks them, for {@link #DRAIN_NANOS}; after that
     * the ordinary idle period applies again. A no-op without a sweeper
     * thread. Safe at any time: a claim still goes through the hand-over of
     * {@link BridgeThreadState#releaseIfParked}, so nothing is taken from a
     * thread that uses it, and a thread that grows a buffer later is watched
     * (and a sweeper started) as always.
     */
    static void drain() {
        synchronized (LOCK) {
            Thread sweeper = thread;
            if (sweeper == null) {
                return;
            }
            draining = true;
            drainUntil = System.nanoTime() + DRAIN_NANOS;
            // Out of its sleep: the pass runs now.
            sweeper.interrupt();
        }
    }

    /** Whether a sweeper thread is running (tests). */
    static boolean running() {
        synchronized (LOCK) {
            return thread != null;
        }
    }

    /** Watched thread states (tests). */
    static int watchedCount() {
        synchronized (LOCK) {
            return ENTRIES.size();
        }
    }

    private static Thread start() {
        try {
            // No inherited thread-locals, and not the starting (request)
            // thread's context class loader: the thread may outlive both.
            Thread sweeper = new Thread(null, DirectIdleSweep::run, THREAD_NAME, 0, false);
            sweeper.setDaemon(true);
            sweeper.setPriority(Thread.MIN_PRIORITY);
            sweeper.setContextClassLoader(DirectIdleSweep.class.getClassLoader());
            sweeper.start();
            return sweeper;
        } catch (RuntimeException | OutOfMemoryError cannotStart) {
            // No thread to spare ("unable to create native thread") or not
            // permitted: the buffers stay with their threads, as before.
            return null;
        }
    }

    private static void run() {
        boolean ended = false;
        try {
            for (;;) {
                boolean drain;
                synchronized (LOCK) {
                    drain = draining;
                }
                try {
                    Thread.sleep(drain ? DRAIN_INTERVAL_MILLIS : INTERVAL_MILLIS);
                } catch (InterruptedException ignored) {
                    // drain() (nobody else owns this thread): sweep now.
                }
                try {
                    long now = System.nanoTime();
                    synchronized (LOCK) {
                        if (draining && now - drainUntil >= 0) {
                            draining = false;
                        }
                        drain = draining;
                    }
                    pass(now, drain);
                } catch (Throwable bestEffort) {
                    // Releasing is optional; try again at the next pass. An
                    // Error (out of memory) must not end this thread either:
                    // the watched threads only start a sweeper when they are
                    // first watched, so nothing would replace it.
                }
                synchronized (LOCK) {
                    if (ENTRIES.isEmpty()) {
                        thread = null;
                        draining = false;
                        ended = true;
                        return;
                    }
                }
            }
        } finally {
            if (!ended) {
                // Dying of an Error: let the next park start a new sweeper.
                synchronized (LOCK) {
                    if (thread == Thread.currentThread()) {
                        thread = null;
                        draining = false;
                    }
                }
            }
        }
    }

    /**
     * One pass at time {@code now} ({@link System#nanoTime}; a test seam):
     * release the grown buffers of every watched thread whose park stamp did
     * not change for its idle period.
     *
     * @return the direct buffer capacity released by this pass, in bytes
     */
    static long pass(long now) {
        return pass(now, false);
    }

    /**
     * {@link #pass(long)}; with {@code releaseNow} ({@link #drain()}) every
     * parked pair is released whatever its idle time, and the back-off
     * bookkeeping is left alone.
     */
    static long pass(long now, boolean releaseNow) {
        synchronized (PASS) {
            Entry[] snapshot;
            synchronized (LOCK) {
                snapshot = ENTRIES.toArray(new Entry[0]);
            }
            long released = 0;
            for (Entry entry : snapshot) {
                BridgeThreadState state = entry.get();
                if (state == null) {
                    // The thread ended (or cleared its state): its buffers went with it.
                    forget(entry);
                    continue;
                }
                long stamp = state.parkedStampForSweep();
                if (stamp <= 0) {
                    // Dispatching right now (or being swept by an earlier pass).
                    entry.seenStamp = 0;
                    continue;
                }
                if (releaseNow) {
                    long freed = state.releaseIfParked(stamp);
                    entry.seenStamp = 0;
                    released += Math.max(0, freed);
                    continue;
                }
                if (stamp != entry.seenStamp) {
                    entry.seenStamp = stamp;
                    entry.seenAt = now;
                    continue;
                }
                if (now - entry.seenAt < IDLE_NANOS << entry.backoffShift) {
                    continue;
                }
                long freed = state.releaseIfParked(stamp);
                entry.seenStamp = 0;
                if (freed < 0) {
                    // The owner came back between the read and the claim.
                    continue;
                }
                if (entry.swept && now - entry.sweptAt < (IDLE_NANOS << entry.backoffShift) * REGROW_PERIODS) {
                    // Swept, regrown and idle again within a few periods: the
                    // buffer is still needed now and then.
                    if (entry.backoffShift < MAX_BACKOFF_SHIFT) {
                        entry.backoffShift++;
                    }
                } else if (entry.backoffShift > 0) {
                    entry.backoffShift--;
                }
                entry.swept = true;
                entry.sweptAt = now;
                released += freed;
            }
            if (released != 0) {
                RELEASED_BYTES.addAndGet(released);
            }
            return released;
        }
    }
}
