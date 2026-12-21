package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.function.IntFunction;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * The pooled DIRECT buffers must not be replaced per large response: a
 * replaced direct buffer is freed only by GC, and the proxy allocates too
 * little heap to trigger one, so a thrashing shrink policy piles up dead
 * off-heap memory until {@code MaxDirectMemorySize}. Covers the quiet-period
 * decay ({@link BridgeThreadState.Decay}), its back-off, the floor spares and
 * the direct-memory {@code OutOfMemoryError} paths.
 */
class DirectPoolChurnTest {
    private static final int KIB = 1024;
    private static final int LARGE = 100 * KIB;
    private static final long SECOND = TimeUnit.SECONDS.toNanos(1);

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    /** Stands in for the resumable native dispatch and its overflow stash. */
    static final class FakeNative implements VesperaDirectBufferPool.DirectDispatcher, DirectStash.Ops {
        int responseLen;
        int dispatches;
        int fetches;
        int discards;
        int streams;
        boolean expired;

        @Override
        public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
            dispatches++;
            if (responseLen <= out.capacity()) {
                return responseLen;
            }
            // The overflow handle: token + flags.
            out.putLong(0, 42L);
            out.put(8, (byte) DirectStash.FLAG_EXACT);
            return -responseLen;
        }

        @Override
        public int fetch(long token, ByteBuffer out) {
            fetches++;
            if (expired) {
                return Integer.MIN_VALUE;
            }
            return responseLen <= out.capacity() ? responseLen : -responseLen;
        }

        @Override
        public void stream(long token, Consumer<byte[]> headerConsumer, OutputStream out) {
            streams++;
        }

