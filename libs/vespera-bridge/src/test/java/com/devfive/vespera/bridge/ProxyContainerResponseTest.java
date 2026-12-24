package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ServletOutputStream;
import jakarta.servlet.WriteListener;
import jakarta.servlet.http.HttpServletResponse;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.web.context.request.async.AsyncRequestNotUsableException;
import org.springframework.web.context.request.async.WebAsyncUtils;
import org.springframework.web.server.ResponseStatusException;

/**
 * The proxy's own response wrapper standing in for Spring's lifecycle wrapper
 * ({@link ProxyOutputStream}, used by {@link VesperaProxyHandlerAdapter}), and
 * the round-4 hardening of the servlet proxy around it: an {@code Error}
 * still completes the exchange, every lost response of a handler that ran is
 * flagged {@code handler_ran}, pooled header arrays go back to their pool.
 */
class ProxyContainerResponseTest {

    @org.junit.jupiter.api.BeforeEach
    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    /** A container stream that fails on demand and counts Servlet 6.1 buffer writes. */
    static final class ContainerStream extends ServletOutputStream {
        final ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        int byteBufferWrites;
        boolean fail;

        private void check() throws IOException {
            if (fail) {
                throw new IOException("Broken pipe");
            }
        }

        @Override
        public void write(int b) throws IOException {
            check();
            bytes.write(b);
        }

        @Override
        public void write(byte[] b, int off, int len) throws IOException {
            check();
            bytes.write(b, off, len);
        }

        // Servlet 6.1; a plain extra method on Servlet 6.0 (Boot 3).
        public void write(ByteBuffer buffer) throws IOException {
            check();
            byteBufferWrites++;
            while (buffer.hasRemaining()) {
                bytes.write(buffer.get());
            }
        }

        @Override
        public void flush() throws IOException {
            check();
        }

        @Override
        public void close() throws IOException {
            check();
        }

        @Override
        public boolean isReady() {
            return true;
        }

        @Override
        public void setWriteListener(WriteListener listener) {
        }
    }

    static class ContainerResponse extends jakarta.servlet.http.HttpServletResponseWrapper {
        final ContainerStream stream = new ContainerStream();

        ContainerResponse() {
            super(new MockHttpServletResponse());
        }

        boolean failFlushBuffer;

        @Override
        public ServletOutputStream getOutputStream() throws IOException {
            return stream;
        }

        @Override
        public void flushBuffer() throws IOException {
            if (failFlushBuffer) {
                throw new IOException("Connection reset");
            }
        }
    }

    @FunctionalInterface
    interface Io {
        void run(HttpServletResponse response) throws IOException;
    }

    private static String outcome(HttpServletResponse response, Io io) {
        try {
            io.run(response);
            return "ok";
        } catch (IOException failure) {
            return failure.getClass().getName() + ": " + failure.getMessage()
                    + " / cause=" + failure.getCause();
        }
    }

    /**
     * Every I/O operation the proxy performs, failing and then used again:
     * the proxy's wrapper over the container response must report exactly
     * what Spring's lifecycle wrapper (the response the handler-method adapter
     * hands to a controller) reports.
     */
    @Test
    void failuresAreReportedExactlyAsSpringsLifecycleWrapperReportsThem() {
        List<Io> operations = List.of(
                r -> r.getOutputStream().write(1),
                r -> r.getOutputStream().write(new byte[] {1, 2}, 0, 2),
                r -> r.getOutputStream().write(new byte[] {1, 2}),
                r -> r.getOutputStream().flush(),
                r -> r.getOutputStream().close(),
                r -> r.flushBuffer());
        for (int i = 0; i < operations.size(); i++) {
            for (int next = 0; next < operations.size(); next++) {
                ContainerResponse springSide = new ContainerResponse();
                ContainerResponse proxySide = new ContainerResponse();
                HttpServletResponse spring = WebAsyncUtils
                        .createAsyncWebRequest(new MockHttpServletRequest(), springSide)
                        .getNativeResponse(HttpServletResponse.class);
                ProxyServletResponse proxy = new ProxyServletResponse(proxySide, null, null);
                proxy.rawResponse = true;
                String what = "operation " + i + " then " + next;
                // Works while the container works...
                assertEquals(outcome(spring, operations.get(i)), outcome(proxy, operations.get(i)), what);
                assertEquals("ok", outcome(proxy, operations.get(i)), what);
                // ...fails as Spring's wrapper fails...
                springSide.stream.fail = proxySide.stream.fail = true;
                springSide.failFlushBuffer = proxySide.failFlushBuffer = true;
                String failed = outcome(proxy, operations.get(i));
                assertEquals(outcome(spring, operations.get(i)), failed, what);
                assertTrue(failed.startsWith(AsyncRequestNotUsableException.class.getName() + ": "), failed);
                assertTrue(failed.contains(" failed to ") && failed.contains("cause=java.io.IOException"), failed);
                // ...and is unusable afterwards, even once the container recovered.
                springSide.stream.fail = proxySide.stream.fail = false;
                springSide.failFlushBuffer = proxySide.failFlushBuffer = false;
                String after = outcome(proxy, operations.get(next));
                assertEquals(outcome(spring, operations.get(next)), after, what);
                assertEquals(AsyncRequestNotUsableException.class.getName()
                        + ": Response not usable after response errors. / cause=null", after, what);
            }
        }
    }

