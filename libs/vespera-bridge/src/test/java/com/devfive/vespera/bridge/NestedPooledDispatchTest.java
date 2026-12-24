package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletResponse;
import jakarta.servlet.http.HttpServletResponseWrapper;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/**
 * A pooled dispatch made while another one on the same thread is still using
 * the pooled buffers. The proxy runs user code in that window: the request
 * stream while the body is read into the request buffer, the response's own
 * methods and its stream (a filter's wrapper, a commit hook such as Spring
 * Session's) while the response is written out of the response buffer. A
 * dispatch made from there must neither change what the outer request sends
 * nor what its client receives.
 */
class NestedPooledDispatchTest {

    /** The buffers every dispatch of {@link #ECHO} was given, in order. */
    private final List<ByteBuffer> requestBuffers = new ArrayList<>();
    private final List<ByteBuffer> responseBuffers = new ArrayList<>();

    /** A native side that answers with the request wire as its body. */
    private final VesperaDirectBufferPool.DirectDispatcher echo = (in, inLen, out) -> {
        requestBuffers.add(in);
        responseBuffers.add(out);
        byte[] request = new byte[inLen];
        in.get(0, request);
        byte[] response = ServletProxyFakes.wire("\"content-type\":\"application/octet-stream\"", request);
        if (out.capacity() < response.length) {
            return -response.length;
        }
        out.put(0, response);
        return response.length;
    };

    @BeforeEach
    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    private static byte[] pattern(int length) {
        byte[] bytes = new byte[length];
        for (int i = 0; i < length; i++) {
            bytes[i] = (byte) (i * 31 + (i >> 8));
        }
        return bytes;
    }

    private static byte[] requestWire(String method, String path, byte[] body) {
        return VesperaBridge.encodeRequest(method, path, "", Map.of("x-of", path), body);
    }

    private static final VesperaBridge.HeaderSource OUTER_HEADERS = sink -> sink.put("x-of", "/outer");

    /**
     * A dispatch from user code through the proxy's own seam, which stands in
     * for the native call (a request included from a response wrapper): the
     * response is read to its end, as the proxy does.
     */
    private void nestedEcho() {
        byte[] body = pattern(3000);
        ByteBuffer response = VesperaDirectBufferPool.dispatchDirectPooledForBench(
                null, "PUT", "/nested", "", sink -> sink.put("x-of", "/nested"), body, false, echo);
        assertArrayEquals(requestWire("PUT", "/nested", body), bodyOf(response), "the nested dispatch's own answer");
        response.position(response.limit());
    }

    /**
     * A request the proxy itself serves from user code (an include made by a
     * response wrapper): its answer is written through this thread's scratch.
     */
    private static void nestedProxied() {
        byte[] body = new byte[50_000];
        java.util.Arrays.fill(body, (byte) 'n');
        HookedResponse included = new HookedResponse(() -> { });
        try {
            proxied(ServletProxyFakes.wire("\"x-nested\":\"1\"", body), included);
        } catch (IOException impossible) {
            throw new AssertionError(impossible);
        }
        assertArrayEquals(body, included.received.toByteArray(), "the nested request's own answer");
    }

    /** Every public pooled entry point: there is no native library here, so each fails, after it took its buffers. */
    private static void nestedPublicCalls() {
        byte[] body = pattern(2000);
        assertThrows(UnsatisfiedLinkError.class, () -> VesperaBridge.dispatchDirectPooled(
                requestWire("PUT", "/nested", body), false));
        assertThrows(UnsatisfiedLinkError.class, () -> VesperaBridge.dispatchDirectPooled(
                null, "PUT", "/nested", "", Map.of("x-of", "/nested"), body, false));
        assertThrows(UnsatisfiedLinkError.class, () -> VesperaBridge.dispatchDirectPooled(
                null, "PUT", "/nested", "", (VesperaBridge.HeaderSource) sink -> sink.put("x-of", "/nested"),
                body, false));
    }

    private static byte[] bodyOf(ByteBuffer response) {
        int bodyOff = 4 + VesperaWireCodec.readHeaderLength(response);
        byte[] body = new byte[response.limit() - bodyOff];
        response.get(bodyOff, body);
        return body;
    }

    /** A body delivered in two halves, with {@code between} run in the middle and before / after. */
    private static VesperaDirectBufferPool.PooledBody halves(byte[] body, Runnable between) {
        return new VesperaDirectBufferPool.PooledBody() {
            @Override
            public int length() {
                return body.length;
            }

            @Override
            public void writeTo(ByteBuffer target, BridgeThreadState state) {
                between.run();
                target.put(body, 0, body.length / 2);
                between.run();
                target.put(body, body.length / 2, body.length - body.length / 2);
                between.run();
            }

            @Override
            public byte[] toBytes() {
                between.run();
                return body.clone();
            }
        };
    }

    // ── while the request body is read into the pooled request buffer ─────

