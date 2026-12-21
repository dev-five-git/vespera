package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.mock.web.MockHttpServletResponse;

/**
 * A DIRECT request whose finished response is kept on the Rust side (an
 * event stream or an over-cap body) is streamed from the stash, and the
 * exchange must record the mode that actually ran: STREAMING.
 */
class DirectModeDispatcherStashTest {

    /** Fake stash that only records the calls; the streamed bytes are irrelevant here. */
    private static final class RecordingOps implements DirectStash.Ops {
        final List<String> calls = new CopyOnWriteArrayList<>();

        @Override
        public int fetch(long token, ByteBuffer out) {
            calls.add("fetch");
            return -1;
        }

        @Override
        public void stream(long token, Consumer<byte[]> headerConsumer, OutputStream out) {
            calls.add("stream");
        }

        @Override
        public void discard(long token) {
            calls.add("discard");
        }
    }

    @Test
    void aStashedOverflowIsRecordedAsStreamingNotDirect() throws Exception {
        RecordingOps ops = new RecordingOps();
        // The native side kept a finished event-stream response: no re-run,
        // the stash is streamed. The pooled seam throws what the real path throws.
        DirectModeDispatcher dispatcher = new DirectModeDispatcher(true, (
                appName, method, path, query, headers, body, retry, virtualThread) -> {
            throw new StashedOverflowException(100, 7L, true, ops);
        });
        List<DispatchEvent> events = new CopyOnWriteArrayList<>();
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(DirectModeDispatcherStashTest.class),
                List.of(events::add), "GET", "request-1");
        // The controller records DIRECT before the dispatch; the stash path must overwrite it.
        exchange.mode = DispatchMode.DIRECT;
        exchange.path = "/events";

        MockHttpServletResponse response = new MockHttpServletResponse();
        dispatcher.dispatch(
                response, "_default", "GET", "/events", null, null, null,
                false, exchange);
        exchange.complete(200, false);

        assertEquals(List.of("stream"), ops.calls, "streamed from the stash, handler not re-run");
        assertEquals(1, events.size());
        assertEquals(DispatchMode.STREAMING, events.get(0).mode());
    }

    /**
     * The response stream cannot be had (a filter already took the writer):
     * nobody will stream the stashed response, so it is released at once
     * instead of sitting in the native stash until its TTL.
     */
    @Test
    void aStashedOverflowThatCannotBeStreamedIsDiscarded() {
        RecordingOps ops = new RecordingOps();
        DirectModeDispatcher dispatcher = new DirectModeDispatcher(true, (
                appName, method, path, query, headers, body, retry, virtualThread) -> {
            throw new StashedOverflowException(100, 7L, false, ops);
        });
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(DirectModeDispatcherStashTest.class), List.of(), "POST", "request-2");
        MockHttpServletResponse response = new MockHttpServletResponse() {
            @Override
            public jakarta.servlet.ServletOutputStream getOutputStream() {
                throw new IllegalStateException("getWriter() has already been called for this response");
            }
        };
        IllegalStateException failure = org.junit.jupiter.api.Assertions.assertThrows(IllegalStateException.class,
                () -> dispatcher.dispatch(response, "_default", "POST", "/export", null, null, null, false, exchange));
        assertEquals("getWriter() has already been called for this response", failure.getMessage());
        assertEquals(List.of("discard"), ops.calls, "released, not left to expire");
        org.junit.jupiter.api.Assertions.assertTrue(exchange.handlerRan, "the handler ran and its response is lost");
    }

    /**
     * The heap fallback (a virtual thread, a request beyond the pool cap) hands
     * back a whole buffered response in a byte[], like SYNC: it gets SYNC's
     * fallback cap instead of being written out whatever its size.
     */
    @Test
    void theHeapFallbackResponseGetsTheBufferedResponseCap() throws Exception {
        byte[] header = "{\"v\":1,\"status\":200,\"headers\":{},\"metadata\":{}}"
                .getBytes(java.nio.charset.StandardCharsets.UTF_8);
        ByteBuffer wire = ByteBuffer.allocate(4 + header.length + 11);
        wire.putInt(header.length).put(header).put(new byte[11]).flip();
        DirectModeDispatcher dispatcher = new DirectModeDispatcher(true, (
                appName, method, path, query, headers, body, retry, virtualThread) -> wire.duplicate());
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(DirectModeDispatcherStashTest.class), List.of(), "POST", "request-3");

        dispatcher.maxBufferedResponseBytes = 11;
        MockHttpServletResponse fits = new MockHttpServletResponse();
        dispatcher.dispatch(fits, "_default", "POST", "/a", null, null, null, true, exchange);
        assertEquals(11, fits.getContentAsByteArray().length);

        dispatcher.maxBufferedResponseBytes = 10;
        MockHttpServletResponse over = new MockHttpServletResponse();
        org.springframework.web.server.ResponseStatusException rejected = org.junit.jupiter.api.Assertions.assertThrows(
                org.springframework.web.server.ResponseStatusException.class,
                () -> dispatcher.dispatch(over, "_default", "POST", "/a", null, null, null, true, exchange));
        assertEquals(500, rejected.getStatusCode().value());
        assertEquals(0, over.getContentAsByteArray().length, "nothing of the oversized response was written");

        // No cap configured (a hand-built dispatcher): as before.
        dispatcher.maxBufferedResponseBytes = 0;
        MockHttpServletResponse uncapped = new MockHttpServletResponse();
        dispatcher.dispatch(uncapped, "_default", "POST", "/a", null, null, null, true, exchange);
        assertEquals(11, uncapped.getContentAsByteArray().length);
    }
}
