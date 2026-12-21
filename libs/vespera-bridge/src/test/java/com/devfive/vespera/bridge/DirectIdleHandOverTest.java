package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.nio.ByteBuffer;
import java.util.IdentityHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * The transitions of the lease / park hand-over ({@link BridgeThreadState})
 * that {@link DirectIdleReleaseTest} does not pin down: the native addresses
 * cached next to the pooled buffers under a sweeper that claims every park,
 * an owner that comes back while a sweep is in progress, the paths that take
 * the buffers and fail before they dispatch, a thread that ends, and the
 * sweeper's shutdown.
 */
class DirectIdleHandOverTest {
    private static final int KIB = 1024;
    private static final int LARGE = 100 * KIB;

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    /** Grow this thread's response buffer through one overflowing dispatch; returns the pool. */
    private static ByteBuffer[] grownPool() {
        BridgeThreadState.clear();
        ByteBuffer[] pool = VesperaDirectBufferPool.directPoolForTest();
        int[] calls = {0};
        VesperaDirectBufferPool.dispatchViaPool(pool, 64, true, (in, inLen, out) -> calls[0]++ == 0 ? -LARGE : KIB);
        assertTrue(pool[1].capacity() >= LARGE);
        return pool;
    }

    /**
     * The cached native addresses are what the natives write through, so the
     * one handed out for a buffer must be that buffer's, never {@code 0} (a
     * cache the sweeper is clearing) and never another buffer's (a cache the
     * sweeper cleared and the owner refilled half-way). One thread dispatches
     * with the address-taking dispatcher while another claims every park.
     */
    @Test
    void aCachedAddressIsAlwaysThatOfTheBufferItIsUsedWith() throws Exception {
        AtomicBoolean stop = new AtomicBoolean();
        AtomicReference<BridgeThreadState> shared = new AtomicReference<>();
        AtomicReference<Throwable> failure = new AtomicReference<>();
        AtomicLong dispatches = new AtomicLong();
        AtomicLong fetches = new AtomicLong();
        CountDownLatch ready = new CountDownLatch(1);
        Thread owner = new Thread(() -> {
            try {
                ByteBuffer[] pool = VesperaDirectBufferPool.directPoolForTest();
                BridgeThreadState state = BridgeThreadState.peek();
                ByteBuffer big = ByteBuffer.allocateDirect(128 * KIB);
                state.directAllocator = capacity -> big;
                // A "native address" per buffer object, resolved like address0: once per buffer.
                IdentityHashMap<ByteBuffer, Long> addresses = new IdentityHashMap<>();
                state.addressResolver = buffer -> addresses.computeIfAbsent(buffer, b -> 0x1000L * (addresses.size() + 1));
                VesperaDirectBufferPool.DirectDispatcher dispatcher = new VesperaDirectBufferPool.DirectDispatcher() {
                    @Override
                    public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
                        throw new AssertionError("the pooled dispatch passes its state");
                    }

                    @Override
                    public int dispatch(BridgeThreadState s, ByteBuffer in, int inLen, ByteBuffer out) {
                        check(s.requestAddress(in), addresses.get(in), "request");
                        check(s.responseAddress(out), addresses.get(out), "response");
                        if (out.capacity() < LARGE) {
                            out.putLong(0, 42L);
                            out.put(8, (byte) DirectStash.FLAG_EXACT);
                            return -LARGE;
                        }
                        return LARGE;
                    }
                };
                DirectStash.Ops stash = new DirectStash.Ops() {
                    @Override
                    public int fetch(long token, ByteBuffer out) {
                        throw new AssertionError("the pooled fetch passes its state");
                    }

                    @Override
                    public int fetch(BridgeThreadState s, long token, ByteBuffer out) {
                        check(s.responseAddress(out), addresses.get(out), "fetch");
                        fetches.incrementAndGet();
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
                shared.set(state);
                ready.countDown();
                while (!stop.get()) {
                    ByteBuffer[] p = VesperaDirectBufferPool.directPoolForTest();
                    if (p != pool) {
                        throw new AssertionError("pool array replaced");
                    }
                    VesperaDirectBufferPool.dispatchViaPool(p, 64, false, dispatcher, stash, true);
                    dispatches.incrementAndGet();
                }
            } catch (Throwable t) {
                failure.compareAndSet(null, t);
            } finally {
                ready.countDown();
                BridgeThreadState.clear();
            }
        }, "hand-over-address-owner");
        owner.start();
        assertTrue(ready.await(10, TimeUnit.SECONDS));
        BridgeThreadState state = shared.get();
        long sweeps = 0;
        long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(1500);
        while (state != null && System.nanoTime() < deadline && failure.get() == null) {
            long stamp = state.parkedStampForSweep();
            if (stamp > 0 && state.releaseIfParked(stamp) >= 0) {
                sweeps++;
            }
        }
        stop.set(true);
        owner.join(TimeUnit.SECONDS.toMillis(10));
        assertFalse(owner.isAlive());
        if (failure.get() != null) {
            throw new AssertionError("after " + dispatches + " dispatches / " + sweeps + " sweeps", failure.get());
        }
        assertTrue(dispatches.get() > 1000, "dispatches: " + dispatches);
        assertTrue(sweeps > 100, "sweeps: " + sweeps);
        assertTrue(fetches.get() > 100, "every sweep makes the next large response a stash fetch: " + fetches);
    }

    private static void check(long handedOut, Long resolved, String which) {
        if (resolved == null || handedOut != resolved) {
            throw new AssertionError(which + " address " + Long.toHexString(handedOut)
                    + " is not the buffer's (" + (resolved == null ? "unresolved" : Long.toHexString(resolved)) + ")");
        }
    }

    /**
     * Deterministic: the sweeper has claimed a park and is inside its swap
     * (stopped there by holding the registry lock it needs to finish). The
     * owner, starting a dispatch now, must wait for the whole swap and then
     * see the floor buffers, never the buffer being taken away.
     */
    @Test
    void anOwnerThatComesBackDuringASweepWaitsForTheWholeSwap() throws Exception {
        Field lockField = DirectIdleSweep.class.getDeclaredField("LOCK");
        lockField.setAccessible(true);
        Object registryLock = lockField.get(null);

        AtomicReference<BridgeThreadState> shared = new AtomicReference<>();
        AtomicReference<ByteBuffer[]> poolRef = new AtomicReference<>();
        AtomicReference<ByteBuffer> usedByDispatch = new AtomicReference<>();
        AtomicReference<Throwable> failure = new AtomicReference<>();
        CountDownLatch grown = new CountDownLatch(1);
        CountDownLatch go = new CountDownLatch(1);
        Thread owner = new Thread(() -> {
            try {
                ByteBuffer[] pool = grownPool();
                poolRef.set(pool);
                shared.set(BridgeThreadState.peek());
                grown.countDown();
                go.await();
                VesperaDirectBufferPool.dispatchViaPool(VesperaDirectBufferPool.directPoolForTest(), 64, false,
                        (in, inLen, out) -> {
                            usedByDispatch.set(out);
                            return KIB;
                        });
            } catch (Throwable t) {
                failure.compareAndSet(null, t);
            } finally {
                grown.countDown();
                BridgeThreadState.clear();
            }
        }, "hand-over-owner");
        owner.start();
        assertTrue(grown.await(10, TimeUnit.SECONDS));
        BridgeThreadState state = shared.get();
        ByteBuffer grownBuffer = poolRef.get()[1];
        long stamp = state.parkedStampForSweep();
        assertTrue(stamp > 0);

        AtomicLong released = new AtomicLong(Long.MIN_VALUE);
        Thread sweeper;
        synchronized (registryLock) {
            sweeper = new Thread(() -> released.set(state.releaseIfParked(stamp)), "hand-over-sweeper");
            sweeper.start();
            // The sweeper swaps, then blocks on the registry lock, still holding the claim.
            awaitState(sweeper, Thread.State.BLOCKED);
            assertEquals(-1L, state.parkedStampForSweep(), "claimed: the gate says SWEEPING");
            go.countDown();
            // The owner's lease loses the compare-and-set and waits for the sweeper's monitor.
            awaitState(owner, Thread.State.BLOCKED);
            assertSame(null, usedByDispatch.get(), "no dispatch while the swap is in progress");
        }
        sweeper.join(TimeUnit.SECONDS.toMillis(10));
        owner.join(TimeUnit.SECONDS.toMillis(10));
        assertFalse(sweeper.isAlive());
        assertFalse(owner.isAlive());
        if (failure.get() != null) {
            throw new AssertionError(failure.get());
        }
        assertTrue(released.get() > 0, "the sweep released the grown buffer: " + released);
        assertNotSame(grownBuffer, usedByDispatch.get(), "the dispatch ran on the floor buffer, after the swap");
        assertEquals(VesperaDirectBufferPool.DIRECT_RESPONSE_FLOOR, usedByDispatch.get().capacity());
    }

    private static void awaitState(Thread thread, Thread.State wanted) throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        while (thread.getState() != wanted) {
            assertTrue(System.nanoTime() < deadline, thread.getName() + " is " + thread.getState());
            Thread.sleep(1);
        }
    }

