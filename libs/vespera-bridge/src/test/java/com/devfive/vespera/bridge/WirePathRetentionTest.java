package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;

import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * Per-thread retention (grow / decay / floors) of the {@link BridgeThreadState}
 * buffers, and the allocation-lean wire-path pieces: parsed
 * {@code content-length}, shared common values, the response's adopted header
 * record and the bridge's self-cancelling async future.
 */
class WirePathRetentionTest {

    @Test
    void decayKeepsFloorsShrinksAfterAQuietPeriodAndRoundsToTwiceTheHighWater() {
        long[] now = {0};
        java.util.function.LongSupplier clock = () -> now[0];
        long quiet = BridgeThreadState.Decay.QUIET_NANOS;
        int uses = BridgeThreadState.DECAY_DISPATCHES;
        BridgeThreadState.Decay decay = new BridgeThreadState.Decay();
        // At or below the floor nothing ever changes (and the clock is not read).
        for (int i = 0; i < 200; i++) {
            assertEquals(1024, decay.observe(1024, 1, 1024, Integer.MAX_VALUE, () -> {
                throw new AssertionError("the clock is only read above the floor");
            }));
        }
        // Small uses keep a grown buffer until the quiet period is over...
        for (int i = 0; i < uses - 1; i++) {
            assertEquals(64 * 1024, decay.observe(64 * 1024, 3000, 1024, Integer.MAX_VALUE, clock));
        }
        now[0] += quiet - 1;
        for (int i = 0; i < 4 * uses; i++) {
            assertEquals(64 * 1024, decay.observe(64 * 1024, 100, 1024, Integer.MAX_VALUE, clock));
        }
        // ...then it shrinks, at the next look at the clock (one per DECAY_DISPATCHES uses).
        now[0] += 1;
        int result = 64 * 1024;
        for (int i = 0; i < uses && result == 64 * 1024; i++) {
            result = decay.observe(64 * 1024, 100, 1024, Integer.MAX_VALUE, clock);
        }
        assertEquals(8 * 1024, result, "2 x 3000 -> 8 KiB");
        // A use above a quarter restarts the period.
        BridgeThreadState.Decay restarted = new BridgeThreadState.Decay();
        restarted.observe(64 * 1024, 1, 1024, Integer.MAX_VALUE, clock);
        now[0] += 10 * quiet;
        assertEquals(64 * 1024, restarted.observe(64 * 1024, 20_000, 1024, Integer.MAX_VALUE, clock));
        for (int i = 0; i < 4 * uses; i++) {
            assertEquals(64 * 1024, restarted.observe(64 * 1024, 1, 1024, Integer.MAX_VALUE, clock));
        }
        // Above the retain cap, uses up to the cap count as small, and the
        // shrink never ends above the cap.
        BridgeThreadState.Decay retained = new BridgeThreadState.Decay();
        retained.observe(8 << 20, 3 << 20, 16 * 1024, 4 << 20, clock);
        now[0] += quiet;
        result = 8 << 20;
        for (int i = 0; i < uses && result == 8 << 20; i++) {
            result = retained.observe(8 << 20, 3 << 20, 16 * 1024, 4 << 20, clock);
        }
        assertEquals(4 << 20, result);
        assertEquals(1 << 30, BridgeThreadState.Decay.powerOfTwoAtLeast(Long.MAX_VALUE));
        assertEquals(1, BridgeThreadState.Decay.powerOfTwoAtLeast(0));
    }