        @Override
        public void discard(long token) {
            discards++;
        }
    }

    /** Counts (and can fail) this thread's direct allocations. */
    static final class CountingAllocator implements IntFunction<ByteBuffer> {
        final List<Integer> sizes = new ArrayList<>();
        int failAbove = Integer.MAX_VALUE;

        @Override
        public ByteBuffer apply(int capacity) {
            if (capacity > failAbove) {
                throw new OutOfMemoryError("Cannot reserve " + capacity + " bytes of direct buffer memory");
            }
            sizes.add(capacity);
            return ByteBuffer.allocateDirect(capacity);
        }
    }

    private final long[] now = {0};
    private final CountingAllocator allocator = new CountingAllocator();
    private final FakeNative fake = new FakeNative();

    private ByteBuffer[] freshPool() {
        BridgeThreadState.clear();
        BridgeThreadState state = BridgeThreadState.current();
        state.clock = () -> now[0];
        state.directAllocator = allocator;
        return VesperaDirectBufferPool.directPoolForTest();
    }

    private int dispatch(ByteBuffer[] pool, int responseLen) {
        fake.responseLen = responseLen;
        return VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true).remaining();
    }

    @Test
    void oneLargeResponseAmongEightSmallOnesAllocatesItsBufferOnce() {
        ByteBuffer[] pool = freshPool();
        assertEquals(24 * KIB, VesperaDirectBufferPool.retainedBytesForBench(), "8 KiB request + 16 KiB response");
        for (int cycle = 0; cycle < 100; cycle++) {
            assertEquals(LARGE, dispatch(pool, LARGE));
            for (int i = 0; i < 8; i++) {
                // A second per dispatch: 15 minutes in all, far past any quiet period.
                now[0] += SECOND;
                assertEquals(KIB, dispatch(pool, KIB));
            }
        }
        assertEquals(List.of(VesperaDirectBufferPool.DIRECT_REQUEST_FLOOR,
                VesperaDirectBufferPool.DIRECT_RESPONSE_FLOOR, 128 * KIB), allocator.sizes,
                "the two floors, then ONE grown response buffer for 100 large responses");
        assertEquals(1, fake.fetches, "only the first large response paid the stash round trip");
        assertEquals(128 * KIB, pool[1].capacity());
        // The steady state of this mix: the grown response buffer stays, with
        // the 16 KiB floor buffer kept as the spare a later shrink reuses.
        assertEquals((8 + 128 + 16) * KIB, VesperaDirectBufferPool.retainedBytesForBench());
    }

    @Test
    void aGrownBufferShrinksOnlyAfterAQuietPeriodOfTimeAndUses() {
        ByteBuffer[] pool = freshPool();
        ByteBuffer floor = pool[1];
        dispatch(pool, LARGE);
        ByteBuffer grown = pool[1];
        assertNotSame(floor, grown);

        // Time alone is not enough: too few uses.
        dispatch(pool, KIB);
        now[0] += 10 * 60 * SECOND;
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES - 2; i++) {
            dispatch(pool, KIB);
        }
        assertSame(grown, pool[1], "63 small uses: kept, however long they took");

        // Uses alone are not enough either: a larger use restarts the period...
        dispatch(pool, LARGE);
        for (int i = 0; i < 10 * BridgeThreadState.DECAY_DISPATCHES; i++) {
            dispatch(pool, 2 * KIB);
        }
        assertSame(grown, pool[1], "640 small uses within the same instant: kept");
        now[0] += 29 * SECOND;
        for (int i = 0; i < 2 * BridgeThreadState.DECAY_DISPATCHES; i++) {
            dispatch(pool, KIB);
        }
        assertSame(grown, pool[1], "29 s quiet: kept");

        // ...and both together shrink it, to the floor spare: no allocation.
        now[0] += 2 * SECOND;
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES; i++) {
            dispatch(pool, KIB);
        }
        assertSame(floor, pool[1], "shrunk back to the spare floor buffer");
        assertEquals(3, allocator.sizes.size(), "no allocation for the shrink");
    }

    @Test
    void aShrinkThatIsRegrownBacksOffAndOneThatHeldRecovers() {
        BridgeThreadState.Decay decay = new BridgeThreadState.Decay();
        int floor = 16 * KIB;
        int grown = 128 * KIB;
        assertEquals(BridgeThreadState.Decay.QUIET_NANOS, decay.quietNanosForTest());
        long quiet = BridgeThreadState.Decay.QUIET_NANOS;
        for (int round = 1; round <= 6; round++) {
            // Quiet for the current period: shrinks...
            assertEquals(floor, quietPeriod(decay, grown, floor, decay.quietNanosForTest()));
            // ...and then the buffer is needed again.
            assertEquals(grown, decay.observe(grown, 100 * KIB, floor, Integer.MAX_VALUE, () -> now[0]));
            quiet = Math.min(quiet * 2, BridgeThreadState.Decay.QUIET_NANOS
                    << BridgeThreadState.Decay.MAX_BACKOFF_SHIFT);
            assertEquals(quiet, decay.quietNanosForTest(), "round " + round);
        }
        assertEquals(TimeUnit.MINUTES.toNanos(8), decay.quietNanosForTest(), "capped at 8 min");
        // Shorter than the backed-off period: kept.
        assertEquals(grown, quietPeriod(decay, grown, floor, TimeUnit.MINUTES.toNanos(7)));

        // Two shrinks in a row without a regrow between them: the first one held.
        assertEquals(64 * KIB, quietPeriod(decay, grown, 60 * KIB / 2, floor, TimeUnit.MINUTES.toNanos(8)));
        assertEquals(floor, quietPeriod(decay, 64 * KIB, KIB, floor, TimeUnit.MINUTES.toNanos(8)));
        assertEquals(TimeUnit.MINUTES.toNanos(4), decay.quietNanosForTest(), "halved again");
    }

    private int quietPeriod(BridgeThreadState.Decay decay, int capacity, int floor, long nanos) {
        return quietPeriod(decay, capacity, KIB, floor, nanos);
    }

    /** One quiet period of {@code nanos}: enough small uses, the last ones after the time passed. */
    private int quietPeriod(BridgeThreadState.Decay decay, int capacity, int used, int floor, long nanos) {
        int result = capacity;
        // A larger use first, so the period starts here.
        decay.observe(capacity, capacity, floor, Integer.MAX_VALUE, () -> now[0]);
        decay.observe(capacity, used, floor, Integer.MAX_VALUE, () -> now[0]);
        now[0] += nanos;
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES && result == capacity; i++) {
            result = decay.observe(capacity, used, floor, Integer.MAX_VALUE, () -> now[0]);
        }
        return result;
    }

    @Test
    void aFetchThatCannotAllocateKeepsTheStashedResponseForStreaming() {
        ByteBuffer[] pool = freshPool();
        allocator.failAbove = 64 * KIB;
        fake.responseLen = LARGE;
        StashedOverflowException stashed = assertThrows(StashedOverflowException.class,
                () -> VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true));
        assertEquals(0, fake.discards, "the finished response is still held natively");
        assertEquals(0, fake.fetches);
        assertFalse(stashed.eventStream());
        stashed.streamTo(header -> {}, OutputStream.nullOutputStream());
        assertEquals(1, fake.streams, "delivered through heap chunks instead");
        assertEquals(VesperaDirectBufferPool.DIRECT_RESPONSE_FLOOR, pool[1].capacity(), "pool unchanged");

        // A caller that cannot stream (the public pooled API): released, the Error stands.
        OutOfMemoryError error = assertThrows(OutOfMemoryError.class,
                () -> VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, false));
        assertTrue(error.getMessage().contains("direct buffer memory"), error.getMessage());
        assertEquals(1, fake.discards);
    }

    @Test
    void anExpiredStashEntryIsReportedAsALostResponse() {
        ByteBuffer[] pool = freshPool();
        fake.expired = true;
        fake.responseLen = LARGE;
        VesperaDirectBufferPool.ResponseLostException lost = assertThrows(
                VesperaDirectBufferPool.ResponseLostException.class,
                () -> VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true));
        assertTrue(lost.getMessage().contains("expired"), lost.getMessage());
        assertEquals(1, fake.discards);
    }

    @Test
    void aShrinkThatCannotAllocateKeepsTheGrownBuffer() {
        ByteBuffer[] pool = freshPool();
        dispatch(pool, 1024 * KIB);
        ByteBuffer grown = pool[1];
        // Quiet uses of 40 KiB: the target is 128 KiB, not the floor spare.
        dispatch(pool, 40 * KIB);
        now[0] += 60 * SECOND;
        allocator.failAbove = 0;
        for (int i = 0; i < 2 * BridgeThreadState.DECAY_DISPATCHES; i++) {
            assertEquals(40 * KIB, dispatch(pool, 40 * KIB));
        }
        assertSame(grown, pool[1], "shrinking is optional under direct-memory pressure");
        allocator.failAbove = Integer.MAX_VALUE;
    }

    @Test
    void aStashlessRerunThatCannotAllocateSurfacesAsAnOverflowTheCallerStreams() {
        ByteBuffer[] pool = freshPool();
        allocator.failAbove = 64 * KIB;
        fake.responseLen = LARGE;
        // No stash: the legacy re-dispatch needs a grown buffer first.
        VesperaBridge.BufferTooSmallException overflow = assertThrows(
                VesperaBridge.BufferTooSmallException.class,
                () -> VesperaDirectBufferPool.dispatchViaPool(pool, 64, true, fake));
        assertEquals(LARGE, overflow.requiredSize());
        assertEquals(1, overflow.getSuppressed().length);
        assertEquals(1, fake.dispatches, "not re-run");
    }

    @Test
    void theHeapFallbackOfTheProxyHandsOutItsArrayAndNeedsNoBodyScratch() throws Exception {
        BridgeThreadState.clear();
        byte[] wire = "wire-response".getBytes(StandardCharsets.UTF_8);
        ByteBuffer response = VesperaDirectBufferPool.dispatchProxyPooled(
                null, null, "GET", "/a", null, sink -> {}, null, false, true,
                request -> wire, fake, fake, true);
        assertTrue(response.hasArray(), "written from the array, no read-only view copy");
        assertSame(wire, response.array());
        java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
        response.position(5);
        VesperaDirectBufferPool.writeDirectBody(response, out, null);
        assertEquals("response", out.toString(StandardCharsets.UTF_8));
        // A direct body without a state (a virtual thread) copies through a scratch of its own.
        ByteBuffer direct = ByteBuffer.allocateDirect(40 * KIB);
        java.io.ByteArrayOutputStream copied = new java.io.ByteArrayOutputStream();
        VesperaDirectBufferPool.writeDirectBody(direct, copied, null);
        assertEquals(40 * KIB, copied.size());
        BridgeThreadState state = BridgeThreadState.peek();
        assertTrue(state == null || state.bodyScratch == null, "no per-thread body scratch was created");
        // The public pooled API still returns a read-only view.
        assertTrue(VesperaDirectBufferPool.dispatchDirectPooled(
                null, "GET", "/a", null, (VesperaBridge.HeaderSource) sink -> {}, null, false, true,
                request -> wire).isReadOnly());
    }

    /**
     * The traffic mix that used to exhaust direct memory, in a JVM that cannot
     * free dead direct buffers on demand ({@code -XX:+DisableExplicitGC}) and
     * has room for only a few hundred of them.
     */
    @Test
    void thousandsOfMixedCyclesFitASmallDirectMemoryLimitWithoutExplicitGc() throws Exception {
        Path root = Files.createTempDirectory("vespera-direct-churn-");
        try {
            Path argFile = root.resolve("java.args");
            Path outputFile = root.resolve("child.out");
            // An argument file: the test classpath can exceed the Windows command-line limit.
            Files.writeString(argFile, "-cp\n\"" + System.getProperty("java.class.path")
                    .replace('\\', '/') + "\"\n");
            String java = Paths.get(System.getProperty("java.home"), "bin", "java").toString();
            Process child = new ProcessBuilder(List.of(java, "@" + argFile,
                    "-XX:MaxDirectMemorySize=32m", "-XX:+DisableExplicitGC",
                    // A young generation the run never fills: no GC comes to the rescue.
                    "-Xms256m", "-Xmx256m", "-Xmn128m",
                    DirectPoolChurnTest.class.getName(), "5000"))
                    .redirectErrorStream(true)
                    .redirectOutput(outputFile.toFile())
                    .start();
            if (!child.waitFor(120, TimeUnit.SECONDS)) {
                child.destroyForcibly().waitFor();
                fail("child JVM timed out: " + Files.readString(outputFile, StandardCharsets.UTF_8));
            }
            String output = Files.readString(outputFile, StandardCharsets.UTF_8);
            assertEquals(0, child.exitValue(), output);
            assertTrue(output.contains("CYCLES=5000 "), output);
            assertTrue(output.contains(" GCS=0"), "no collection freed anything: " + output);
        } finally {
            try (var files = Files.walk(root)) {
                files.sorted(java.util.Comparator.reverseOrder()).forEach(p -> p.toFile().delete());
            }
        }
    }

    /** Child JVM of {@link #thousandsOfMixedCyclesFitASmallDirectMemoryLimitWithoutExplicitGc}. */
    public static void main(String[] args) {
        int cycles = Integer.parseInt(args[0]);
        FakeNative fake = new FakeNative();
        ByteBuffer[] pool = VesperaDirectBufferPool.directPoolForTest();
        long sum = 0;
        for (int cycle = 0; cycle < cycles; cycle++) {
            fake.responseLen = LARGE;
            sum += VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true).remaining();
            fake.responseLen = KIB;
            for (int i = 0; i < 8; i++) {
                sum += VesperaDirectBufferPool.dispatchViaPool(pool, 64, false, fake, fake, true).remaining();
            }
        }
        long gcs = 0;
        for (java.lang.management.GarbageCollectorMXBean gc
                : java.lang.management.ManagementFactory.getGarbageCollectorMXBeans()) {
            gcs += Math.max(0, gc.getCollectionCount());
        }
        System.out.println("CYCLES=" + cycles + " BYTES=" + sum + " FETCHES=" + fake.fetches + " GCS=" + gcs);
    }
}
