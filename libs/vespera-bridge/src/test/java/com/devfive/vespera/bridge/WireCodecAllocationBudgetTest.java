package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.Map;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;

/**
 * Allocation budgets of the wire codec itself: a request header is encoded, and
 * a response header applied to a servlet response, without any garbage of its
 * own; only what the caller keeps is allocated.
 */
class WireCodecAllocationBudgetTest {

    private static final byte[] BODY = "{\"id\":1}".getBytes(StandardCharsets.UTF_8);
    /** What a JSON handler answers. */
    private static final byte[] TYPICAL =
            ServletProxyFakes.wire("\"content-length\":\"8\",\"content-type\":\"application/json\"", BODY);
    /** With an ETag: a quoted string, so its JSON form is full of escapes. */
    private static final byte[] ETAG = ServletProxyFakes.wire("\"content-length\":\"8\",\"content-type\":"
            + "\"application/json\",\"etag\":\"\\\"5d8c72a5edda8d6a\\\"\"", BODY);

    /** The headers a browser sends, lower-cased as the servlet proxy does before the encoder sees them. */
    private static final VesperaBridge.HeaderSource BROWSER = new VesperaBridge.HeaderSource() {
        private final String[] pairs = new String[2 * ServletProxyFakes.BROWSER_HEADERS.length];

        {
            for (int i = 0; i < pairs.length; i += 2) {
                String[] header = ServletProxyFakes.BROWSER_HEADERS[i / 2];
                pairs[i] = header[0].toLowerCase(java.util.Locale.ROOT);
                pairs[i + 1] = header[1];
            }
        }

        @Override
        public void writeTo(VesperaBridge.HeaderSink sink) {
            for (int i = 0; i < pairs.length; i += 2) {
                sink.put(pairs[i], pairs[i + 1]);
            }
        }

        @Override
        public String remoteAddr() {
            return "203.0.113.7:51234";
        }

        @Override
        public String scheme() {
            return "https";
        }
    };

    private final ServletProxyFakes.Response response = new ServletProxyFakes.Response();

    @AfterEach
    void clear() {
        BridgeThreadState.clear();
    }

    @Test
    void anEncodedRequestIsItsWireArrayAndNothingElse() throws Exception {
        int wire = VesperaWireCodec.encodeRequest(null, "GET", "/api/users/7", "page=2", BROWSER, null).length;
        AllocationBudget.assertWithin("encode GET", 0, AllocationBudget.bytesPerOp(() ->
                VesperaWireCodec.encodeRequest(null, "GET", "/api/users/7", "page=2", BROWSER, null))
                - AllocationBudget.bytesPerOp(() -> sink = new byte[wire]));
        // From a Map: no iterator, nor the entry a read-only view wraps around each header.
        Map<String, String> map = new LinkedHashMap<>();
        BROWSER.writeTo(map::put);
        Map<String, String> headers = java.util.Collections.unmodifiableMap(map);
        int fromMap = VesperaBridge.encodeRequest("GET", "/api/users/7", "page=2", headers, null).length;
        AllocationBudget.assertWithin("encode GET from a Map", 0, AllocationBudget.bytesPerOp(() ->
                VesperaBridge.encodeRequest("GET", "/api/users/7", "page=2", headers, null))
                - AllocationBudget.bytesPerOp(() -> sink = new byte[fromMap]));
    }

    private byte[] sink;

    /** Everything around the native call: encode into the pooled buffer, response header out of it. */
    @Test
    void aPooledDispatchAllocatesNothing() throws Exception {
        BridgeThreadState state = BridgeThreadState.current();
        VesperaDirectBufferPool.DirectDispatcher canned = (in, inLen, out) -> {
            out.put(0, TYPICAL, 0, TYPICAL.length);
            return TYPICAL.length;
        };
        AllocationBudget.assertWithin("pooled dispatch", 0, () -> {
            ByteBuffer wire = VesperaDirectBufferPool.dispatchDirectPooledForBench(state, null, "GET",
                    "/api/users/7", "page=2", BROWSER, (byte[]) null, true, canned);
            assertEquals(BODY.length,
                    WireResponseWriter.applyDirectHeaderAndPositionBody(wire, response.recycle(), "GET", state));
        });
        assertEquals(200, response.status);
    }

    /** SYNC and streaming share the pooled accumulator and reader with DIRECT (184 bytes per response without). */
    @Test
    void aBufferedResponseIsWrittenWithoutGarbage() throws Exception {
        BridgeThreadState.current();
        AllocationBudget.assertWithin("write SYNC response", 0,
                () -> WireResponseWriter.writeWireResponse(TYPICAL, response.recycle(), "GET"));
        assertEquals(200, response.status);
        // The value the servlet API is given: a String of 18 chars (24 + 40).
        AllocationBudget.assertWithin("write SYNC response with an ETag", 64,
                () -> WireResponseWriter.writeWireResponse(ETAG, response.recycle(), "GET"));
        AllocationBudget.assertWithin("apply a streamed response's header", 0,
                () -> WireResponseWriter.applyDecodedHeader(TYPICAL, response.recycle(), "GET"));
    }

    @Test
    void aDecodedResponseIsItsMapsStringsAndBodyView() throws Exception {
        BridgeThreadState.current();
        AllocationBudget.assertWithin("decodeResponse", 400, () -> VesperaBridge.decodeResponse(TYPICAL));
        AllocationBudget.assertWithin("decodeResponse with an ETag", 464, () -> VesperaBridge.decodeResponse(ETAG));
    }

    /** The per-request cleanup some hosts install: nothing to drop must cost nothing. */
    @Test
    void clearingAThreadThatHoldsNothingAllocatesNothing() throws Exception {
        AllocationBudget.assertWithin("clearCurrentThreadBuffers", 0, VesperaBridge::clearCurrentThreadBuffers);
    }
}
