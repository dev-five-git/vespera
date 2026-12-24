package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * The DIRECT request body read straight into the pooled request buffer
 * ({@link DirectRequestBody}): the bytes Rust gets, the refusals that must
 * happen before anything is dispatched, and the array a fallback asks for.
 */
class DirectRequestBodyTest {

    private static final byte[] CANNED = ServletProxyFakes.wire(
            "\"content-type\":\"application/json\",\"content-length\":\"2\"", "{}".getBytes(StandardCharsets.UTF_8));

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    /** A request stream that hands out {@code body} in pieces of at most {@code piece} bytes. */
    private static class PiecewiseStream extends ServletInputStream {
        final byte[] body;
        final int piece;
        int position;
        int arrayReads;
        IOException failAt;
        int failPosition = -1;

        PiecewiseStream(byte[] body, int piece) {
            this.body = body;
            this.piece = piece;
        }

        @Override
        public int read() throws IOException {
            byte[] one = new byte[1];
            int n = read(one, 0, 1);
            arrayReads--;
            return n < 0 ? -1 : one[0] & 0xFF;
        }

        @Override
        public int read(byte[] target, int off, int len) throws IOException {
            arrayReads++;
            if (failAt != null && position >= failPosition) {
                throw failAt;
            }
            if (position >= body.length) {
                return -1;
            }
            int n = Math.min(Math.min(len, piece), body.length - position);
            System.arraycopy(body, position, target, off, n);
            position += n;
            return n;
        }

        @Override public boolean isFinished() { return position >= body.length; }
        @Override public boolean isReady() { return true; }
        @Override public void setReadListener(ReadListener listener) { }
    }

    /** A Servlet 6.1 container stream: {@code read(ByteBuffer)} copies without a heap array. */
    private static final class BufferStream extends PiecewiseStream {
        int bufferReads;
        /** Tomcat's behaviour: leave the buffer flipped onto the stored bytes instead of behind them. */
        final boolean leavesFlipped;

        BufferStream(byte[] body, int piece) {
            this(body, piece, false);
        }

        BufferStream(byte[] body, int piece, boolean leavesFlipped) {
            super(body, piece);
            this.leavesFlipped = leavesFlipped;
        }

        // Servlet 6.1 declares this on ServletInputStream; on 6.0 it is just a method.
        public int read(ByteBuffer target) {
            bufferReads++;
            if (position >= body.length) {
                return -1;
            }
            int n = Math.min(Math.min(target.remaining(), piece), body.length - position);
            target.put(body, position, n);
            position += n;
            if (leavesFlipped) {
                target.limit(target.position()).position(target.position() - n);
            }
            return n;
        }
    }

    private static HttpServletRequest request(byte[] declared, ServletInputStream stream) {
        ServletProxyFakes.Request base = new ServletProxyFakes.Request(
                "POST", "/api/items", ServletProxyFakes.BROWSER_HEADERS, "application/json", declared);
        return new HttpServletRequestWrapper(base) {
            @Override
            public ServletInputStream getInputStream() {
                return stream;
            }
        };
    }