    @Test
    void withoutTheFlagTheWrappedResponseIsUsedAsIs() throws IOException {
        ContainerResponse container = new ContainerResponse();
        ProxyServletResponse proxy = new ProxyServletResponse(container, null, null);
        assertSame(container.stream, proxy.getOutputStream());
        container.failFlushBuffer = true;
        IOException failure = assertThrows(IOException.class, proxy::flushBuffer);
        assertEquals(IOException.class, failure.getClass(), "not translated: Spring's wrapper does that");
    }

    @Test
    void aStreamedBodyIsWrittenThroughOneProxyStream() throws IOException {
        ProxyServletResponse proxy = new ProxyServletResponse(new ContainerResponse(), null, null);
        proxy.rawResponse = true;
        ServletOutputStream out = proxy.getOutputStream();
        assertSame(out, proxy.getOutputStream(), "one stream per response");
        assertTrue(out instanceof ProxyOutputStream);
        assertTrue(out.isReady());
        out.setWriteListener(null);
    }

    /** Written as {@link ProxyOutputStream} would write it, without one: same failures, same refusals. */
    @Test
    void aDirectBodyReachesTheContainerStreamAsAByteBuffer() throws IOException {
        ContainerResponse container = new ContainerResponse();
        ProxyServletResponse proxy = new ProxyServletResponse(container, null, null);
        proxy.rawResponse = true;

        ByteBuffer body = ByteBuffer.allocateDirect(5).put("hello".getBytes(StandardCharsets.UTF_8)).flip();
        proxy.writeDirectBody(body, BridgeThreadState.current());
        assertEquals("hello", container.stream.bytes.toString(StandardCharsets.UTF_8));
        boolean servlet61 = ServletByteBufferWrite.available();
        assertEquals(servlet61 ? 1 : 0, container.stream.byteBufferWrites,
                "Servlet 6.1: no copy through the heap scratch");
        assertEquals(servlet61 ? 0 : DirectBodyCopy.DIRECT_BODY_SCRATCH,
                DirectBodyCopy.directBodyScratchCapacityForTest());

        // A failing write is translated like any other, for a heap response as well.
        container.stream.fail = true;
        ByteBuffer direct = ByteBuffer.allocateDirect(2).put((byte) 'o').put((byte) 'k').flip();
        for (ByteBuffer again : new ByteBuffer[] {direct, ByteBuffer.wrap(new byte[2])}) {
            ProxyServletResponse fresh = new ProxyServletResponse(container, null, null);
            fresh.rawResponse = true;
            AsyncRequestNotUsableException failure = assertThrows(AsyncRequestNotUsableException.class,
                    () -> fresh.writeDirectBody(again, BridgeThreadState.current()));
            assertEquals("ServletOutputStream failed to write: Broken pipe", failure.getMessage());
            assertEquals("Broken pipe", failure.getCause().getMessage());
            for (Io use : new Io[] {r -> fresh.writeDirectBody(again, null), r -> r.getOutputStream(),
                r -> r.flushBuffer()}) {
                assertEquals(AsyncRequestNotUsableException.class.getName()
                        + ": Response not usable after response errors. / cause=null", outcome(fresh, use));
            }
        }
        // Behind Spring's own wrapper that wrapper translates it.
        ProxyServletResponse wrapped = new ProxyServletResponse(container, null, null);
        IOException raw = assertThrows(IOException.class,
                () -> wrapped.writeDirectBody(ByteBuffer.allocateDirect(2), null));
        assertEquals(IOException.class, raw.getClass());

        // A stream that cannot be had (the client is gone already).
        ProxyServletResponse streamless = new ProxyServletResponse(new ContainerResponse() {
            @Override
            public ServletOutputStream getOutputStream() throws IOException {
                throw new IOException("Broken pipe");
            }
        }, null, null);
        streamless.rawResponse = true;
        assertEquals(AsyncRequestNotUsableException.class.getName()
                + ": Failed to get ServletResponseOutput: Broken pipe / cause=java.io.IOException: Broken pipe",
                outcome(streamless, r -> streamless.writeDirectBody(direct, null)));
    }

