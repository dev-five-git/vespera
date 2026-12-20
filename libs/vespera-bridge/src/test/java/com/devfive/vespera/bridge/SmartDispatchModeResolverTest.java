package com.devfive.vespera.bridge;

import jakarta.servlet.http.HttpServletRequest;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;

/** Pure-Java gating tests for {@link SmartDispatchModeResolver}. */
class SmartDispatchModeResolverTest {

    private final SmartDispatchModeResolver resolver = new SmartDispatchModeResolver();

    private static HttpServletRequest request(String method, long contentLength) {
        MockHttpServletRequest req = new MockHttpServletRequest(method, "/x");
        if (contentLength >= 0) {
            // MockHttpServletRequest derives getContentLengthLong() from
            // the content array length, not the header.
            req.setContent(new byte[(int) contentLength]);
        }
        return req;
    }

    @Test
    void smallSafeRequestUsesDirect() {
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("GET", 128)));
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("HEAD", 0)));
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("OPTIONS",
                        SmartDispatchModeResolver.DEFAULT_MAX_DIRECT_BYTES)));
    }

    @Test
    void smallUnsafeIdempotentRequestsUseDirectOnPlatformThreads() {
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("PUT", 128)));
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("DELETE", 128)));
    }

    @Test
    void smallNonIdempotentRequestsUseDirectOnPlatformThreads() {
        // The pooled DIRECT path never re-runs the handler (an overflow is
        // fetched or streamed from the native stash): safe for POST/PATCH.
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("POST", 128)));
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("PATCH", 128)));
    }

    @Test
    void bodylessGetWithoutContentLengthUsesDirect() {
        // The common GET shape: no body, no Content-Length header.
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        assertEquals(DispatchMode.DIRECT, resolver.resolveMode(req));
    }

    @Test
    void chunkedTransferEncodingFallsBackToStreaming() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        req.addHeader("Transfer-Encoding", "chunked");
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING, resolver.resolveMode(req));
    }

    @Test
    void lengthlessNonIdempotentFallsBackToStreaming() {
        // POST without Content-Length: body cannot be ruled out.
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING, resolver.resolveMode(req));
    }

    @Test
    void oversizedNonIdempotentFallsBackToStreaming() {
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("POST",
                        SmartDispatchModeResolver.DEFAULT_MAX_DIRECT_BYTES + 1)));
    }

    @Test
    void oversizedUnsafeIdempotentRequestsFallBackToStreaming() {
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("PUT",
                        SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES + 1)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("DELETE",
                        SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES + 1)));
    }

    @Test
    void oversizedRequestFallsBackToStreaming() {
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("GET",
                        SmartDispatchModeResolver.DEFAULT_MAX_DIRECT_BYTES + 1)));
    }

    @Test
    void customCapIsHonoured() {
        SmartDispatchModeResolver tight = new SmartDispatchModeResolver(64);
        assertEquals(DispatchMode.DIRECT, tight.resolveMode(request("GET", 64)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                tight.resolveMode(request("GET", 65)));
    }

    @Test
    void negativeCapRejected() {
        assertThrows(IllegalArgumentException.class,
                () -> new SmartDispatchModeResolver(-1));
    }

    @Test
    void mediumSafeRequestUsesDirectAfterGateRaise() {
        // Above the old 256 KiB gate, within the raised 1 MiB DIRECT gate:
        // with the 2 MiB retain cap, DIRECT beats streaming through 1 MiB.
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(request("GET", 1024 * 1024)));
    }

    @Test
    void resolveModeDoesNotMutateRequestAttributesOnSafeHotPath() {
        // Neither entry point stores anything on the request: the shape is
        // computed (or passed in by the controller), never written back as an
        // attribute (on Tomcat a setAttribute also notifies attribute listeners),
        // and the controller passes the virtual-thread flag in.
        MockHttpServletRequest controllerPath = new MockHttpServletRequest("GET", "/x");
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(controllerPath, RequestShape.from(controllerPath), false));
        assertEquals(java.util.List.of(), java.util.Collections.list(controllerPath.getAttributeNames()));

        MockHttpServletRequest legacyPath = new MockHttpServletRequest("GET", "/x");
        assertEquals(DispatchMode.DIRECT, resolver.resolveMode(legacyPath, false));
        assertEquals(java.util.List.of(), java.util.Collections.list(legacyPath.getAttributeNames()));

        MockHttpServletRequest publicPath = new MockHttpServletRequest("GET", "/x");
        assertEquals(DispatchMode.DIRECT, resolver.resolveMode(publicPath));
        assertEquals(java.util.List.of(), java.util.Collections.list(publicPath.getAttributeNames()));

        // A shape the proxy captured for a custom resolver is reused, not recomputed.
        MockHttpServletRequest captured = new MockHttpServletRequest("GET", "/x");
        RequestShape shape = RequestShape.capture(captured);
        assertSame(shape, RequestShape.from(captured));
    }

    @Test
    void mediumNonIdempotentStaysOnSyncGateThenStreams() {
        // SYNC gate stays at 256 KiB (independent of the DIRECT gate): at the
        // gate POST/PATCH use DIRECT (SYNC on a virtual thread), above it they stream —
        // buffered modes lose to streaming for larger bodies.
        assertEquals(DispatchMode.DIRECT,
                resolver.resolveMode(
                        request("POST", SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("POST", 512 * 1024)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                resolver.resolveMode(request("PATCH", 512 * 1024)));
    }

    @Test
    void independentDirectAndSyncGatesAreHonoured() {
        // DIRECT gate 600 KiB (safe), SYNC gate 100 KiB (unsafe).
        SmartDispatchModeResolver split =
                new SmartDispatchModeResolver(600 * 1024, 100 * 1024);
        assertEquals(DispatchMode.DIRECT, split.resolveMode(request("GET", 600 * 1024)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                split.resolveMode(request("GET", 600 * 1024 + 1)));
        assertEquals(DispatchMode.DIRECT, split.resolveMode(request("PUT", 100 * 1024)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                split.resolveMode(request("PUT", 100 * 1024 + 1)));
        assertEquals(DispatchMode.DIRECT, split.resolveMode(request("POST", 100 * 1024)));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                split.resolveMode(request("POST", 100 * 1024 + 1)));
    }

    @Test
    void negativeSyncCapRejected() {
        assertThrows(IllegalArgumentException.class,
                () -> new SmartDispatchModeResolver(256 * 1024, -1));
    }

    /**
     * On a platform thread a safe request takes DIRECT, whose overflow is
     * streamed from the native stash (a large download, an SSE stream
     * without {@code Accept: text/event-stream}). The virtual-thread
     * buffered path has no such fallback, so safe requests stream their
     * response there instead of failing at max-buffered-response-bytes.
     */
    @Test
    void safeRequestOnVirtualThreadStreamsTheResponseWithinTheDirectGate() {
        SmartDispatchModeResolver split = new SmartDispatchModeResolver(1024, 128);

        assertEquals(DispatchMode.STREAMING,
                split.resolveMode(request("GET", 128), true));
        assertEquals(DispatchMode.STREAMING,
                split.resolveMode(request("GET", 1024), true));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                split.resolveMode(request("GET", 1025), true));
        assertEquals(DispatchMode.STREAMING,
                split.resolveMode(new MockHttpServletRequest("GET", "/x"), true));
        assertEquals(DispatchMode.STREAMING,
                split.resolveMode(new MockHttpServletRequest("HEAD", "/x"), true));
        // Unsafe requests take SYNC on a virtual thread (DIRECT on platform threads).
        assertEquals(DispatchMode.SYNC, split.resolveMode(request("POST", 128), true));
        // Platform threads are unchanged.
        assertEquals(DispatchMode.DIRECT, split.resolveMode(request("GET", 128), false));
    }

    @Test
    void parkingOptInKeepsBufferedSyncForSmallSafeRequestsOnVirtualThreads() {
        SmartDispatchModeResolver parking = new SmartDispatchModeResolver(1024, 128, true);

        assertEquals(DispatchMode.SYNC, parking.resolveMode(request("GET", 128), true));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                parking.resolveMode(request("GET", 129), true));
        assertEquals(DispatchMode.SYNC,
                parking.resolveMode(new MockHttpServletRequest("GET", "/x"), true));
        assertEquals(DispatchMode.DIRECT, parking.resolveMode(request("GET", 128), false));
    }

    @Test
    void zeroGatesStillAcceptExplicitlyEmptyRequests() {
        SmartDispatchModeResolver zero = new SmartDispatchModeResolver(0, 0);

        assertEquals(DispatchMode.DIRECT, zero.resolveMode(request("GET", 0), false));
        assertEquals(DispatchMode.DIRECT, zero.resolveMode(request("POST", 0), false));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                zero.resolveMode(request("POST", 1), false));
    }

    @org.junit.jupiter.params.ParameterizedTest
    @org.junit.jupiter.params.provider.CsvSource(delimiter = '|', nullValues = "NULL", value = {
            "text/event-stream|true",
            "Text/Event-Stream; charset=utf-8|true",
            "application/json, text/event-stream;q=0.5|true",
            "application/x-ndjson|true",
            "application/stream+json|true",
            "text/event-stream;q=0|false",
            "text/event-stream;q=0.0;level=1|false",
            "text/event-stream;level=1;q=bogus|true",
            "application/json|false",
            "*/*|false",
            "text/event-streaming|false",
            "NULL|false",
    })
    void streamingAcceptsAreRecognised(String accept, boolean expected) {
        assertEquals(expected, SmartDispatchModeResolver.acceptsStreaming(accept));
    }

    @Test
    void eventStreamAcceptStreamsTheResponse() {
        MockHttpServletRequest get = new MockHttpServletRequest("GET", "/events");
        get.addHeader("Accept", "text/event-stream");
        assertEquals(DispatchMode.STREAMING, resolver.resolveMode(get));
        assertEquals(DispatchMode.STREAMING, resolver.resolveMode(get, true));

        MockHttpServletRequest post = (MockHttpServletRequest) request("POST", 128);
        post.addHeader("Accept", "application/x-ndjson");
        assertEquals(DispatchMode.STREAMING, resolver.resolveMode(post));

        MockHttpServletRequest big = (MockHttpServletRequest) request(
                "POST", SmartDispatchModeResolver.DEFAULT_MAX_SYNC_BYTES + 1);
        big.addHeader("Accept", "text/event-stream");
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING, resolver.resolveMode(big));
    }

    /**
     * RFC 9110 section 5.3: repeated Accept field lines are one comma-joined
     * value. A streaming range on a later line must still stream; the first
     * line alone (getHeader) used to miss it and buffer the request.
     */
    @Test
    void streamingRangeOnALaterAcceptLineStillStreams() {
        MockHttpServletRequest split = new MockHttpServletRequest("GET", "/events");
        split.addHeader("Accept", "application/json");
        split.addHeader("Accept", "text/event-stream");
        assertEquals(DispatchMode.STREAMING, resolver.resolveMode(split));
        assertEquals(DispatchMode.STREAMING, resolver.resolveMode(split, true));

        MockHttpServletRequest json = new MockHttpServletRequest("GET", "/events");
        json.addHeader("Accept", "application/json");
        json.addHeader("Accept", "text/plain");
        assertNotEquals(DispatchMode.STREAMING, resolver.resolveMode(json));
    }

    @Test
    void acceptValueJoinsEveryFieldLineAndIsNullWhenAbsent() {
        assertNull(SmartDispatchModeResolver.acceptValue(null));
        assertNull(SmartDispatchModeResolver.acceptValue(java.util.Collections.emptyEnumeration()));
        assertEquals("application/json, text/event-stream", SmartDispatchModeResolver.acceptValue(
                java.util.Collections.enumeration(java.util.List.of("application/json", "text/event-stream"))));
    }

    /** One field line is returned as is (no join, no copy); three lines join in order. */
    @Test
    void acceptValueReturnsASingleLineAsIsAndJoinsThreeInOrder() {
        String only = "text/event-stream";
        assertSame(only, SmartDispatchModeResolver.acceptValue(
                java.util.Collections.enumeration(java.util.List.of(only))));
        assertEquals("a/b, c/d, text/event-stream", SmartDispatchModeResolver.acceptValue(
                java.util.Collections.enumeration(java.util.List.of("a/b", "c/d", "text/event-stream"))));
        // A null line renders as "null", exactly as String.join did.
        assertEquals("null", SmartDispatchModeResolver.acceptValue(
                java.util.Collections.enumeration(java.util.Collections.singletonList((String) null))));
        assertEquals("a/b, null", SmartDispatchModeResolver.acceptValue(
                java.util.Collections.enumeration(java.util.Arrays.asList("a/b", null))));
    }
}
