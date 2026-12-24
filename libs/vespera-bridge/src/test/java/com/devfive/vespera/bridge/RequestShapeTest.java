package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockHttpServletRequest;

class RequestShapeTest {

    @Test
    void httpMethodClassificationCoversEveryStandardMethodAndCase() {
        for (String method : new String[] {"GET", "head", "Put", "DELETE", "options"}) {
            assertTrue(HttpMethods.isIdempotent(method), method);
        }
        for (String method : new String[] {"GET", "head", "options"}) {
            assertTrue(HttpMethods.isSafe(method), method);
        }
        // TRACE is safe and idempotent in RFC 9110, but excluded on purpose
        // (no fast path: it takes the conservative SYNC route).
        for (String method : new String[] {"POST", "PATCH", "CONNECT", "TRACE", ""}) {
            assertFalse(HttpMethods.isIdempotent(method), method);
            assertFalse(HttpMethods.isSafe(method), method);
        }
        assertFalse(HttpMethods.isIdempotent(null));
        assertFalse(HttpMethods.isSafe(null));
        assertFalse(HttpMethods.isSafe("PUT"));
        assertFalse(HttpMethods.isSafe("DELETE"));
    }

    @Test
    void captureCachesOneImmutableMetadataSnapshot() {
        MockHttpServletRequest request = new MockHttpServletRequest("GET", "/items");
        request.setProtocol("HTTP/1.1");

        RequestShape captured = RequestShape.capture(request);
        request.setMethod("POST");
        request.addHeader("Transfer-Encoding", "chunked");

        assertSame(captured, RequestShape.capture(request));
        assertSame(captured, RequestShape.from(request));
        assertTrue(RequestShape.definitelyBodyless(request));
        assertTrue(captured.definitelyBodyless);
        assertFalse(captured.transferEncodingPresent);
    }

    @Test
    void explicitContentLengthAndTransferEncodingDetermineBodylessness() {
        MockHttpServletRequest emptyPost = new MockHttpServletRequest("POST", "/items");
        emptyPost.setContent(new byte[0]);
        assertTrue(RequestShape.capture(emptyPost).definitelyBodyless);

        MockHttpServletRequest body = new MockHttpServletRequest("GET", "/items");
        body.setContent(new byte[] {1});
        assertFalse(RequestShape.capture(body).definitelyBodyless);

        MockHttpServletRequest chunked = new MockHttpServletRequest("GET", "/items");
        chunked.addHeader("Transfer-Encoding", "chunked");
        assertFalse(RequestShape.capture(chunked).definitelyBodyless);
    }

    @Test
    void unknownLengthRequiresHttpOneAndSafeMethod() {
        MockHttpServletRequest httpOneSafe = unknownLength("OPTIONS", "http/1.0");
        assertTrue(RequestShape.capture(httpOneSafe).definitelyBodyless);

        assertFalse(RequestShape.capture(unknownLength("POST", "HTTP/1.1")).definitelyBodyless);
        assertFalse(RequestShape.capture(unknownLength("GET", "HTTP/2")).definitelyBodyless);
        assertFalse(RequestShape.capture(unknownLength("GET", null)).definitelyBodyless);
    }

    /**
     * HTTP/2 never sends Content-Length for a GET: a safe request whose stream
     * the container reports finished (END_STREAM on HEADERS) is bodyless; one
     * it cannot vouch for (not finished, getReader() used) is not.
     */
    @Test
    void httpTwoSafeRequestIsBodylessWhenTheContainerReportsTheStreamFinished() {
        assertTrue(RequestShape.capture(http2("GET", () -> true)).definitelyBodyless);
        assertTrue(RequestShape.capture(http2("HEAD", () -> true)).definitelyBodyless);
        assertFalse(RequestShape.capture(http2("GET", () -> false)).definitelyBodyless);
        assertFalse(RequestShape.capture(http2("GET", () -> {
            throw new IllegalStateException("getReader() has already been called");
        })).definitelyBodyless);
        assertFalse(RequestShape.capture(http2("POST", () -> true)).definitelyBodyless,
                "unsafe methods are never assumed bodyless without framing");
    }

    /**
     * RFC 9112 6.3: an HTTP/1.x request with neither Content-Length nor
     * Transfer-Encoding has no body, whatever its method. Every {@code DELETE}
     * of a browser's {@code fetch}, curl or axios looks like that, and took the
     * bidirectional streaming path. The stream must agree that it ended: a
     * filter that replaces the body (request decompression) hides the original
     * lengths, and that body must still be read.
     */
    @Test
    void anUnsafeHttpOneRequestWithoutFramingIsBodylessOnceItsStreamHasEnded() {
        for (String method : new String[] {"DELETE", "POST", "PATCH", "PROPFIND"}) {
            assertTrue(RequestShape.capture(unframed(method, "HTTP/1.1", () -> true)).definitelyBodyless, method);
            assertFalse(RequestShape.capture(unframed(method, "HTTP/1.1", () -> false)).definitelyBodyless,
                    method + " with a body its wrapper does not declare");
            assertFalse(RequestShape.capture(unframed(method, "HTTP/1.1", () -> {
                throw new IllegalStateException("getReader() has already been called");
            })).definitelyBodyless, method);
        }
        MockHttpServletRequest chunked = unframed("DELETE", "HTTP/1.1", () -> true);
        chunked.addHeader("Transfer-Encoding", "chunked");
        assertFalse(RequestShape.capture(chunked).definitelyBodyless, "framed: a filter may have drained it");
    }

    @Test
    void theSmartResolverSendsAnUnframedUnsafeRequestThroughDirect() {
        SmartDispatchModeResolver smart = new SmartDispatchModeResolver();
        assertEquals(DispatchMode.DIRECT, smart.resolveMode(unframed("DELETE", "HTTP/1.1", () -> true), false));
        assertEquals(DispatchMode.SYNC, smart.resolveMode(unframed("DELETE", "HTTP/1.1", () -> true), true));
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                smart.resolveMode(unframed("DELETE", "HTTP/1.1", () -> false), false));
    }

    private static MockHttpServletRequest http2(String method, java.util.function.BooleanSupplier finished) {
        return unframed(method, "HTTP/2.0", finished);
    }

    private static MockHttpServletRequest unframed(String method, String protocol,
            java.util.function.BooleanSupplier finished) {
        return new MockHttpServletRequest(method, "/items") {
            @Override
            public long getContentLengthLong() {
                return -1;
            }

            @Override
            public String getProtocol() {
                return protocol;
            }

            @Override
            public jakarta.servlet.ServletInputStream getInputStream() {
                return new jakarta.servlet.ServletInputStream() {
                    @Override
                    public boolean isFinished() {
                        return finished.getAsBoolean();
                    }

                    @Override
                    public boolean isReady() {
                        return true;
                    }

                    @Override
                    public void setReadListener(jakarta.servlet.ReadListener listener) {}

                    @Override
                    public int read() {
                        return -1;
                    }
                };
            }
        };
    }

    private static MockHttpServletRequest unknownLength(String method, String protocol) {
        return new MockHttpServletRequest(method, "/items") {
            @Override
            public long getContentLengthLong() {
                return -1;
            }

            @Override
            public String getProtocol() {
                return protocol;
            }
        };
    }
}