    /** A controller whose native call records the wire requests it was given. */
    private static VesperaProxyController controller(List<byte[]> requests) {
        VesperaDirectBufferPool.DirectDispatcher fake = (in, inLen, out) -> {
            byte[] wire = new byte[inLen];
            in.get(0, wire, 0, inLen);
            requests.add(wire);
            out.put(0, CANNED, 0, CANNED.length);
            return CANNED.length;
        };
        DirectModeDispatcher direct = new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        BridgeThreadState.current(), app, method, path, query, headers, body, retry, fake);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path,
                    String query, VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body,
                    boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, fake);
            }
        });
        return new VesperaProxyController(request -> null, new SmartDispatchModeResolver(), Runnable::run,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES,
                "X-Request-Id", List.of(), null, null, direct, true);
    }

    private static byte[] bodyOf(byte[] wire) {
        int headerLen = VesperaWireCodec.readHeaderLength(wire);
        return Arrays.copyOfRange(wire, 4 + headerLen, wire.length);
    }

    private static byte[] pattern(int length) {
        byte[] body = new byte[length];
        for (int i = 0; i < length; i++) {
            body[i] = (byte) (i * 31 + (i >>> 8));
        }
        return body;
    }

    /** Every size class: empty scratch loop, several scratch rounds, a body that makes the request buffer grow. */
    @Test
    void theBodyReachesRustByteForByteThroughTheScratch() throws Exception {
        for (int length : new int[] {1, 100, DirectBodyCopy.DIRECT_BODY_SCRATCH, DirectBodyCopy.DIRECT_BODY_SCRATCH + 1,
                3 * DirectBodyCopy.DIRECT_BODY_SCRATCH + 7, 200_000}) {
            byte[] body = pattern(length);
            for (int piece : new int[] {Integer.MAX_VALUE, 1000, 7}) {
                if (piece == 7 && length > 20_000) {
                    continue;
                }
                List<byte[]> requests = new ArrayList<>();
                PiecewiseStream stream = new PiecewiseStream(body, piece);
                ServletProxyFakes.Response response = new ServletProxyFakes.Response();
                controller(requests).proxyContainerResponse(request(body, stream), response);
                assertEquals(200, response.status, "length " + length);
                assertEquals(1, requests.size());
                assertArrayEquals(body, bodyOf(requests.get(0)), "length " + length + " piece " + piece);
                String header = new String(requests.get(0), 4, VesperaWireCodec.readHeaderLength(requests.get(0)),
                        StandardCharsets.UTF_8);
                assertTrue(header.contains("\"content-length\":\"" + length + "\""), header);
            }
        }
    }

    /** Servlet 6.1: the container's {@code read(ByteBuffer)} fills the pooled buffer; no array read at all. */
    @Test
    void aServlet61StreamIsReadStraightIntoThePooledBuffer() throws Exception {
        byte[] body = pattern(70_000);
        // As the API's own implementation leaves the buffer (position advanced), and as
        // Tomcat does (flipped onto the bytes it stored): the count is what is trusted.
        for (boolean leavesFlipped : new boolean[] {false, true}) {
            List<byte[]> requests = new ArrayList<>();
            BufferStream stream = new BufferStream(body, 8192, leavesFlipped);
            ServletProxyFakes.Response response = new ServletProxyFakes.Response();
            controller(requests).proxyContainerResponse(request(body, stream), response);
            assertEquals(200, response.status, "flipped " + leavesFlipped);
            assertArrayEquals(body, bodyOf(requests.get(0)), "flipped " + leavesFlipped);
            if (ServletByteBufferRead.available()) {
                assertEquals(0, stream.arrayReads, "Servlet 6.1: no heap array between the container and the buffer");
                assertEquals(9, stream.bufferReads, "70 000 bytes in pieces of 8192; the read stops at the length");
            } else {
                assertEquals(0, stream.bufferReads, "Servlet 6.0 has no such method: the scratch copy");
            }
        }
    }

    /** A stream class that inherits the API's default {@code read(ByteBuffer)} (it allocates) is never asked for it. */
    @Test
    void aStreamThatDoesNotOverrideTheBufferReadTakesTheScratch() {
        assertFalse(ServletByteBufferRead.takes(new PiecewiseStream(new byte[1], 1)));
        assertEquals(ServletByteBufferRead.available(), ServletByteBufferRead.takes(new BufferStream(new byte[1], 1)));
        assertFalse(ServletByteBufferRead.takes(new java.io.ByteArrayInputStream(new byte[1])));
    }

    /** A body shorter than declared is a {@code 400}: nothing is dispatched, on either read path. */
    @Test
    void aBodyThatEndsEarlyIsRefusedBeforeAnythingIsDispatched() throws Exception {
        byte[] declared = pattern(5000);
        byte[] sent = Arrays.copyOf(declared, 1234);
        for (PiecewiseStream stream : new PiecewiseStream[] {
                new PiecewiseStream(sent, 500), new BufferStream(sent, 500), new BufferStream(sent, 500, true)}) {
            List<byte[]> requests = new ArrayList<>();
            ServletProxyFakes.Response response = new ServletProxyFakes.Response();
            controller(requests).proxyContainerResponse(request(declared, stream), response);
            assertEquals(400, response.status);
            assertEquals(0, requests.size(), "nothing reached the native side");
        }
    }

    /**
     * A filter that unpacks or rewrites the body and overrides only {@code getInputStream()}
     * (the usual request-decompression wrapper) leaves the length of the original in place.
     * Spring's own converters read to the end; cut at the declared length, Rust got a
     * truncated body that looked complete.
     */
    @Test
    void aBodyAFilterMadeLongerThanDeclaredIsForwardedWhole() throws Exception {
        byte[] body = pattern(5000);
        byte[] declared = Arrays.copyOf(body, 456);
        for (PiecewiseStream stream : new PiecewiseStream[] {
                new PiecewiseStream(body, 500), new BufferStream(body, 500), new BufferStream(body, 500, true)}) {
            List<byte[]> requests = new ArrayList<>();
            ServletProxyFakes.Response response = new ServletProxyFakes.Response();
            controller(requests).proxyContainerResponse(request(declared, stream), response);
            assertEquals(200, response.status);
            assertEquals(1, requests.size());
            assertArrayEquals(body, bodyOf(requests.get(0)));
            String header = new String(requests.get(0), 4, VesperaWireCodec.readHeaderLength(requests.get(0)),
                    StandardCharsets.UTF_8);
            assertTrue(header.contains("\"content-length\":\"5000\""), header);
        }
    }

    /**
     * A failing read is judged by the stream's own {@link IOException}: the
     * container's, for a client that went away, reaches the caller as it is, any
     * other one is the proxy's {@code 500}. Nothing is dispatched either way.
     */
    @Test
    void aFailingReadSurfacesAsItsIoException() throws Exception {
        byte[] declared = pattern(5000);
        PiecewiseStream stream = new PiecewiseStream(declared, 500);
        stream.failAt = new org.apache.catalina.connector.ClientAbortException("connection reset");
        stream.failPosition = 1000;
        List<byte[]> requests = new ArrayList<>();
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        IOException thrown = assertThrows(IOException.class,
                () -> controller(requests).proxyContainerResponse(request(declared, stream), response));
        assertSame(stream.failAt, thrown);
        assertEquals(0, requests.size());

        PiecewiseStream unpacked = new PiecewiseStream(declared, 500);
        unpacked.failAt = new java.util.zip.ZipException("invalid distance too far back");
        unpacked.failPosition = 1000;
        controller(requests).proxyContainerResponse(request(declared, unpacked), response);
        assertEquals(500, response.status);
        assertEquals(0, requests.size());
    }

    /**
     * A refused body leaves the thread's buffers handed over, like a finished
     * dispatch: a thread with a grown buffer that never dispatches again must
     * not keep it (and the sweeper watching it) for good.
     */
    @Test
    void aRefusedBodyDoesNotLeaveAGrownBufferLeased() throws Exception {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        // Grow the request buffer with one good request.
        byte[] large = pattern(100_000);
        List<byte[]> requests = new ArrayList<>();
        VesperaProxyController controller = controller(requests);
        controller.proxyContainerResponse(request(large, new PiecewiseStream(large, 4096)),
                new ServletProxyFakes.Response());
        BridgeThreadState state = BridgeThreadState.current();
        assertTrue(state.parkedStampForSweep() > 0, "parked after the dispatch");
        // Then one whose body ends early.
        ServletProxyFakes.Response response = new ServletProxyFakes.Response();
        controller.proxyContainerResponse(
                request(large, new PiecewiseStream(Arrays.copyOf(large, 10), 4096)), response);
        assertEquals(400, response.status);
        assertTrue(state.parkedStampForSweep() > 0,
                "parked again after the refusal: the sweeper can release the buffer");
        state.unwatch();
    }

    /** The array a fallback asks for: read now when the body was not consumed, else copied back out of the buffer. */
    @Test
    void aFallbackGetsTheBodyAsAnArray() {
        byte[] body = pattern(3000);
        HttpServletRequest unread = request(body, new PiecewiseStream(body, 1000));
        DirectRequestBody fresh = new DirectRequestBody(unread, RequestShape.fresh(unread), 0, null);
        assertEquals(3000, fresh.length());
        assertArrayEquals(body, fresh.toBytes());
        assertSame(fresh.toBytes(), fresh.toBytes(), "read once");

        HttpServletRequest consumed = request(body, new PiecewiseStream(body, 1000));
        DirectRequestBody written = new DirectRequestBody(consumed, RequestShape.fresh(consumed), 0, null);
        ByteBuffer target = ByteBuffer.allocateDirect(4096);
        target.position(17);
        written.writeTo(target, BridgeThreadState.current());
        assertEquals(17 + 3000, target.position());
        assertEquals(4096, target.limit(), "the limit is left alone");
        target.clear(); // what the next use of a pooled buffer does to its position
        assertArrayEquals(body, written.toBytes(), "copied back from where it was written");
    }

    /** The heap fallback (a virtual thread, a request beyond the pool cap) reads the body into its wire array. */
    @Test
    void theHeapFallbackReadsTheBodyItself() {
        byte[] body = pattern(3000);
        HttpServletRequest servletRequest = request(body, new PiecewiseStream(body, 1000));
        DirectRequestBody source = new DirectRequestBody(servletRequest, RequestShape.fresh(servletRequest), 0, null);
        List<byte[]> wires = new ArrayList<>();
        ByteBuffer response = VesperaDirectBufferPool.dispatchProxyPooled(null, null, "POST", "/x", "",
                sink -> { }, null, source, false, true, wire -> {
                    wires.add(wire);
                    return CANNED;
                }, null, null, false);
        assertTrue(response.hasArray());
        assertArrayEquals(body, bodyOf(wires.get(0)));
    }
}