    @Test
    void aDispatchFromTheRequestStreamLeavesTheRequestAlone() {
        for (Runnable nested : List.<Runnable>of(this::nestedEcho, NestedPooledDispatchTest::nestedPublicCalls,
                NestedPooledDispatchTest::nestedProxied)) {
            for (int length : new int[] {10, 5_000, 100_000}) {
                byte[] body = pattern(length);
                ByteBuffer response = VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        BridgeThreadState.current(), null, "POST", "/outer", "", OUTER_HEADERS,
                        halves(body, nested), false, new VesperaDirectBufferPool.DirectDispatcher() {
                            @Override
                            public int dispatch(ByteBuffer in, int inLen, ByteBuffer out) {
                                byte[] sent = new byte[inLen];
                                in.get(0, sent);
                                assertArrayEquals(requestWire("POST", "/outer", body), sent, "what Rust receives");
                                return ok(out);
                            }
                        });
                assertEquals(2, bodyOf(response).length);
            }
        }
    }

    private static int ok(ByteBuffer out) {
        byte[] wire = ServletProxyFakes.wire("", new byte[] {'o', 'k'});
        out.put(0, wire);
        return wire.length;
    }

    /** The heap fallback (a request beyond the pool cap) reads the body after its header was encoded. */
    @Test
    void anEncodeFromTheRequestStreamLeavesTheHeaderAloneOnTheHeapFallback() {
        byte[] body = pattern(VesperaDirectBufferPool.DIRECT_MAX_CAPACITY + 1);
        List<byte[]> sent = new ArrayList<>();
        ByteBuffer response = VesperaDirectBufferPool.dispatchProxyPooled(
                BridgeThreadState.current(), null, "POST", "/outer", "", OUTER_HEADERS, null,
                halves(body, () -> requestWire("DELETE", "/nested", new byte[0])), false, false, wire -> {
                    sent.add(wire);
                    return ServletProxyFakes.wire("", new byte[] {'o', 'k'});
                }, null, null, false);
        assertEquals(2, bodyOf(response).length);
        assertArrayEquals(requestWire("POST", "/outer", body), sent.get(0));
    }

    // ── while the response is written out of the pooled response buffer ───

    /** A response whose every method the proxy calls first runs {@code hook}, like a filter's wrapper. */
    private static class HookedResponse extends HttpServletResponseWrapper {
        final ByteArrayOutputStream received = new ByteArrayOutputStream();
        final List<String> calls = new ArrayList<>();
        final Runnable hook;
        long contentLength = -1;

        HookedResponse(Runnable hook) {
            super(new ServletProxyFakes.Response());
            this.hook = hook;
        }

        private void call(String name) {
            calls.add(name);
            hook.run();
        }

        @Override
        public void setStatus(int sc) {
            call("setStatus " + sc);
        }

        @Override
        public void addHeader(String name, String value) {
            call("addHeader " + name + "=" + value);
        }

        @Override
        public void setContentLengthLong(long len) {
            contentLength = len;
            call("setContentLengthLong");
        }

        @Override
        public ServletOutputStream getOutputStream() {
            call("getOutputStream");
            return new ServletOutputStream() {
                @Override
                public boolean isReady() {
                    return true;
                }

                @Override
                public void setWriteListener(WriteListener listener) {
                    throw new UnsupportedOperationException();
                }

                @Override
                public void write(int b) {
                    throw new UnsupportedOperationException();
                }

                @Override
                public void write(byte[] b, int off, int len) {
                    hook.run(); // a wrapper that dispatches before it passes the bytes on
                    received.write(b, off, len);
                    if (received.size() > 1 << 20) {
                        throw new AssertionError("the proxy keeps writing: " + received.size() + " bytes");
                    }
                    call("write");
                }
            };
        }
    }

    private static void proxied(byte[] canned, HttpServletResponse response) throws IOException {
        ServletProxyFakes.cannedDirect(canned).dispatch(response, null, "GET", "/outer", "", OUTER_HEADERS,
                new byte[0], false, null);
    }

    @Test
    void aDispatchFromTheResponseLeavesTheResponseAlone() throws Exception {
        for (Runnable nested : List.<Runnable>of(this::nestedEcho, NestedPooledDispatchTest::nestedPublicCalls,
                NestedPooledDispatchTest::nestedProxied)) {
            for (int length : new int[] {0, 10, 16 * 1024 + 1, 60_000}) {
                byte[] body = pattern(length);
                HookedResponse response = new HookedResponse(nested);
                proxied(ServletProxyFakes.wire("\"x-a\":\"1\",\"x-b\":\"2\"", body), response);
                assertArrayEquals(body, response.received.toByteArray(), "what the client receives");
                assertEquals(length, response.contentLength);
                assertEquals(List.of("setStatus 200", "addHeader x-a=1", "addHeader x-b=2", "setContentLengthLong"),
                        response.calls.subList(0, 4));
            }
        }
    }

    /** Only a nested dispatch gets buffers of its own, always the same ones; the thread's pool serves the rest. */
    @Test
    void theNextDispatchUsesTheThreadsOwnBuffersAgain() throws Exception {
        nestedEcho();
        ByteBuffer request = requestBuffers.get(0);
        ByteBuffer response = responseBuffers.get(0);
        requestBuffers.clear();
        responseBuffers.clear();

        proxied(ServletProxyFakes.wire("", pattern(40_000)), new HookedResponse(this::nestedEcho));
        assertTrue(requestBuffers.size() > 3, "the hook dispatched: " + requestBuffers.size());
        ByteBuffer nestedRequest = requestBuffers.get(0);
        ByteBuffer nestedResponse = responseBuffers.get(0);
        assertNotSame(request, nestedRequest);
        assertNotSame(response, nestedResponse);
        for (int i = 0; i < requestBuffers.size() - 1; i++) {
            assertSame(nestedRequest, requestBuffers.get(i), "one nested pair per thread, reused");
            assertSame(nestedResponse, responseBuffers.get(i));
        }
        requestBuffers.clear();
        responseBuffers.clear();

        nestedEcho();
        assertSame(request, requestBuffers.get(0), "no dispatch in progress: the thread's own buffers");
        for (int status : new int[] {204, 200}) {
            proxied(ServletProxyFakes.wire("", new byte[0]), new HookedResponse(() -> { }));
            requestBuffers.clear();
            nestedEcho();
            assertSame(request, requestBuffers.get(0));
        }
    }

    /** A response whose client went away before the body. */
    private static HookedResponse gone() {
        return new HookedResponse(() -> { }) {
            @Override
            public ServletOutputStream getOutputStream() {
                throw new IllegalStateException("client gone");
            }
        };
    }

    /** The client went away in the middle of the body: the thread's buffers are free again at once. */
    @Test
    void anAbortedResponseWriteFreesTheBuffers() {
        nestedEcho();
        ByteBuffer request = requestBuffers.get(0);
        assertThrows(IllegalStateException.class,
                () -> proxied(ServletProxyFakes.wire("", pattern(100)), gone()));
        requestBuffers.clear();
        nestedEcho();
        assertSame(request, requestBuffers.get(0));
    }

    /** Requests included into another one's body whose client is gone: their buffers are used again, not added to. */
    @Test
    void abortedNestedResponsesDoNotAddBuffers() {
        BridgeThreadState state = BridgeThreadState.current();
        for (int i = 0; i < 20; i++) {
            VesperaDirectBufferPool.dispatchDirectPooledForBench(state, null, "POST", "/outer", "", OUTER_HEADERS,
                    halves(pattern(100), () -> {
                        assertThrows(IllegalStateException.class, () -> ServletProxyFakes.direct(echo).dispatch(
                                gone(), null, "PUT", "/nested", "", OUTER_HEADERS, new byte[10], false, null));
                        nestedPublicCalls();
                    }), false, (in, inLen, out) -> ok(out));
        }
        assertEquals(60, responseBuffers.size());
        for (ByteBuffer buffer : responseBuffers) {
            assertSame(responseBuffers.get(0), buffer);
        }
    }

    /** A nested dispatch does not hand the outer dispatch's grown buffers to the idle sweeper, nor keep them from it. */
    @Test
    void theHandOverToTheSweeperStaysWithTheOuterDispatch() throws Exception {
        org.junit.jupiter.api.Assumptions.assumeTrue(DirectIdleSweep.ENABLED);
        BridgeThreadState state = BridgeThreadState.current();
        byte[] body = pattern(100_000);
        long[] inside = new long[2];
        VesperaDirectBufferPool.dispatchDirectPooledForBench(state, null, "POST", "/outer", "", OUTER_HEADERS,
                halves(body, () -> {
                    nestedEcho();
                    inside[0] = state.parkedStampForSweep();
                }), false, (in, inLen, out) -> {
                    inside[1] = state.parkedStampForSweep();
                    return ok(out);
                });
        assertEquals(0, inside[0], "leased while the body is read into the grown buffer");
        assertEquals(0, inside[1], "leased during the native call");
        long parked = state.parkedStampForSweep();
        assertTrue(parked > 0, "parked once the outer dispatch ended");
        // The proxy writes the response: parked all the time, a nested dispatch changes nothing.
        byte[] canned = ServletProxyFakes.wire("", body);
        proxied(canned, new HookedResponse(() -> {
            nestedEcho();
            inside[0] = state.parkedStampForSweep();
        }));
        assertTrue(inside[0] > parked, "still parked: " + inside[0]);
        assertEquals(inside[0], state.parkedStampForSweep());
        assertTrue(state.releaseIfParked(inside[0]) > 0, "the sweeper can take the grown buffers");
    }
}