    /**
     * With compression on, Tomcat hands a direct body larger than its response
     * buffer to {@code GzipOutputFilter} as direct slices, which allocates a
     * {@code byte[]} per slice. Such a body takes the scratch copy; one that
     * fits the response buffer is still handed over (the container copies it
     * into its own heap buffer once).
     */
    @Test
    void aCompressingContainerGetsLargeDirectBodiesThroughTheScratch() throws IOException {
        ContainerResponse container = new ContainerResponse();
        int bufferSize = container.getBufferSize();
        assertTrue(bufferSize > 0 && bufferSize < 64 * 1024, "the mock's response buffer: " + bufferSize);
        ProxyServletResponse proxy = new ProxyServletResponse(container, null, null);
        proxy.rawResponse = true;
        proxy.containerMayCompress = true;
        boolean servlet61 = ServletByteBufferWrite.available();

        ByteBuffer small = ByteBuffer.allocateDirect(bufferSize);
        proxy.writeDirectBody(small, BridgeThreadState.current());
        assertEquals(servlet61 ? 1 : 0, container.stream.byteBufferWrites, "fits the response buffer: handed over");

        ByteBuffer large = ByteBuffer.allocateDirect(64 * 1024);
        proxy.writeDirectBody(large, BridgeThreadState.current());
        assertEquals(servlet61 ? 1 : 0, container.stream.byteBufferWrites,
                "larger than the response buffer: through the heap scratch, no direct chunk for the gzip filter");
        assertEquals(bufferSize + 64 * 1024, container.stream.bytes.size());
        assertEquals(DirectBodyCopy.DIRECT_BODY_SCRATCH,
                DirectBodyCopy.directBodyScratchCapacityForTest());

        // Without compression the large body goes straight to the container.
        proxy.containerMayCompress = false;
        large.clear();
        proxy.writeDirectBody(large, BridgeThreadState.current());
        assertEquals(servlet61 ? 2 : 0, container.stream.byteBufferWrites);
    }

    /**
     * An application's own response header names are not in the fixed
     * canonical table; the per-thread reader learns them, so each is one
     * String per thread instead of one per response.
     */
    @Test
    void aCustomResponseHeaderNameIsAllocatedOncePerThread() {
        byte[] header = ("{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"application/json\","
                + "\"x-trace-span\":\"7f3a\",\"server-timing\":\"db;dur=1\"},\"metadata\":{}}")
                .getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocateDirect(4 + header.length);
        wire.putInt(header.length).put(header).flip();
        BridgeThreadState state = BridgeThreadState.current();
        List<String> seen = new java.util.ArrayList<>();
        for (int request = 0; request < 3; request++) {
            MockHttpServletResponse response = new MockHttpServletResponse();
            WireResponseWriter.applyDirectHeaderAndPositionBody(wire.duplicate(), response, "GET", state);
            assertEquals("7f3a", response.getHeader("x-trace-span"));
            for (String name : response.getHeaderNames()) {
                if (name.equals("x-trace-span") || name.equals("server-timing")) {
                    seen.add(name);
                }
            }
        }
        assertEquals(6, seen.size());
        assertSame(seen.get(0), seen.get(2), "the learned name, not a new String per response");
        assertSame(seen.get(0), seen.get(4));
        assertSame(seen.get(1), seen.get(5));

        // Bounded: a long name is never kept, and the table is direct-mapped.
        String[] table = new String[WireHeaderStringSupport.LEARNED_KEY_SLOTS];
        byte[] longName = "x".repeat(WireHeaderStringSupport.LEARNED_KEY_MAX + 1).getBytes(StandardCharsets.US_ASCII);
        String first = WireHeaderStringSupport.learnedKey(table, longName, 0, longName.length);
        assertEquals(first, WireHeaderStringSupport.learnedKey(table, longName, 0, longName.length));
        assertTrue(java.util.Arrays.stream(table).allMatch(java.util.Objects::isNull));
        for (int i = 0; i < 1000; i++) {
            byte[] name = ("x-" + i).getBytes(StandardCharsets.US_ASCII);
            assertEquals("x-" + i, WireHeaderStringSupport.learnedKey(table, name, 0, name.length));
        }
        assertEquals(WireHeaderStringSupport.LEARNED_KEY_SLOTS, table.length, "never grows");
    }