    @Test
    void encodeBufferGrowsThenDecaysBackOnThePlatformThread() {
        BridgeThreadState.clear();
        long[] now = {0};
        BridgeThreadState.current().clock = () -> now[0];
        StringBuilder big = new StringBuilder();
        while (big.length() < 6000) {
            big.append("cookie-value-");
        }
        Map<String, String> large = Map.of("cookie", big.toString());
        byte[] wire = VesperaWireCodec.encodeRequest(null, "GET", "/a", null, large, null);
        assertTrue(wire.length > 6000);
        assertEquals(8 * 1024, VesperaWireCodec.currentHeaderBufferCapacityForTest(), "grown to hold it");
        for (int i = 0; i < 2 * BridgeThreadState.DECAY_DISPATCHES; i++) {
            VesperaWireCodec.encodeRequest(null, "GET", "/a", null, Map.of("accept", "*/*"), null);
        }
        assertEquals(8 * 1024, VesperaWireCodec.currentHeaderBufferCapacityForTest(), "kept within the quiet period");
        now[0] += BridgeThreadState.Decay.QUIET_NANOS;
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES; i++) {
            VesperaWireCodec.encodeRequest(null, "GET", "/a", null, Map.of("accept", "*/*"), null);
        }
        assertEquals(256, VesperaWireCodec.currentHeaderBufferCapacityForTest(), "back to the floor");
        BridgeThreadState.clear();
    }

    /**
     * A shrink runs once the native call is over: the handler ran and its
     * response is complete, so nothing may fail there. It drops the buffer
     * (and so allocates nothing, nor keeps anything for a thread that stops);
     * the next use allocates the size it chose.
     */
    @Test
    void aShrinkAllocatesNothingBeforeTheNextUse() {
        BridgeThreadState.clear();
        long[] now = {0};
        BridgeThreadState state = BridgeThreadState.current();
        state.clock = () -> now[0];
        Map<String, String> small = Map.of("cookie", "c".repeat(600));
        VesperaWireCodec.encodeRequest(null, "GET", "/a", null, Map.of("cookie", "c".repeat(6000)), null);
        assertEquals(8 * 1024, state.header.capacity());
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES - 1; i++) {
            VesperaWireCodec.encodeRequest(null, "GET", "/a", null, small, null);
        }
        now[0] += BridgeThreadState.Decay.QUIET_NANOS;
        VesperaWireCodec.encodeRequest(null, "GET", "/a", null, small, null);
        assertNull(state.header, "shrunk: dropped, not replaced");
        VesperaWireCodec.encodeRequest(null, "GET", "/a", null, small, null);
        assertEquals(2 * 1024, state.header.capacity(), "twice the 650 bytes the quiet period needed, rounded up");

        VesperaWireCodec.encodeRequest(null, "GET", "/a", null, Map.of("cookie", "c".repeat(40_000)), null);
        assertNull(state.header, "a buffer beyond the retained size is dropped after its one use");

        int floor = WireHeaderStringSupport.SCRATCH_FLOOR;
        state.releaseScratch(state.acquireScratch(6000, floor), 6000, floor);
        assertEquals(8 * 1024, state.scratch.length);
        for (int i = 0; i < BridgeThreadState.DECAY_DISPATCHES - 1; i++) {
            state.releaseScratch(state.acquireScratch(600, floor), 600, floor);
        }
        now[0] += BridgeThreadState.Decay.QUIET_NANOS;
        state.releaseScratch(state.acquireScratch(600, floor), 600, floor);
        assertNull(state.scratch, "shrunk: dropped, not replaced");
        assertFalse(state.scratchInUse);
        assertEquals(2 * 1024, state.acquireScratch(600, floor).length);
        BridgeThreadState.clear();
    }

    /**
     * The dispatch that ends with a smaller response buffer in the pool still
     * answers out of the one its response is in, and the next one out of the new.
     */
    @Test
    void everyResponseIsReadFromTheBufferItWasWrittenTo() {
        BridgeThreadState.clear();
        long[] now = {0};
        BridgeThreadState state = BridgeThreadState.current();
        state.clock = () -> now[0];
        int uses = 3 * BridgeThreadState.DECAY_DISPATCHES;
        java.util.Set<Integer> capacities = new java.util.LinkedHashSet<>();
        for (int i = 0; i < 2 * uses; i++) {
            byte[] body = new byte[i == 0 ? 200_000 : i < uses ? 20_000 : 100];
            java.util.Arrays.fill(body, (byte) i);
            byte[] wire = ServletProxyFakes.wire("", body);
            ByteBuffer response = VesperaDirectBufferPool.dispatchDirectPooledForBench(
                    state, null, "GET", "/a", null, sink -> { }, (byte[]) null, true, (in, inLen, out) -> {
                        capacities.add(out.capacity());
                        if (out.capacity() < wire.length) {
                            return -wire.length;
                        }
                        out.put(0, wire);
                        return wire.length;
                    });
            byte[] read = new byte[response.remaining()];
            response.get(read);
            assertArrayEquals(wire, read, "response " + i);
            now[0] += BridgeThreadState.Decay.QUIET_NANOS / BridgeThreadState.DECAY_DISPATCHES;
        }
        assertEquals(List.of(16 * 1024, 256 * 1024, 64 * 1024), List.copyOf(capacities), "grown, then shrunk");
        assertEquals(16 * 1024, state.pool[1].capacity(), "and shrunk to the floor");
        BridgeThreadState.clear();
    }

    @Test
    void responseHeaderScratchIsReusedAndReentrantParsesGetTheirOwn() {
        BridgeThreadState.clear();
        BridgeThreadState state = BridgeThreadState.current();
        byte[] first = state.acquireScratch(100, WireHeaderStringSupport.SCRATCH_FLOOR);
        assertEquals(WireHeaderStringSupport.SCRATCH_FLOOR, first.length);
        byte[] nested = state.acquireScratch(100, WireHeaderStringSupport.SCRATCH_FLOOR);
        assertNotSame(first, nested, "in use: a fresh one");
        state.releaseScratch(nested, 100, WireHeaderStringSupport.SCRATCH_FLOOR);
        assertTrue(state.scratchInUse, "a foreign release keeps the outer parse's claim");
        state.releaseScratch(first, 100, WireHeaderStringSupport.SCRATCH_FLOOR);
        assertSame(first, state.acquireScratch(10, WireHeaderStringSupport.SCRATCH_FLOOR));
        state.releaseScratch(first, 10, WireHeaderStringSupport.SCRATCH_FLOOR);
        BridgeThreadState.clear();
    }

    @Test
    void directHeaderParseThroughTheScratchMatchesTheInPlaceParse() {
        byte[] header = ("{\"v\":1,\"status\":201,\"headers\":{\"content-type\":\"application/json\","
                + "\"content-length\":\" 42 \",\"x-a\":\"caf\\u00e9\",\"set-cookie\":[\"a=1\",\"b=2\"],"
                + "\"connection\":\"X-Hop\",\"x-hop\":\"drop\"},\"metadata\":{\"panicked\":\"true\"}}")
                .getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocateDirect(4 + header.length + 3);
        wire.putInt(header.length).put(header).put(new byte[] {1, 2, 3}).flip();

        MockHttpServletResponse viaScratch = new MockHttpServletResponse();
        BridgeThreadState.clear();
        int body = WireResponseWriter.applyDirectHeaderAndPositionBody(
                wire.duplicate(), viaScratch, "GET", BridgeThreadState.current());
        MockHttpServletResponse inPlace = new MockHttpServletResponse();
        int bodyInPlace = WireResponseWriter.applyDirectHeaderAndPositionBody(
                wire.duplicate(), inPlace, "GET", null);

        assertEquals(3, body);
        assertEquals(bodyInPlace, body);
        assertEquals(201, viaScratch.getStatus());
        assertEquals(inPlace.getHeaderNames(), viaScratch.getHeaderNames());
        for (String name : inPlace.getHeaderNames()) {
            assertEquals(inPlace.getHeaders(name), viaScratch.getHeaders(name), name);
        }
        assertFalse(viaScratch.containsHeader("x-hop"));
        assertEquals("café", viaScratch.getHeader("x-a"));
        assertEquals(List.of("a=1", "b=2"), viaScratch.getHeaders("set-cookie"));
        assertEquals(3L, viaScratch.getContentLengthLong(), "proxy-owned length");
        assertFalse(BridgeThreadState.current().scratchInUse);
    }

    @Test
    void contentLengthIsParsedFromTheBytesWithStringSemantics() {
        String[] values = {"0", "42", " 7\t", "", " ", "-1", "1 2", "999999999999999999", "9999999999999999999",
            "4\\u0032"};
        long[] expected = {0, 42, 7, -1, -1, -1, -1, 999999999999999999L, -1, 42};
        for (int i = 0; i < values.length; i++) {
            String json = "{\"status\":200,\"headers\":{\"content-length\":\"" + values[i] + "\"}}";
            byte[] bytes = json.getBytes(StandardCharsets.UTF_8);
            HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
            WireHeaderReader.apply(bytes, 0, bytes.length, acc);
            assertEquals(Math.max(-1, expected[i]), acc.declaredContentLength(), values[i]);
            assertEquals(0, acc.size(), "never stored: " + values[i]);
            HeaderPolicy.ResponseHeaderAccumulator viaString = new HeaderPolicy.ResponseHeaderAccumulator();
            viaString.accept("content-length", values[i].replace("\\u0032", "2"));
            assertEquals(viaString.declaredContentLength(), acc.declaredContentLength(), values[i]);
        }
        // Repeated values: equal ones agree, conflicting ones are dropped.
        byte[] repeated = "{\"headers\":{\"content-length\":[\"5\",\"5\"]}}".getBytes(StandardCharsets.UTF_8);
        HeaderPolicy.ResponseHeaderAccumulator same = new HeaderPolicy.ResponseHeaderAccumulator();
        WireHeaderReader.apply(repeated, 0, repeated.length, same);
        assertEquals(5, same.declaredContentLength());
        byte[] conflict = "{\"headers\":{\"content-length\":[\"5\",\"6\"]}}".getBytes(StandardCharsets.UTF_8);
        HeaderPolicy.ResponseHeaderAccumulator differ = new HeaderPolicy.ResponseHeaderAccumulator();
        WireHeaderReader.apply(conflict, 0, conflict.length, differ);
        assertEquals(-1, differ.declaredContentLength());
        // A plain BiConsumer still receives the String.
        List<String> seen = new ArrayList<>();
        WireHeaderReader.apply(repeated, 0, repeated.length, (k, v) -> seen.add(k + "=" + v));
        assertEquals(List.of("content-length=5", "content-length=5"), seen);
    }

    @Test
    void commonValueRowsHoldOnlyTheirLength() {
        String[][] rows = WireHeaderStringSupport.commonValuesByLength();
        for (int len = 0; len < rows.length; len++) {
            if (rows[len] != null) {
                for (String value : rows[len]) {
                    assertEquals(len, value.length(), value);
                    byte[] bytes = value.getBytes(StandardCharsets.US_ASCII);
                    assertSame(value, WireHeaderStringSupport.commonValue(bytes, 0, bytes.length));
                    assertSame(value, WireHeaderStringSupport.commonValue(ByteBuffer.wrap(bytes), 0, bytes.length));
                }
            }
        }
        byte[] miss = "application/jsoN".getBytes(StandardCharsets.US_ASCII);
        assertEquals(null, WireHeaderStringSupport.commonValue(miss, 0, miss.length));
        assertEquals(null, WireHeaderStringSupport.commonValue(new byte[40], 0, 40));
    }

    @Test
    void proxyResponseAdoptsTheAccumulatorAndStillResetsOnlyWhatItWrote() {
        MockHttpServletResponse servlet = new MockHttpServletResponse();
        servlet.addHeader("X-Filter", "kept");
        servlet.addHeader("X-Shared", "filter");
        ProxyServletResponse response = new ProxyServletResponse(servlet, null, null);
        HeaderPolicy.ResponseHeaderAccumulator acc = new HeaderPolicy.ResponseHeaderAccumulator();
        acc.accept("transfer-encoding", "chunked");
        for (int i = 0; i < 10; i++) {
            acc.accept("x-rust-" + i, "v" + i);
        }
        acc.accept("x-shared", "rust");
        HeaderPolicy.addServletResponseHeaders(response, acc);
        response.addHeader("X-Late", "after");

        assertEquals("v9", servlet.getHeader("x-rust-9"));
        assertEquals(List.of("filter", "rust"), servlet.getHeaders("X-Shared"));
        response.resetProxyOutput();
        assertEquals("kept", servlet.getHeader("X-Filter"));
        assertEquals(List.of("filter"), servlet.getHeaders("X-Shared"));
        assertFalse(servlet.containsHeader("x-rust-0"));
        assertFalse(servlet.containsHeader("X-Late"));
    }

    @Test
    void bridgeFutureCancelsItsTaskWithoutADependentStage() throws Exception {
        List<Long> cancelled = new CopyOnWriteArrayList<>();
        AsyncDispatch.CancellingFuture future = new AsyncDispatch.CancellingFuture(cancelled::add);
        future.cancel(true); // before link: nothing to cancel yet
        assertTrue(cancelled.isEmpty());
        future.link(7);
        assertEquals(List.of(7L), cancelled, "failed before link: cancelled on link");

        AsyncDispatch.CancellingFuture linked = new AsyncDispatch.CancellingFuture(cancelled::add);
        linked.link(8);
        assertEquals(0, linked.getNumberOfDependents());
        linked.orTimeout(1, TimeUnit.MILLISECONDS);
        assertThrows(Exception.class, linked::join);
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (!cancelled.contains(8L) && System.nanoTime() < deadline) {
            Thread.onSpinWait();
        }
        assertEquals(List.of(7L, 8L), cancelled);

        AsyncDispatch.CancellingFuture ok = new AsyncDispatch.CancellingFuture(cancelled::add);
        ok.link(9);
        ok.complete(new byte[0]);
        assertFalse(ok.cancel(true));
        assertFalse(ok.completeExceptionally(new CancellationException()));
        AsyncDispatch.CancellingFuture unspawned = new AsyncDispatch.CancellingFuture(cancelled::add);
        unspawned.link(0);
        unspawned.cancel(true);
        assertEquals(List.of(7L, 8L), cancelled);
        CompletableFuture<byte[]> dependent = ok.thenApply(b -> b);
        assertFalse(dependent instanceof AsyncDispatch.CancellingFuture);
    }
}
