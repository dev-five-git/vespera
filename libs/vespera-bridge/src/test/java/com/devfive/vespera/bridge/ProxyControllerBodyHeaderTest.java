package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.LinkedHashMap;
import org.junit.jupiter.api.Test;
import org.springframework.core.io.Resource;
import org.springframework.http.ResponseEntity;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.web.server.ResponseStatusException;

/**
 * B4 (duplicate request-header joining, no longer silently dropped) and
 * P1 (provably-bodyless requests skip the servlet InputStream read).
 */
class ProxyControllerBodyHeaderTest {

    // ── B4: collectHeaders joins repeated header values ──────────────────

    @Test
    void duplicateHeadersAreCommaJoined() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        req.addHeader("Accept", "text/html");
        req.addHeader("Accept", "application/json");
        Map<String, String> headers = HeaderPolicy.collectHeaders(req);
        assertEquals("text/html, application/json", headers.get("accept"));
    }

    // ── C-2: async executor backpressure (AbortPolicy → 503) ─────────────

    @Test
    void asyncRejectionMapsTo503AndOtherFailuresBecomePlainTextErrors() {
        // CompletableFuture delivers an executor rejection wrapped in a
        // CompletionException. asyncFailureToResponse must turn that into a 503
        // backpressure response (instead of letting the heavy wire build run on
        // a Rust Tokio worker, the CallerRunsPolicy hazard this replaces); every
        // OTHER failure becomes the proxy's plain-text error (never Spring's
        // /error page).
        Throwable rejected = new java.util.concurrent.CompletionException(
                new java.util.concurrent.RejectedExecutionException("queue full"));
        assertTrue(AsyncProxyResponses.isRejectedExecution(rejected));
        assertFalse(AsyncProxyResponses.isRejectedExecution(new RuntimeException("boom")));

        ResponseEntity<?> resp = AsyncProxyResponses.asyncFailureToResponse(rejected);
        assertEquals(503, resp.getStatusCode().value());
        assertEquals("text/plain;charset=utf-8", resp.getHeaders().getContentType().toString());

        ResponseEntity<?> boom = AsyncProxyResponses.asyncFailureToResponse(
                new java.util.concurrent.CompletionException(new RuntimeException("boom")));
        assertEquals(500, boom.getStatusCode().value());
        assertEquals("vespera dispatch failed",
                new String((byte[]) boom.getBody(), StandardCharsets.UTF_8));

        ResponseEntity<?> tooLarge = AsyncProxyResponses.asyncFailureToResponse(
                new ResponseStatusException(org.springframework.http.HttpStatusCode.valueOf(413), "big"));
        assertEquals(413, tooLarge.getStatusCode().value());
        assertEquals("big", new String((byte[]) tooLarge.getBody(), StandardCharsets.UTF_8));

        // A native future cancelled because the request already ended
        // (timeout / disconnect): a quiet 503 that is never sent.
        for (Throwable cancelled : new Throwable[] {
                new java.util.concurrent.CancellationException(),
                new java.util.concurrent.CompletionException(
                        new java.util.concurrent.CancellationException())}) {
            ResponseEntity<?> gone = AsyncProxyResponses.asyncFailureToResponse(cancelled);
            assertEquals(503, gone.getStatusCode().value());
            assertEquals("vespera: dispatch cancelled",
                    new String((byte[]) gone.getBody(), StandardCharsets.UTF_8));
        }
    }

    @Test
    void asyncErrorEntitiesEchoTheRequestId() {
        ProxyServletResponse proxied = new ProxyServletResponse(
                new MockHttpServletResponse(), "X-Request-Id", "req-7");
        for (Throwable failure : new Throwable[] {
                new java.util.concurrent.CompletionException(
                        new java.util.concurrent.RejectedExecutionException("queue full")),
                new RuntimeException("boom"),
                new ResponseStatusException(org.springframework.http.HttpStatusCode.valueOf(500), "too big"),
                new java.util.concurrent.CancellationException()}) {
            ResponseEntity<?> entity = AsyncProxyResponses.asyncFailureToResponse(failure, proxied);
            assertEquals("req-7", entity.getHeaders().getFirst("X-Request-Id"), failure.toString());
            assertEquals("text/plain;charset=utf-8", entity.getHeaders().getContentType().toString());
        }
        // Request ids disabled: no header.
        ProxyServletResponse noIds = new ProxyServletResponse(new MockHttpServletResponse(), null, null);
        assertNull(AsyncProxyResponses.asyncFailureToResponse(new RuntimeException("x"), noIds)
                .getHeaders().getFirst("X-Request-Id"));
        assertNull(AsyncProxyResponses.asyncFailureToResponse(new RuntimeException("x"), null)
                .getHeaders().getFirst("X-Request-Id"));
    }

    // ── ASYNC buffered-response cap parity with SYNC ─────────────────────

    /** Build a wire response {@code [u32 BE headerLen | header JSON | body]}. */
    private static byte[] wireResponseWithBody(int bodyLen) {
        String json =
                "{\"v\":1,\"status\":200,\"headers\":{\"content-type\":\"application/json\"},"
                        + "\"metadata\":{\"version\":\"0.1.0\"}}";
        byte[] hb = json.getBytes(StandardCharsets.UTF_8);
        byte[] body = new byte[bodyLen];
        java.util.Arrays.fill(body, (byte) 'x');
        ByteBuffer buf = ByteBuffer.allocate(4 + hb.length + bodyLen);
        buf.putInt(hb.length);
        buf.put(hb);
        buf.put(body);
        return buf.array();
    }

    @Test
    void asyncResponseEnforcesMaxBufferedResponseCap() {
        // A custom DispatchModeResolver returning ASYNC must honour the same
        // max-buffered-response cap as SYNC (dispatchSync), or it heap-buffers
        // an unbounded Rust response. The capped builder the async flow now
        // uses rejects an oversized body with 500 (a server-side limit, not
        // the request-size 413), lets a within-cap body
        // through, and treats cap = 0 as unlimited (never rejects).
        byte[] oversized = wireResponseWithBody(100);
        ResponseStatusException tooLarge = assertThrows(
                ResponseStatusException.class,
                () -> AsyncProxyResponses.buildCappedAsyncResponseEntity(oversized, "GET", 10, null));
        assertEquals(500, tooLarge.getStatusCode().value());

        byte[] small = wireResponseWithBody(5);
        ResponseEntity<?> ok =
                AsyncProxyResponses.buildCappedAsyncResponseEntity(small, "GET", 1000, null);
        assertEquals(200, ok.getStatusCode().value());
        assertEquals(5, bodyBytes(ok).length);

        ResponseEntity<?> unlimited =
                AsyncProxyResponses.buildCappedAsyncResponseEntity(oversized, "GET", 0, null);
        assertEquals(200, unlimited.getStatusCode().value());
        assertEquals(100, bodyBytes(unlimited).length);
    }

    private static byte[] bodyBytes(ResponseEntity<?> entity) {
        try (InputStream in = ((Resource) entity.getBody()).getInputStream()) {
            return in.readAllBytes();
        } catch (IOException e) {
            throw new java.io.UncheckedIOException(e);
        }
    }

    @Test
    void duplicateCookieHeadersAreSemicolonJoined() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        req.addHeader("Cookie", "a=1");
        req.addHeader("Cookie", "b=2");
        Map<String, String> headers = HeaderPolicy.collectHeaders(req);
        // RFC 6265bis: Cookie joins with "; ", never ",".
        assertEquals("a=1; b=2", headers.get("cookie"));
    }

    @Test
    void singleValuedHeaderIsUnchanged() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        req.addHeader("X-Trace-Id", "abc123");
        Map<String, String> headers = HeaderPolicy.collectHeaders(req);
        assertEquals("abc123", headers.get("x-trace-id"));
    }

    @Test
    void requestHopByHopAndConnectionNominatedHeadersAreDropped() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        req.addHeader("Connection", "X-Internal-Hop, x-another-hop");
        req.addHeader("X-Internal-Hop", "secret");
        req.addHeader("X-Another-Hop", "secret2");
        req.addHeader("Transfer-Encoding", "chunked");
        req.addHeader("Content-Type", "application/json");
        req.addHeader("X-Trace-Id", "abc123");

        Map<String, String> headers = HeaderPolicy.collectHeaders(req);

        assertFalse(headers.containsKey("connection"));
        assertFalse(headers.containsKey("x-internal-hop"));
        assertFalse(headers.containsKey("x-another-hop"));
        assertFalse(headers.containsKey("transfer-encoding"));
        assertEquals("application/json", headers.get("content-type"));
        assertEquals("abc123", headers.get("x-trace-id"));
    }

    @Test
    void streamingHeaderFastPathMatchesPreviousMergedMapBytesExactly() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x");
        req.addHeader("Connection", "X-Hop");
        req.addHeader("X-Hop", "drop-me");
        req.addHeader("Accept", "text/html");
        req.addHeader("accept", "application/json");
        req.addHeader("Cookie", "a=1");
        req.addHeader("cookie", "b=2");
        req.addHeader("X-Trace-Id", "abc123");

        Map<String, String> previous = previousLinkedHashMapCollect(req);
        byte[] expected = VesperaBridge.encodeRequest(null, "GET", "/x", null, previous, null);
        byte[] actual = VesperaBridge.encodeRequest(null, "GET", "/x", null,
                (VesperaBridge.HeaderSource) sink -> HeaderPolicy.forEachRequestHeader(req, sink),
                null);

        assertArrayEquals(expected, actual);
        assertEquals("text/html, application/json", previous.get("accept"));
        assertEquals("a=1; b=2", previous.get("cookie"));
    }

    /**
     * {@code MockHttpServletRequest} folds {@code Accept}/{@code accept} into one
     * name, so the test above never reaches the merge branch. A container that
     * reports each spelling separately does: the case variants must merge into
     * one lower-cased entry, both inside and past the
     * {@link HeaderPolicy#DUPLICATE_SCAN_LIMIT}-name linear-scan window (with
     * that many fillers the first case variant is checked against the set).
     */
    @Test
    void caseVariantHeaderNamesAreMergedIntoOneEntry() {
        for (int filler : new int[] {0, HeaderPolicy.DUPLICATE_SCAN_LIMIT}) {
            CaseSensitiveHeadersRequest req = new CaseSensitiveHeadersRequest();
            req.add("Connection", "X-Hop");
            req.add("X-Hop", "drop-me");
            for (int i = 0; i < filler; i++) {
                req.add("X-Filler-" + i, "v" + i);
            }
            req.add("Accept", "text/html");
            req.add("Cookie", "a=1");
            req.add("accept", "application/json");
            req.add("cookie", "b=2");
            req.add("COOKIE", "c=3");

            Map<String, String> previous = previousLinkedHashMapCollect(req);
            assertEquals("text/html, application/json", previous.get("accept"));
            assertEquals("a=1; b=2; c=3", previous.get("cookie"));

            Map<String, String> collected = new LinkedHashMap<>();
            HeaderPolicy.forEachRequestHeader(req, (name, value) -> {
                assertNull(collected.put(name, value), "one entry per lower-cased name: " + name);
            });
            assertEquals(previous, collected);
            assertEquals(new java.util.ArrayList<>(previous.keySet()),
                    new java.util.ArrayList<>(collected.keySet()), "first-seen order");
            assertFalse(collected.containsKey("x-hop"));
            assertFalse(collected.containsKey("connection"));

            byte[] expected = VesperaBridge.encodeRequest(null, "GET", "/x", null, previous, null);
            byte[] actual = VesperaBridge.encodeRequest(null, "GET", "/x", null,
                    (VesperaBridge.HeaderSource) sink -> HeaderPolicy.forEachRequestHeader(req, sink),
                    null);
            assertArrayEquals(expected, actual);
        }
    }

    /** Reports header names with their original case, one entry per spelling. */
    private static final class CaseSensitiveHeadersRequest extends MockHttpServletRequest {
        private final Map<String, java.util.List<String>> exact = new LinkedHashMap<>();

        CaseSensitiveHeadersRequest() {
            super("GET", "/x");
        }

        void add(String name, String value) {
            exact.computeIfAbsent(name, n -> new java.util.ArrayList<>()).add(value);
        }

        @Override
        public java.util.Enumeration<String> getHeaderNames() {
            return java.util.Collections.enumeration(exact.keySet());
        }

        @Override
        public java.util.Enumeration<String> getHeaders(String name) {
            return java.util.Collections.enumeration(exact.getOrDefault(name, java.util.List.of()));
        }

        @Override
        public String getHeader(String name) {
            java.util.List<String> values = exact.get(name);
            return values == null ? null : values.get(0);
        }
    }

    private static Map<String, String> previousLinkedHashMapCollect(jakarta.servlet.http.HttpServletRequest req) {
        Map<String, String> merged = new LinkedHashMap<>(32);
        java.util.Enumeration<String> names = req.getHeaderNames();
        java.util.Set<String> connectionTokens = null;
        java.util.Enumeration<String> connections = req.getHeaders("Connection");
        while (connections.hasMoreElements()) {
            connectionTokens = HeaderPolicy.addConnectionTokens(connectionTokens, connections.nextElement());
        }
        while (names.hasMoreElements()) {
            String name = names.nextElement();
            String lowerName = name.toLowerCase(java.util.Locale.ROOT);
            if (!HeaderPolicy.isHopByHopResponseHeader(lowerName)
                    && !HeaderPolicy.isConnectionNominatedHeader(lowerName, connectionTokens)) {
                String value = String.join(
                        lowerName.equals("cookie") ? "; " : ", ",
                        java.util.Collections.list(req.getHeaders(name)));
                merged.merge(lowerName, value, (left, right) ->
                        left + (lowerName.equals("cookie") ? "; " : ", ") + right);
            }
        }
        return merged;
    }

    // ── P1: readBody skips the stream for provably bodyless requests ─────

    @Test
    void bodylessGetWithoutContentLengthReadsEmpty() throws IOException {
        // No Content-Length, no body — definitelyBodyless() is true, so the
        // servlet InputStream is never touched.
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/x") {
            @Override
            public jakarta.servlet.ServletInputStream getInputStream() {
                throw new AssertionError("a provably bodyless request must not open the stream");
            }
        };
        assertEquals(0, VesperaProxyController.readBody(req).length);
    }

    @Test
    void contentLengthZeroReadsEmpty() throws IOException {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        req.setContent(new byte[0]);
        assertEquals(0, VesperaProxyController.readBody(req).length);
    }

    @Test
    void postWithBodyIsReadFully() throws IOException {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        req.setContent("hello".getBytes(StandardCharsets.UTF_8));
        assertEquals(
                "hello",
                new String(VesperaProxyController.readBody(req), StandardCharsets.UTF_8));
    }

    @Test
    void knownLengthOverBufferedCapIsRejected() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        req.setContent("hello".getBytes(StandardCharsets.UTF_8));

        ResponseStatusException e = assertThrows(
                ResponseStatusException.class,
                () -> VesperaProxyController.readBody(req, 4));

        assertEquals(413, e.getStatusCode().value());
    }

    @Test
    void unknownLengthOverBufferedCapIsRejectedAfterCapPlusOneRead() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x") {
            @Override
            public long getContentLengthLong() {
                return -1;
            }
        };
        req.setContent("hello".getBytes(StandardCharsets.UTF_8));

        ResponseStatusException e = assertThrows(
                ResponseStatusException.class,
                () -> VesperaProxyController.readBody(req, 4));

        assertEquals(413, e.getStatusCode().value());
    }

    @Test
    void unknownLengthWithHugeConfiguredCapReadsTheBody() throws IOException {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x") {
            @Override
            public long getContentLengthLong() {
                return -1;
            }
        };
        req.setContent("hello".getBytes(StandardCharsets.UTF_8));

        byte[] body = VesperaProxyController.readBody(req, Long.MAX_VALUE);

        assertEquals("hello", new String(body, StandardCharsets.UTF_8));
    }

    @Test
    void bufferedCapZeroKeepsBackwardCompatibleUnlimitedRead() throws IOException {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x");
        req.setContent("hello".getBytes(StandardCharsets.UTF_8));

        assertEquals(5, VesperaProxyController.readBody(req, 0).length);
    }

    @Test
    void configuredBufferedCapRejectsUnknownLengthBodyAfterCapPlusOneRead() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x") {
            @Override
            public long getContentLengthLong() {
                return -1;
            }
        };
        req.setContent(new byte[5]);

        ResponseStatusException e = assertThrows(
                ResponseStatusException.class,
                () -> VesperaProxyController.readBody(req, RequestShape.from(req), 4));

        assertEquals(413, e.getStatusCode().value());
    }

    @Test
    void undeclaredBodyIsRefusedAtTheFrameBoundEvenUnderALargerCap() throws IOException {
        // The frame bound is a parameter here (production: VesperaWireCodec.MAX_FRAME_BODY,
        // too large to allocate in a unit test). The stream never ends: the read must stop
        // one byte past the bound, not run on toward the single-array ceiling.
        byte[] atBound = new byte[16];
        assertEquals(16, VesperaProxyController.readBufferedBody(
                new ByteArrayInputStream(atBound), -1, 100, 16).length);

        InputStream endless = new InputStream() {
            @Override
            public int read() {
                return 0;
            }
        };
        ResponseStatusException e = assertThrows(
                ResponseStatusException.class,
                () -> VesperaProxyController.readBufferedBody(endless, -1, 100, 16));

        assertEquals(413, e.getStatusCode().value());
        assertTrue(e.getReason().contains("built-in 16-byte single-array bound"), e.getReason());
        assertTrue(e.getReason().contains("max-buffered-request-bytes=100"), e.getReason());
    }

    @Test
    void conservativeDefaultBufferedCapRejectsKnownOversizedBodyBeforeRead() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/x") {
            @Override
            public long getContentLengthLong() {
                return VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES + 1;
            }
        };

        ResponseStatusException e = assertThrows(
                ResponseStatusException.class,
                () -> VesperaProxyController.readBody(
                        req,
                        RequestShape.from(req),
                        VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES));

        assertEquals(413, e.getStatusCode().value());
    }

    // ── Context-path stripping: Rust sees the context-relative path ──────

    @Test
    void pathWithinApplicationStripsContextPath() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/api/health");
        req.setContextPath("/api");
        req.setRequestURI("/api/health");
        // A non-root deployment must forward `/health`, matching openapi.json.
        assertEquals("/health", VesperaProxyController.pathWithinApplication(req));
    }

    @Test
    void pathWithinApplicationRootContextUnchanged() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/health");
        req.setContextPath("");
        req.setRequestURI("/health");
        assertEquals("/health", VesperaProxyController.pathWithinApplication(req));
    }

    @Test
    void pathWithinApplicationBareContextRootCollapsesToSlash() {
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/api");
        req.setContextPath("/api");
        req.setRequestURI("/api");
        assertEquals("/", VesperaProxyController.pathWithinApplication(req));
    }

    @Test
    void pathWithinApplicationDoesNotStripPartialSegmentMatch() {
        // Context `/api` must NOT mis-strip a `/apixyz/...` URI.
        MockHttpServletRequest req = new MockHttpServletRequest("GET", "/apixyz/foo");
        req.setContextPath("/api");
        req.setRequestURI("/apixyz/foo");
        assertEquals("/apixyz/foo", VesperaProxyController.pathWithinApplication(req));
    }

    @Test
    void directHeaderSynthesizesContentLengthWhenMissing() {
        MockHttpServletResponse response = new MockHttpServletResponse();
        ByteBuffer wire = directWire("{\"status\":200,\"headers\":{}}", "hello");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wire, response);

        assertEquals(5, bodyLen);
        assertEquals(5, response.getContentLength());
        assertEquals(4 + "{\"status\":200,\"headers\":{}}".getBytes(StandardCharsets.UTF_8).length,
                wire.position());
    }

    @Test
    void directHeaderOwnsContentLengthWhenWireDisagrees() {
        MockHttpServletResponse response = new MockHttpServletResponse();
        ByteBuffer wire = directWire(
                "{\"status\":200,\"headers\":{\"content-length\":\"123\"}}",
                "hello");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wire, response);

        assertEquals(5, bodyLen);
        assertEquals(5, response.getContentLength());
        assertEquals("5", response.getHeader("Content-Length"));
    }

    @Test
    void directHeaderSuppressesNoBodyStatusBodyAndLength() {
        MockHttpServletResponse response = new MockHttpServletResponse();
        ByteBuffer wire = directWire(
                "{\"status\":204,\"headers\":{\"content-length\":\"123\"}}",
                "hello");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wire, response);

        assertEquals(0, bodyLen);
        assertFalse(response.containsHeader("Content-Length"));
    }

    // ── HEAD: axum empties the body but keeps the GET-equivalent length ────
    //
    // axum answers HEAD by running the GET handler, setting `content-length`
    // from the body's exact size hint, then replacing the body with an EMPTY
    // one. The wire response therefore carries `content-length: N` with a
    // 0-byte body; every dispatch mode must advertise N, not 0.

    private static final String AXUM_HEAD_HEADER =
            "{\"status\":200,\"headers\":{\"content-length\":\"17\","
                    + "\"content-type\":\"application/json\"}}";

    @Test
    void syncHeadAdvertisesRustDeclaredLengthWithEmptyBody() throws IOException {
        MockHttpServletResponse response = new MockHttpServletResponse();

        WireResponseWriter.writeWireResponse(heapWire(AXUM_HEAD_HEADER, ""), response, "HEAD");

        assertEquals(200, response.getStatus());
        assertEquals("17", response.getHeader("Content-Length"));
        assertEquals("application/json", response.getHeader("content-type"));
        assertEquals(0, response.getContentAsByteArray().length);
    }

    @Test
    void directHeadAdvertisesRustDeclaredLengthWithEmptyBody() {
        MockHttpServletResponse response = new MockHttpServletResponse();
        ByteBuffer wire = directWire(AXUM_HEAD_HEADER, "");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(
                wire, response, "HEAD");

        assertEquals(0, bodyLen);
        assertEquals("17", response.getHeader("Content-Length"));
    }

    @Test
    void streamingHeadHeaderAdvertisesRustDeclaredLength() {
        MockHttpServletResponse response = new MockHttpServletResponse();

        boolean permits = WireResponseWriter.applyDecodedHeader(
                heapWire(AXUM_HEAD_HEADER, ""), response, "HEAD");

        assertFalse(permits);
        assertEquals("17", response.getHeader("Content-Length"));
    }

    @Test
    void streamingGetHeaderStillLetsContainerFrameTheBody() {
        MockHttpServletResponse response = new MockHttpServletResponse();

        boolean permits = WireResponseWriter.applyDecodedHeader(
                heapWire(AXUM_HEAD_HEADER, ""), response, "GET");

        assertTrue(permits);
        assertFalse(response.containsHeader("Content-Length"));
    }

    @Test
    void asyncHeadAdvertisesRustDeclaredLengthWithEmptyBody() throws IOException {
        ResponseEntity<?> entity = WireResponseWriter.buildAsyncResponseEntityFromWire(
                heapWire(AXUM_HEAD_HEADER, ""), "HEAD", null);

        assertEquals(17, entity.getHeaders().getContentLength());
        // No body object: a message converter could otherwise rewrite the length.
        assertNull(entity.getBody());
    }

    @Test
    void headWithoutDeclaredLengthAndEmptyBodyLeavesLengthUnset() throws IOException {
        // A streaming (size-unknown) Rust body has no content-length; a HEAD
        // must not invent `Content-Length: 0` for it.
        MockHttpServletResponse sync = new MockHttpServletResponse();
        WireResponseWriter.writeWireResponse(
                heapWire("{\"status\":200,\"headers\":{}}", ""), sync, "HEAD");
        assertFalse(sync.containsHeader("Content-Length"));

        ResponseEntity<?> entity = WireResponseWriter.buildAsyncResponseEntityFromWire(
                heapWire("{\"status\":200,\"headers\":{}}", ""), "HEAD", null);
        assertEquals(-1, entity.getHeaders().getContentLength());
    }

    @Test
    void headWithNonAxumBodyAndNoDeclaredLengthFallsBackToBodyLength() {
        // A non-axum tower service may return a HEAD body without a length;
        // the body is suppressed but its length is still advertised.
        MockHttpServletResponse response = new MockHttpServletResponse();
        ByteBuffer wire = directWire("{\"status\":200,\"headers\":{}}", "hello");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(
                wire, response, "HEAD");

        assertEquals(0, bodyLen);
        assertEquals(5, response.getContentLength());
    }

    @Test
    void headWithInvalidOrConflictingDeclaredLengthIsIgnored() {
        // The sibling x-visible header proves the header was applied (the status and
        // the other headers are kept), so dropping it here would fail the test.
        for (String header : new String[] {
                "{\"status\":201,\"headers\":{\"content-length\":\"-5\",\"x-visible\":\"ok\"}}",
                "{\"status\":201,\"headers\":{\"content-length\":\"12abc\",\"x-visible\":\"ok\"}}",
                "{\"status\":201,\"headers\":{\"content-length\":[\"5\",\"6\"],\"x-visible\":\"ok\"}}"}) {
            MockHttpServletResponse response = new MockHttpServletResponse();
            WireResponseWriter.applyDecodedHeader(heapWire(header, ""), response, "HEAD");
            assertFalse(response.containsHeader("Content-Length"), header);
            assertEquals(201, response.getStatus(), header);
            assertEquals("ok", response.getHeader("x-visible"), header);
        }
    }

    @Test
    void noBodyStatusesNeverAdvertiseContentLength() throws IOException {
        // RFC 9110: a 1xx / 204 / 205 must not carry Content-Length (8.6 / 15.3.6),
        // and a 304's Content-Length describes the selected representation (15.4.5,
        // where a 304 MAY carry one). The proxy drops a Rust-declared length for every
        // no-body status, on every dispatch path, rather than forwarding it for a 304:
        // WireResponseWriter.bufferedContentLength is the single rule, and the 304 case
        // is one instance of it, not the reason for the whole table.
        for (int status : new int[] {103, 204, 205, 304}) {
            for (String method : new String[] {"GET", "HEAD"}) {
                String header = "{\"status\":" + status + ",\"headers\":{\"content-length\":\"17\"}}";
                MockHttpServletResponse sync = new MockHttpServletResponse();
                WireResponseWriter.writeWireResponse(heapWire(header, ""), sync, method);
                assertFalse(sync.containsHeader("Content-Length"), status + " " + method);

                MockHttpServletResponse direct = new MockHttpServletResponse();
                WireResponseWriter.applyDirectHeaderAndPositionBody(
                        directWire(header, ""), direct, method);
                assertFalse(direct.containsHeader("Content-Length"), status + " " + method);

                ResponseEntity<?> entity = WireResponseWriter.buildAsyncResponseEntityFromWire(
                        heapWire(header, ""), method, null);
                assertEquals(-1, entity.getHeaders().getContentLength(), status + " " + method);
                assertNull(entity.getBody(), status + " " + method);
                assertEquals(WireResponseWriter.NO_CONTENT_LENGTH,
                        WireResponseWriter.bufferedContentLength(status, method, 0, 17));
            }
        }
    }

    @Test
    void resetContentNeverCarriesABodyOrAContentLength() throws IOException {
        // RFC 9110 15.3.6: a 205 must not carry content, whatever the Rust side wrote.
        String header = "{\"status\":205,\"headers\":{\"content-length\":\"5\"}}";
        for (String method : new String[] {"GET", "HEAD"}) {
            MockHttpServletResponse sync = new MockHttpServletResponse();
            WireResponseWriter.writeWireResponse(heapWire(header, "hello"), sync, method);
            assertEquals(205, sync.getStatus(), method);
            assertFalse(sync.containsHeader("Content-Length"), method);
            assertEquals(0, sync.getContentAsByteArray().length, method);

            MockHttpServletResponse direct = new MockHttpServletResponse();
            int directBody = WireResponseWriter.applyDirectHeaderAndPositionBody(
                    directWire(header, "hello"), direct, method);
            assertEquals(0, directBody, method);
            assertFalse(direct.containsHeader("Content-Length"), method);

            MockHttpServletResponse streaming = new MockHttpServletResponse();
            boolean permits = WireResponseWriter.applyDecodedHeader(
                    heapWire(header, "hello"), streaming, method);
            assertFalse(permits, method);
            assertFalse(streaming.containsHeader("Content-Length"), method);

            ResponseEntity<?> entity = WireResponseWriter.buildAsyncResponseEntityFromWire(
                    heapWire(header, "hello"), method, null);
            assertEquals(205, entity.getStatusCode().value(), method);
            assertNull(entity.getBody(), method);
            assertEquals(-1, entity.getHeaders().getContentLength(), method);
        }
    }

    @Test
    void parseContentLengthAcceptsOnlyPlainDigits() {
        assertEquals(0, HeaderPolicy.parseContentLength("0"));
        assertEquals(42, HeaderPolicy.parseContentLength(" 42\t"));
        assertEquals(-1, HeaderPolicy.parseContentLength(null));
        assertEquals(-1, HeaderPolicy.parseContentLength(""));
        assertEquals(-1, HeaderPolicy.parseContentLength("+1"));
        assertEquals(-1, HeaderPolicy.parseContentLength("1,1"));
        assertEquals(-1, HeaderPolicy.parseContentLength("1234567890123456789"));
    }

    @Test
    void responseConnectionNominatedHeadersAreDropped() {
        byte[] wire = heapWire(
                "{\"status\":200,\"headers\":{\"connection\":\"x-internal-hop\"," 
                        + "\"x-internal-hop\":\"secret\",\"x-visible\":\"ok\"}}",
                "hello");

        ResponseEntity<?> entity = WireResponseWriter.buildAsyncResponseEntityFromWire(wire, "GET", null);

        assertNull(entity.getHeaders().getFirst("connection"));
        assertNull(entity.getHeaders().getFirst("x-internal-hop"));
        assertEquals("ok", entity.getHeaders().getFirst("x-visible"));
    }

    @Test
    void streamingHeaderDropsContentLengthAndBodyGateSuppressesNoBodyStatus() throws IOException {
        byte[] header = heapWire(
                "{\"status\":304,\"headers\":{\"content-length\":\"123\","
                        + "\"content-type\":\"text/plain\"}}",
                "");
        MockHttpServletResponse response = new MockHttpServletResponse();

        boolean permits = WireResponseWriter.applyDecodedHeader(header, response, "GET");

        assertFalse(permits);
        assertFalse(response.containsHeader("content-length"));
        assertEquals("text/plain", response.getHeader("content-type"));

        ByteArrayOutputStream sink = new ByteArrayOutputStream();
        WireResponseWriter.BodyPermittingOutputStream out =
                new WireResponseWriter.BodyPermittingOutputStream(sink, "GET");
        out.applyPermitsBody(permits);
        out.write("hello".getBytes(StandardCharsets.UTF_8));
        assertEquals(0, sink.size());
    }

    @Test
    void directHeaderDropsHopByHopHeaders() {
        MockHttpServletResponse response = new MockHttpServletResponse();
        // Wire response carries hop-by-hop `transfer-encoding` / `connection`
        // (which desync framing if forwarded) alongside a normal `content-type`.
        ByteBuffer wire = directWire(
                "{\"status\":200,\"headers\":{\"transfer-encoding\":\"chunked\","
                        + "\"connection\":\"keep-alive\",\"content-type\":\"application/json\"}}",
                "hi");

        int bodyLen = WireResponseWriter.applyDirectHeaderAndPositionBody(wire, response);

        // Hop-by-hop headers are owned by the proxy and never forwarded.
        assertFalse(response.containsHeader("transfer-encoding"));
        assertFalse(response.containsHeader("connection"));
        // Normal application headers pass through unchanged.
        assertEquals("application/json", response.getHeader("content-type"));
        // The proxy still synthesises Content-Length from the body.
        assertEquals(2, bodyLen);
        assertEquals(2, response.getContentLength());
    }

    @Test
    void isHopByHopResponseHeaderClassifiesCaseInsensitively() {
        assertTrue(HeaderPolicy.isHopByHopResponseHeader("Transfer-Encoding"));
        assertTrue(HeaderPolicy.isHopByHopResponseHeader("connection"));
        assertTrue(HeaderPolicy.isHopByHopResponseHeader("UPGRADE"));
        // content-length is not hop-by-hop, but addServletResponseHeader treats
        // it as proxy-owned framing and drops it separately.
        assertFalse(HeaderPolicy.isHopByHopResponseHeader("content-length"));
        assertFalse(HeaderPolicy.isHopByHopResponseHeader("content-type"));
    }

    private static ByteBuffer directWire(String headerJson, String body) {
        byte[] header = headerJson.getBytes(StandardCharsets.UTF_8);
        byte[] bodyBytes = body.getBytes(StandardCharsets.UTF_8);
        ByteBuffer buf = ByteBuffer.allocateDirect(4 + header.length + bodyBytes.length);
        buf.putInt(header.length);
        buf.put(header);
        buf.put(bodyBytes);
        buf.flip();
        return buf.asReadOnlyBuffer();
    }

    private static byte[] heapWire(String headerJson, String body) {
        byte[] header = headerJson.getBytes(StandardCharsets.UTF_8);
        byte[] bodyBytes = body.getBytes(StandardCharsets.UTF_8);
        byte[] wire = new byte[4 + header.length + bodyBytes.length];
        wire[0] = (byte) (header.length >>> 24);
        wire[1] = (byte) (header.length >>> 16);
        wire[2] = (byte) (header.length >>> 8);
        wire[3] = (byte) header.length;
        System.arraycopy(header, 0, wire, 4, header.length);
        System.arraycopy(bodyBytes, 0, wire, 4 + header.length, bodyBytes.length);
        return wire;
    }
}