    /**
     * Taking the buffers and then failing before the dispatch (the request
     * buffer cannot grow) must hand them over like a finished dispatch: the
     * thread would otherwise keep them leased, out of the sweeper's reach.
     */
    @Test
    void aFailedEncodeDoesNotLeaveTheBuffersLeased() {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        grownPool();
        BridgeThreadState state = BridgeThreadState.peek();
        long parked = state.parkedStampForSweep();
        assertTrue(parked > 0);
        state.directAllocator = capacity -> {
            throw new OutOfMemoryError("Direct buffer memory (test)");
        };
        byte[] wire = new byte[200 * KIB];
        assertThrows(OutOfMemoryError.class,
                () -> VesperaDirectBufferPool.dispatchDirectPooled(wire, false, false, w -> w));
        long after = state.parkedStampForSweep();
        assertTrue(after > parked, "parked again (a new stamp), not left leased: " + after);

        // The Map-header entry point, and the proxy's.
        assertThrows(OutOfMemoryError.class, () -> VesperaDirectBufferPool.dispatchDirectPooled(
                null, "POST", "/x", "", java.util.Map.of(), wire, false, () -> false, w -> w));
        assertTrue(state.parkedStampForSweep() > after);
        after = state.parkedStampForSweep();
        assertThrows(OutOfMemoryError.class, () -> VesperaDirectBufferPool.dispatchDirectPooledForBench(
                state, null, "POST", "/x", "", sink -> { }, wire, false, (in, inLen, out) -> KIB));
        assertTrue(state.parkedStampForSweep() > after);

        // The sweeper can therefore still take the grown response buffer.
        assertTrue(state.releaseIfParked(state.parkedStampForSweep()) > 0);
    }