    @Test
    void anErrorStillCompletesTheExchangeAndIsRethrown() {
        List<DispatchEvent> events = new CopyOnWriteArrayList<>();
        VesperaProxyController controller = new VesperaProxyController(
                request -> null,
                request -> {
                    throw new OutOfMemoryError("Cannot reserve 131072 bytes of direct buffer memory");
                },
                Runnable::run, true, 1024, 1024, "X-Request-Id", List.of(events::add));
        MockHttpServletRequest request = new MockHttpServletRequest("POST", "/orders");
        MockHttpServletResponse response = new MockHttpServletResponse();
        OutOfMemoryError error = assertThrows(OutOfMemoryError.class, () -> controller.proxy(request, response));
        assertTrue(error.getMessage().contains("direct buffer memory"));
        assertEquals(1, events.size(), "the observers still see the request");
        assertEquals(500, events.get(0).status());
        assertEquals("/orders", events.get(0).path());
        assertNotNull(events.get(0).requestId());
        assertEquals(null, org.slf4j.MDC.get(VesperaProxyController.MDC_REQUEST_ID), "MDC restored");
    }

    private static ProxyExchange exchange(String method, List<DispatchEvent> events) {
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(ProxyContainerResponseTest.class), List.of(events::add), method, "id-1");
        exchange.mode = DispatchMode.DIRECT;
        exchange.path = "/orders";
        return exchange;
    }

    @Test
    void aLostDirectResponseIsFlaggedHandlerRan() {
        // The stash entry expired before the fetch.
        DirectModeDispatcher expired = new DirectModeDispatcher(true, (
                appName, method, path, query, headers, body, retry, virtualThread) -> {
            throw new VesperaDirectBufferPool.ResponseLostException("expired");
        });
        ProxyExchange exchange = exchange("POST", new ArrayList<>());
        assertThrows(VesperaDirectBufferPool.ResponseLostException.class, () -> expired.dispatch(
                new MockHttpServletResponse(), "_default", "POST", "/orders", null, null, null, false, exchange));
        assertTrue(exchange.handlerRan);

        // No stash handle and no re-run allowed (an unsafe method): 500, handler_ran.
        DirectModeDispatcher stashless = new DirectModeDispatcher(true, (
                appName, method, path, query, headers, body, retry, virtualThread) -> {
            assertFalse(retry, "an unsafe method is never re-run");
            throw new VesperaBridge.BufferTooSmallException(123_456);
        });
        ProxyExchange unsafe = exchange("DELETE", new ArrayList<>());
        VesperaBridge.BufferTooSmallException overflow = assertThrows(
                VesperaBridge.BufferTooSmallException.class, () -> stashless.dispatch(
                        new MockHttpServletResponse(), "_default", "DELETE", "/orders", null, null, null,
                        false, unsafe));
        assertTrue(overflow.getMessage().contains("123456"), overflow.getMessage());
        assertTrue(unsafe.handlerRan);

        // Without an exchange (direct calls) the flag goes through the response wrapper.
        ProxyExchange viaResponse = exchange("PUT", new ArrayList<>());
        ProxyServletResponse wrapper = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        wrapper.exchange = viaResponse;
        assertThrows(VesperaBridge.BufferTooSmallException.class, () -> stashless.dispatch(
                wrapper, "_default", "PUT", "/orders", null, null, null, false, null));
        assertTrue(viaResponse.handlerRan);
    }

    private static byte[] wire(int bodyLen) {
        byte[] header = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}".getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocate(4 + header.length + bodyLen);
        wire.putInt(header.length).put(header);
        return wire.array();
    }

    @Test
    void theJavaSideBufferedResponseCapFlagsHandlerRan() {
        ProxyExchange sync = exchange("POST", new ArrayList<>());
        ProxyServletResponse response = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        response.exchange = sync;
        VesperaProxyController.rejectOversizedBufferedResponse(wire(10), 10, response);
        assertFalse(sync.handlerRan, "within the cap");
        ResponseStatusException overCap = assertThrows(ResponseStatusException.class,
                () -> VesperaProxyController.rejectOversizedBufferedResponse(wire(11), 10, response));
        assertEquals(500, overCap.getStatusCode().value());
        assertTrue(sync.handlerRan);

        // The ASYNC entity builder applies the same check.
        ProxyExchange async = exchange("POST", new ArrayList<>());
        ProxyServletResponse asyncResponse = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        asyncResponse.exchange = async;
        assertThrows(ResponseStatusException.class, () -> AsyncProxyResponses
                .buildCappedAsyncResponseEntity(wire(11), "POST", 10, asyncResponse));
        assertTrue(async.handlerRan);
        // No wrapper at hand: still the 500.
        assertThrows(ResponseStatusException.class, () -> AsyncProxyResponses
                .buildCappedAsyncResponseEntity(wire(11), "POST", 10, null));
    }

    @Test
    void theSingleCopyReadNeverAllocatesMoreThanTheBuiltInGate() {
        long raisedGate = 16L * 1024 * 1024;
        MockHttpServletRequest request = new MockHttpServletRequest("POST", "/upload");
        request.setContentType("application/json");
        request.setContent(new byte[(int) ProxyRequestBody.EXACT_READ_GATE]);
        assertTrue(ProxyRequestBody.singleCopy(request, RequestShape.fresh(request), 0, raisedGate));
        request.setContent(new byte[(int) ProxyRequestBody.EXACT_READ_GATE + 1]);
        assertFalse(ProxyRequestBody.singleCopy(request, RequestShape.fresh(request), 0, raisedGate),
                "a user-raised SYNC gate does not raise the up-front allocation");
        request.setContent(new byte[2048]);
        assertFalse(ProxyRequestBody.singleCopy(request, RequestShape.fresh(request), 0, 1024),
                "a lowered gate still applies");
    }

    @Test
    void pooledHeaderArraysComeBackWhenTheRequestEnds() {
        // transfer-encoding is replayed but not recorded (hop-by-hop): the entries
        // after it are recorded one slot down, and the last slot keeps a stale pair.
        byte[] header = ("{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"application/json\","
                + "\"transfer-encoding\":\"chunked\",\"x-a\":\"1\",\"x-b\":\"2\"},\"metadata\":{}}").getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocateDirect(4 + header.length);
        wire.putInt(header.length).put(header).flip();
        BridgeThreadState state = BridgeThreadState.current();

        String[] firstNames = null;
        for (int request = 0; request < 3; request++) {
            ProxyServletResponse response = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
            WireResponseWriter.applyDirectHeaderAndPositionBody(wire.duplicate(), response, "GET", state);
            HeaderPolicy.ResponseHeaderAccumulator pooled =
                    (HeaderPolicy.ResponseHeaderAccumulator) state.accumulator;
            assertEquals(0, pooled.names.length, "lent to the response while the request runs");
            assertEquals("2", response.getHeader("x-b"));
            // A proxy error while the request runs still drops exactly what the proxy wrote.
            if (request == 1) {
                response.resetProxyOutput();
                assertFalse(response.containsHeader("x-b"));
            }
            response.returnWrittenStorage();
            response.returnWrittenStorage(); // idempotent
            assertEquals(8, pooled.names.length, "back in the pool");
            for (int i = 0; i < pooled.names.length; i++) {
                assertEquals(null, pooled.names[i], "no response data is retained");
                assertEquals(null, pooled.values[i]);
            }
            if (firstNames == null) {
                firstNames = pooled.names;
            } else {
                assertSame(firstNames, pooled.names, "the same arrays serve every request");
            }
        }

        // An accumulator that is not pooled (SYNC, ASYNC, streaming) keeps the old ownership:
        // the response owns the arrays for as long as it lives.
        ProxyServletResponse async = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        HeaderPolicy.ResponseHeaderAccumulator own = new HeaderPolicy.ResponseHeaderAccumulator();
        own.accept("x-late", "v");
        HeaderPolicy.addServletResponseHeaders(async, own);
        async.returnWrittenStorage();
        async.resetProxyOutput();
        assertFalse(async.containsHeader("x-late"), "the record survived returnWrittenStorage");
    }

    private static ByteBuffer headerWire(String headersJson) {
        byte[] header = ("{\"v\":1,\"status\":200,\"headers\":{" + headersJson + "},\"metadata\":{}}")
                .getBytes(StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocateDirect(4 + header.length);
        wire.putInt(header.length).put(header).flip();
        return wire;
    }

    private static void assertAllNull(HeaderPolicy.ResponseHeaderAccumulator pooled, String when) {
        for (int i = 0; i < pooled.names.length; i++) {
            assertEquals(null, pooled.names[i], when + ": name slot " + i);
            assertEquals(null, pooled.values[i], when + ": value slot " + i);
        }
    }

    /**
     * Only the slots a request can have written are cleared when the arrays come
     * back (a 64-slot pair kept from one response with many headers is not
     * cleared in full for every later request), and that is still every one of
     * them: after a response with many headers, after a small one in the large
     * arrays, and when a second header was applied to the same response.
     */
    @Test
    void pooledHeaderArraysAreClearedExactlyAsFarAsTheyWereFilled() {
        BridgeThreadState state = BridgeThreadState.current();
        StringBuilder many = new StringBuilder("\"transfer-encoding\":\"chunked\"");
        for (int i = 0; i < 40; i++) {
            many.append(",\"x-h").append(i).append("\":\"v").append(i).append('\"');
        }
        ProxyServletResponse large = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        WireResponseWriter.applyDirectHeaderAndPositionBody(headerWire(many.toString()), large, "GET", state);
        HeaderPolicy.ResponseHeaderAccumulator pooled = (HeaderPolicy.ResponseHeaderAccumulator) state.accumulator;
        assertEquals("v39", large.getHeader("x-h39"));
        large.returnWrittenStorage();
        assertEquals(64, pooled.names.length, "41 headers: the pair grew to 64 slots and is kept");
        assertAllNull(pooled, "after the large response");
        String[] kept = pooled.names;

        // A small response in the large arrays; the hop-by-hop header leaves a stale last slot.
        ProxyServletResponse small = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        WireResponseWriter.applyDirectHeaderAndPositionBody(headerWire(
                "\"content-type\":\"text/plain\",\"keep-alive\":\"timeout=5\",\"x-a\":\"1\""), small, "GET", state);
        small.returnWrittenStorage();
        assertSame(kept, pooled.names, "the same arrays");
        assertAllNull(pooled, "after a small response");

        // Two headers on one response: the first is adopted (9 entries, 7 of
        // them recorded), the second is replayed into the same record without
        // being adopted. Whatever the pool holds afterwards holds no string.
        ProxyServletResponse twice = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        StringBuilder first = new StringBuilder("\"connection\":\"close\"");
        for (int i = 0; i < 8; i++) {
            first.append(",\"te").append(i == 0 ? "" : "x" + i).append("\":\"t").append(i).append('\"');
        }
        WireResponseWriter.applyDirectHeaderAndPositionBody(headerWire(first.toString()), twice, "GET", state);
        WireResponseWriter.applyDirectHeaderAndPositionBody(headerWire("\"x-b\":\"2\""), twice, "GET", state);
        twice.returnWrittenStorage();
        assertAllNull(pooled, "after two headers on one response");
        assertAllNull((HeaderPolicy.ResponseHeaderAccumulator) state.accumulator, "the pooled accumulator");
    }
}
