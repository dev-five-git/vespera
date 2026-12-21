package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.management.BufferPoolMXBean;
import java.lang.management.ManagementFactory;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * A thread that served a large response and then stopped dispatching must not
 * keep its grown direct buffers for good ({@link DirectIdleSweep}), and the
 * sweeper must never swap buffers under a thread that is using them
 * ({@link BridgeThreadState}'s lease / park hand-over).
 */
class DirectIdleReleaseTest {
    private static final int KIB = 1024;
    private static final int MIB = 1024 * KIB;
    private static final int LARGE = 100 * KIB;
    private static final long IDLE = DirectIdleSweep.IDLE_NANOS;

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    private final DirectPoolChurnTest.CountingAllocator allocator = new DirectPoolChurnTest.CountingAllocator();
    private final DirectPoolChurnTest.FakeNative fake = new DirectPoolChurnTest.FakeNative();

    private ByteBuffer[] freshPool() {
        BridgeThreadState.clear();
        BridgeThreadState.current().directAllocator = allocator;
        return VesperaDirectBufferPool.directPoolForTest();
    }

    private int dispatch(ByteBuffer[] pool, int responseLen) {
        fake.responseLen = responseLen;
        return VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true).remaining();
    }

    @Test
    void theDefaultIdlePeriodIsOneMinuteAndZeroTurnsTheSweeperOff() {
        assertTrue(DirectIdleSweep.ENABLED);
        assertEquals(TimeUnit.SECONDS.toNanos(60), IDLE);
        assertEquals(0, DirectIdleSweep.idleMillis(0));
        assertEquals(0, DirectIdleSweep.idleMillis(-5));
        assertEquals(100, DirectIdleSweep.idleMillis(1));
        assertEquals(TimeUnit.DAYS.toMillis(1), DirectIdleSweep.idleMillis(Long.MAX_VALUE));
        assertEquals(5_000, DirectIdleSweep.INTERVAL_MILLIS);
    }

    @Test
    void aThreadAtTheFloorsIsNeverWatched() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        for (int i = 0; i < 10; i++) {
            assertEquals(KIB, dispatch(pool, KIB));
        }
        assertFalse(state.watched(), "no grown buffer: nothing to hand over");
        assertTrue(state.parkedStampForSweep() == 0, "the gate was never written");
    }

    @Test
    void anIdleGrownBufferGoesBackToTheFloorSpareAfterTheIdlePeriod() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        ByteBuffer floor = pool[1];
        assertEquals(LARGE, dispatch(pool, LARGE));
        ByteBuffer grown = pool[1];
        assertNotSame(floor, grown);
        assertTrue(state.watched());
        long stamp = state.parkedStampForSweep();
        assertTrue(stamp > 0, "parked");

        long t0 = System.nanoTime();
        DirectIdleSweep.pass(t0);
        // (The background sweeper may have seen the stamp a moment earlier.)
        DirectIdleSweep.pass(t0 + IDLE / 2);
        assertSame(grown, pool[1], "half an idle period: kept");
        assertEquals(stamp, state.parkedStampForSweep());

        long before = DirectIdleSweep.releasedBytes();
        DirectIdleSweep.pass(t0 + IDLE + 1);
        assertSame(floor, pool[1], "idle for the whole period: back to the floor spare");
        assertEquals(128 * KIB - 16 * KIB, DirectIdleSweep.releasedBytes() - before);
        assertFalse(state.watched(), "nothing left to release");
        assertEquals(0, state.parkedStampForSweep());
        assertEquals(24 * KIB, VesperaDirectBufferPool.retainedBytesForBench());

        // The thread comes back: it works at the floor without allocating...
        assertEquals(KIB, dispatch(pool, KIB));
        assertEquals(3, allocator.sizes.size(), "two floors and the one grown buffer so far");
        // ...and grows again when it needs to.
        assertEquals(LARGE, dispatch(pool, LARGE));
        assertEquals(4, allocator.sizes.size());
        assertTrue(state.watched());
    }

    @Test
    void aThreadThatKeepsDispatchingIsNeverSwept() {
        ByteBuffer[] pool = freshPool();
        dispatch(pool, LARGE);
        ByteBuffer grown = pool[1];
        long t = System.nanoTime();
        for (int i = 0; i < 50; i++) {
            // Far more than an idle period between two looks, but a dispatch in between.
            t += 10 * IDLE;
            DirectIdleSweep.pass(t);
            dispatch(pool, LARGE);
        }
        assertSame(grown, pool[1]);
        assertEquals(3, allocator.sizes.size());
    }

    @Test
    void aGrownRequestBufferIsReleasedToo() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        ByteBuffer requestFloor = pool[0];
        // A 200 KiB request, a small response (returned as a read-only view).
        pool[0] = ByteBuffer.allocateDirect(256 * KIB);
        ByteBuffer view = VesperaDirectBufferPool.dispatchViaPool(pool, 200 * KIB, false, (in, inLen, out) -> KIB);
        assertTrue(state.watched(), "a grown request buffer alone is handed over");
        long t0 = System.nanoTime();
        DirectIdleSweep.pass(t0);
        DirectIdleSweep.pass(t0 + IDLE + 1);
        assertSame(requestFloor, pool[0]);
        assertEquals(KIB, view.remaining(), "the response view the caller holds is untouched");
    }

    @Test
    void aSweepThatIsRegrownSoonBacksOffAndOneThatHeldRecovers() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        long t = System.nanoTime();
        long period = IDLE;
        DirectIdleSweep.Entry entry = null;
        for (int round = 0; round <= DirectIdleSweep.MAX_BACKOFF_SHIFT + 1; round++) {
            dispatch(pool, LARGE);
            DirectIdleSweep.pass(t);
            t += period + 1;
            DirectIdleSweep.pass(t);
            assertEquals(16 * KIB, pool[1].capacity(), "round " + round + ": swept after " + period + " ns");
            if (entry == null) {
                entry = entryOf(state);
            }
            if (round > 0) {
                period = Math.min(period * 2, IDLE << DirectIdleSweep.MAX_BACKOFF_SHIFT);
            }
            assertEquals(period, entry.idleNanosForTest(), "round " + round);
        }
        assertEquals(TimeUnit.MINUTES.toNanos(16), entry.idleNanosForTest(), "capped at 16 min");

        // Regrown, but idle for less than the backed-off period: kept.
        dispatch(pool, LARGE);
        DirectIdleSweep.pass(t);
        DirectIdleSweep.pass(t + TimeUnit.MINUTES.toNanos(15));
        assertEquals(128 * KIB, pool[1].capacity());

        // A sweep long after the previous one: the earlier one held, halve again.
        t += DirectIdleSweep.REGROW_PERIODS * TimeUnit.MINUTES.toNanos(16) + 1;
        DirectIdleSweep.pass(t);
        assertEquals(16 * KIB, pool[1].capacity());
        assertEquals(TimeUnit.MINUTES.toNanos(8), entry.idleNanosForTest());
    }

    private static DirectIdleSweep.Entry entryOf(BridgeThreadState state) {
        try {
            java.lang.reflect.Field field = BridgeThreadState.class.getDeclaredField("sweepEntry");
            field.setAccessible(true);
            return (DirectIdleSweep.Entry) field.get(state);
        } catch (ReflectiveOperationException e) {
            throw new AssertionError(e);
        }
    }

    @Test
    void aBufferDecayedToTheFloorByItsOwnerIsNoLongerWatched() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        long[] now = {0};
        state.clock = () -> now[0];
        dispatch(pool, LARGE);
        assertTrue(state.watched());
        dispatch(pool, KIB);
        now[0] += TimeUnit.SECONDS.toNanos(31);
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES; i++) {
            dispatch(pool, KIB);
        }
        assertEquals(16 * KIB, pool[1].capacity(), "decayed by the owner");
        assertFalse(state.watched(), "the sweeper has nothing to wait for");
        assertEquals(0, state.parkedStampForSweep());
    }

    @Test
    void aNestedDispatchDoesNotHandOverTheBuffersOfItsCaller() {
        ByteBuffer[] pool = freshPool();
        BridgeThreadState state = BridgeThreadState.peek();
        dispatch(pool, LARGE);
        long[] stampInside = {-2};
        VesperaDirectBufferPool.DirectDispatcher nesting = (in, inLen, out) -> {
            // A dispatch from inside a dispatch (same thread, same buffers).
            VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, (i, l, o) -> KIB);
            stampInside[0] = state.parkedStampForSweep();
            return KIB;
        };
        VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, nesting);
        assertEquals(0, stampInside[0], "still leased while the outer dispatch runs");
        assertTrue(state.parkedStampForSweep() > 0, "parked once the outer dispatch ended");
    }

    /**
     * The hand-over under fire: one thread dispatches through its grown
     * buffers as fast as it can while another claims every park it sees (no
     * idle wait). A swap inside a dispatch would show as a response read from
     * another buffer than the one the dispatcher wrote.
     */
    @Test
    void aSweepNeverSwapsBuffersUnderADispatch() throws Exception {
        AtomicBoolean stop = new AtomicBoolean();
        AtomicReference<BridgeThreadState> shared = new AtomicReference<>();
        AtomicReference<Throwable> failure = new AtomicReference<>();
        AtomicLong dispatches = new AtomicLong();
        AtomicLong sweeps = new AtomicLong();
        CountDownLatch ready = new CountDownLatch(1);
        Thread owner = new Thread(() -> {
            try {
                ByteBuffer[] pool = VesperaDirectBufferPool.directPoolForTest();
                BridgeThreadState state = BridgeThreadState.peek();
                // Every sweep makes this thread grow again: hand the same two
                // big buffers out each time instead of piling up dead ones.
                ByteBuffer bigRequest = ByteBuffer.allocateDirect(64 * KIB);
                ByteBuffer bigResponse = ByteBuffer.allocateDirect(128 * KIB);
                state.directAllocator = capacity -> {
                    if (capacity != bigResponse.capacity()) {
                        throw new AssertionError("unexpected allocation of " + capacity);
                    }
                    return bigResponse;
                };
                shared.set(state);
                ready.countDown();
                long seq = 0;
                ByteBuffer[] seen = new ByteBuffer[2];
                long[] expect = new long[1];
                VesperaDirectBufferPool.DirectDispatcher dispatcher = (in, inLen, out) -> {
                    seen[0] = in;
                    seen[1] = out;
                    if (in.getLong(0) != expect[0]) {
                        throw new AssertionError("request buffer swapped after it was encoded");
                    }
                    if (out.capacity() < LARGE) {
                        out.putLong(0, 42L);
                        out.put(8, (byte) DirectStash.FLAG_EXACT);
                        return -LARGE;
                    }
                    out.putLong(16, expect[0]);
                    return LARGE;
                };
                DirectStash.Ops stash = new DirectStash.Ops() {
                    @Override
                    public int fetch(long token, ByteBuffer out) {
                        seen[1] = out;
                        out.putLong(16, expect[0]);
                        return LARGE;
                    }

                    @Override
                    public void stream(long token, java.util.function.Consumer<byte[]> header,
                            java.io.OutputStream out) {
                        throw new AssertionError("not streamed");
                    }

                    @Override
                    public void discard(long token) {
                        throw new AssertionError("not discarded");
                    }
                };
                while (!stop.get()) {
                    expect[0] = ++seq;
                    // What the pooled entry points do: lease through
                    // directPool, encode the request, dispatch.
                    ByteBuffer[] p = VesperaDirectBufferPool.directPoolForTest();
                    if (p != pool) {
                        throw new AssertionError("pool array replaced");
                    }
                    if (p[0].capacity() < 64 * KIB) {
                        p[0] = bigRequest;
                    }
                    p[0].putLong(0, seq);
                    Thread.onSpinWait();
                    ByteBuffer response = VesperaDirectBufferPool.dispatchViaPool(p, 64, false, dispatcher, stash, true);
                    if (response.remaining() != LARGE || response.getLong(16) != seq) {
                        throw new AssertionError("response read from a buffer the dispatch did not write");
                    }
                    dispatches.incrementAndGet();
                }
            } catch (Throwable t) {
                failure.compareAndSet(null, t);
            } finally {
                ready.countDown();
                BridgeThreadState.clear();
            }
        }, "idle-release-owner");
        owner.start();
        assertTrue(ready.await(10, TimeUnit.SECONDS));
        BridgeThreadState state = shared.get();
        long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(1500);
        while (System.nanoTime() < deadline && failure.get() == null) {
            long stamp = state.parkedStampForSweep();
            if (stamp > 0 && state.releaseIfParked(stamp) >= 0) {
                sweeps.incrementAndGet();
            }
        }
        stop.set(true);
        owner.join(TimeUnit.SECONDS.toMillis(10));
        assertFalse(owner.isAlive());
        if (failure.get() != null) {
            throw new AssertionError("after " + dispatches + " dispatches / " + sweeps + " sweeps", failure.get());
        }
        assertTrue(dispatches.get() > 1000, "dispatches: " + dispatches);
        assertTrue(sweeps.get() > 100, "sweeps: " + sweeps);
    }

    /**
     * The retention this guards against, measured on the JVM's direct buffer
     * pool: threads that each served one large response and then sit idle.
     */
    @Test
    void idleThreadsGiveTheirGrownBuffersBack() throws Exception {
        int threads = 16;
        int large = 3 * MIB; // grows the response buffer to 4 MiB
        BufferPoolMXBean direct = ManagementFactory.getPlatformMXBeans(BufferPoolMXBean.class).stream()
                .filter(pool -> "direct".equals(pool.getName())).findFirst().orElseThrow();
        collect(direct, Long.MAX_VALUE);
        long baseline = direct.getMemoryUsed();

        CountDownLatch served = new CountDownLatch(threads);
        CountDownLatch release = new CountDownLatch(1);
        List<Thread> workers = new ArrayList<>();
        AtomicReference<Throwable> failure = new AtomicReference<>();
        for (int i = 0; i < threads; i++) {
            Thread worker = new Thread(() -> {
                try {
                    DirectPoolChurnTest.FakeNative own = new DirectPoolChurnTest.FakeNative();
                    own.responseLen = large;
                    ByteBuffer[] pool = VesperaDirectBufferPool.directPoolForTest();
                    VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, own, own, true);
                    served.countDown();
                    // The idle worker of a fixed-size pool.
                    release.await();
                } catch (Throwable t) {
                    failure.compareAndSet(null, t);
                    served.countDown();
                }
            }, "idle-release-worker-" + i);
            worker.setDaemon(true);
            worker.start();
            workers.add(worker);
        }
        try {
            assertTrue(served.await(30, TimeUnit.SECONDS));
            assertNull(failure.get());
            // Before: nothing but the threads' own next dispatch releases it.
            collect(direct, Long.MAX_VALUE);
            long retained = direct.getMemoryUsed() - baseline;
            assertTrue(retained >= (long) threads * 4 * MIB,
                    "each idle thread pins its 4 MiB response buffer: " + retained);

            long t0 = System.nanoTime();
            DirectIdleSweep.pass(t0);
            long released = DirectIdleSweep.pass(t0 + IDLE + 1);
            assertTrue(released >= (long) threads * (4 * MIB - 16 * KIB), "released: " + released);
            long floors = (long) threads * 24 * KIB;
            collect(direct, baseline + floors + MIB);
            long after = direct.getMemoryUsed() - baseline;
            System.out.println("DirectIdleReleaseTest: threads=" + threads + " retainedIdleBytes=" + retained
                    + " afterSweepBytes=" + after);
            assertTrue(after <= floors + MIB, "after the sweep and a GC: " + after);
        } finally {
            release.countDown();
            for (Thread worker : workers) {
                worker.join(TimeUnit.SECONDS.toMillis(10));
            }
        }
    }

    /** Collect until the direct pool is at most {@code target} bytes (or a few rounds passed). */
    private static void collect(BufferPoolMXBean direct, long target) throws InterruptedException {
        for (int round = 0; round < 20; round++) {
            System.gc();
            Thread.sleep(50);
            if (round >= 2 && (target == Long.MAX_VALUE || direct.getMemoryUsed() <= target)) {
                return;
            }
        }
    }
}