    /** A failure inside a nested dispatch's encode leaves the buffers with the outer dispatch. */
    @Test
    void aFailedNestedEncodeDoesNotHandOverTheCallersBuffers() {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        ByteBuffer[] pool = grownPool();
        BridgeThreadState state = BridgeThreadState.peek();
        long[] inside = {-2};
        VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, (in, inLen, out) -> {
            state.directAllocator = capacity -> {
                throw new OutOfMemoryError("Direct buffer memory (test)");
            };
            assertThrows(OutOfMemoryError.class, () -> VesperaDirectBufferPool.dispatchDirectPooled(
                    new byte[200 * KIB], false, false, w -> w));
            inside[0] = state.parkedStampForSweep();
            return KIB;
        });
        assertEquals(0, inside[0], "still leased by the outer dispatch");
        assertTrue(state.parkedStampForSweep() > 0, "parked once the outer dispatch ended");
    }

    /** The registry holds states weakly: a thread that ends takes its entry (and its buffers) with it. */
    @Test
    void aThreadThatEndsIsForgotten() throws Exception {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        int before = DirectIdleSweep.watchedCount();
        Thread worker = new Thread(DirectIdleHandOverTest::grownPool, "hand-over-short-lived");
        worker.start();
        worker.join(TimeUnit.SECONDS.toMillis(10));
        assertFalse(worker.isAlive());
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20);
        while (DirectIdleSweep.watchedCount() > before) {
            assertTrue(System.nanoTime() < deadline, "the dead thread's entry is still watched");
            System.gc();
            Thread.sleep(20);
            // Far in the past: nothing is idle long enough, only dead entries go.
            DirectIdleSweep.pass(System.nanoTime() - TimeUnit.DAYS.toNanos(365));
        }
    }

    /**
     * {@link DirectIdleSweep#drain()} (the last Spring context closed, or the
     * runtime shut down): parked grown buffers go at once and the sweeper
     * thread ends, instead of lingering for an idle period.
     */
    @Test
    void drainReleasesParkedBuffersAtOnceAndEndsTheSweeper() throws Exception {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        // Other tests' threads may still be watched: their entries die with them.
        CountDownLatch parked = new CountDownLatch(1);
        CountDownLatch finish = new CountDownLatch(1);
        AtomicReference<ByteBuffer[]> poolRef = new AtomicReference<>();
        Thread idle = new Thread(() -> {
            poolRef.set(grownPool());
            parked.countDown();
            try {
                finish.await();
            } catch (InterruptedException ignored) {
                // ends
            }
        }, "hand-over-idle");
        idle.start();
        try {
            assertTrue(parked.await(10, TimeUnit.SECONDS));
            assertTrue(DirectIdleSweep.running(), "a parked grown buffer starts the sweeper");
            ByteBuffer[] pool = poolRef.get();
            assertTrue(pool[1].capacity() >= LARGE);

            DirectIdleSweep.drain();
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
            while (pool[1].capacity() != VesperaDirectBufferPool.DIRECT_RESPONSE_FLOOR) {
                assertTrue(System.nanoTime() < deadline, "the parked buffer was not released by the drain");
                Thread.sleep(5);
            }
            // Entries of threads other tests left behind go as they are collected.
            deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(30);
            while (DirectIdleSweep.running()) {
                assertTrue(System.nanoTime() < deadline,
                        "the sweeper still runs; watched: " + DirectIdleSweep.watchedCount());
                System.gc();
                DirectIdleSweep.drain();
                Thread.sleep(20);
            }
            assertEquals(0, DirectIdleSweep.watchedCount());
        } finally {
            finish.countDown();
            idle.join(TimeUnit.SECONDS.toMillis(10));
        }
        // A thread that grows a buffer afterwards is watched again, by a new sweeper.
        grownPool();
        assertTrue(DirectIdleSweep.running());
        assertTrue(BridgeThreadState.peek().watched());
        BridgeThreadState.peek().unwatch();
    }

    /** Without a sweeper thread a drain is a no-op. */
    @Test
    void drainWithoutASweeperDoesNothing() {
        DirectIdleSweep.drain();
        assertEquals(0, DirectIdleSweep.pass(System.nanoTime() - TimeUnit.DAYS.toNanos(365), false));
    }
}
