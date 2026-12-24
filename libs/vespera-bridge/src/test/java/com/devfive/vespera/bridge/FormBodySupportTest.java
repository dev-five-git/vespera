package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.springframework.http.HttpStatus;
import org.springframework.mock.web.DelegatingServletInputStream;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.web.server.ResponseStatusException;

/**
 * Form-urlencoded bodies consumed by Spring's {@code FormContentFilter}
 * (PUT/PATCH/DELETE) or an earlier {@code getParameter} call (POST) are
 * rebuilt from the request parameters instead of reaching Rust empty.
 */
class FormBodySupportTest {

    private static final String FORM = "application/x-www-form-urlencoded";

    /**
     * A request whose body stream was drained by a filter while the original
     * {@code Content-Length} header (and the parsed parameters) survive —
     * exactly what the proxy sees behind {@code FormContentFilter}.
     */
    private static HttpServletRequest consumed(MockHttpServletRequest req, long declaredLength) {
        return new HttpServletRequestWrapper(req) {
            @Override
            public long getContentLengthLong() {
                return declaredLength;
            }

            @Override
            public int getContentLength() {
                return (int) declaredLength;
            }

            @Override
            public ServletInputStream getInputStream() {
                return new DelegatingServletInputStream(new ByteArrayInputStream(new byte[0]));
            }
        };
    }

    private static MockHttpServletRequest form(String method) {
        MockHttpServletRequest req = new MockHttpServletRequest(method, "/form");
        req.setContentType(FORM);
        return req;
    }

    private static String text(byte[] bytes) {
        return new String(bytes, StandardCharsets.US_ASCII);
    }

    @Test
    void consumedPatchBodyIsRebuiltFromParameters() throws IOException {
        MockHttpServletRequest req = form("PATCH");
        req.setCharacterEncoding("UTF-8");
        req.addParameter("name", "Jane Doe");
        req.addParameter("tag", "a", "b&c");
        req.addParameter("city", "Séoul");
        HttpServletRequest request = consumed(req, 52);

        byte[] body = ProxyRequestBody.readBody(request, 0);

        assertEquals("name=Jane+Doe&tag=a&tag=b%26c&city=S%C3%A9oul", text(body));
    }

    @Test
    void queryStringParametersAreNotCopiedIntoTheBody() throws IOException {
        MockHttpServletRequest req = form("POST");
        req.setQueryString("page=2&tag=q&empty&&bad%zz=1");
        // Containers list query values first for a shared name.
        req.addParameter("page", "2");
        req.addParameter("tag", "q", "body-tag");
        req.addParameter("empty", "");
        req.addParameter("bad%zz", "1");
        req.addParameter("note", "hi");
        HttpServletRequest request = consumed(req, 25);

        byte[] body = ProxyRequestBody.readBody(request, 0);

        assertEquals("tag=body-tag&note=hi", text(body));
    }

    /**
     * Servlet 6.1: every parameter method throws an {@code IllegalStateException}
     * when the parameters cannot be parsed. On Tomcat 11 a PUT form (already
     * consumed by {@code FormContentFilter}) with a malformed query such as
     * {@code ?q=100%} ends up here: the client's mistake, not a proxy failure.
     */
    @Test
    void parametersTheContainerCannotParseAreABadRequest() {
        MockHttpServletRequest req = new MockHttpServletRequest("PUT", "/form") {
            @Override
            public Map<String, String[]> getParameterMap() {
                throw new IllegalStateException("Character decoding failed. Parameter [q] with value [100%]");
            }
        };
        req.setContentType(FORM);
        ResponseStatusException refused = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.readBody(consumed(req, 25), 0));
        assertEquals(HttpStatus.BAD_REQUEST, refused.getStatusCode());
        assertEquals(FormBodySupport.UNREADABLE_PARAMETERS_MSG, refused.getReason());
        assertEquals(0, refused.getStackTrace().length, "a client can trigger it at will");
    }

    @Test
    void withoutCharacterEncodingEachDecodersDefaultCharsetIsUsed() {
        // POST: parsed by the container, servlet default ISO-8859-1.
        MockHttpServletRequest post = form("POST");
        post.addParameter("city", "Séoul");
        assertEquals("city=S%E9oul", text(FormBodySupport.rebuildFromParameters(post)));

        // PUT/PATCH/DELETE: parsed by FormContentFilter, UTF-8 by default.
        MockHttpServletRequest put = form("PUT");
        put.addParameter("city", "Séoul");
        assertEquals("city=S%C3%A9oul", text(FormBodySupport.rebuildFromParameters(put)));
    }

    @Test
    void unsupportedCharacterEncodingFallsBackToUtf8() {
        MockHttpServletRequest req = form("PUT");
        req.setCharacterEncoding("x-no-such-charset");
        assertEquals(StandardCharsets.UTF_8, FormBodySupport.requestCharset(req));
    }

    @Test
    void intactBodiesAndNonFormBodiesAreLeftAlone() {
        MockHttpServletRequest req = form("POST");
        req.addParameter("a", "1");
        byte[] full = "a=1".getBytes(StandardCharsets.US_ASCII);
        assertSame(full, FormBodySupport.recoverConsumedBody(req, full, 3, false));
        // Unknown length with bytes present: not a short read.
        assertSame(full, FormBodySupport.recoverConsumedBody(req, full, -1, false));

        MockHttpServletRequest json = new MockHttpServletRequest("POST", "/json");
        json.setContentType("application/json");
        json.addParameter("a", "1");
        byte[] empty = new byte[0];
        assertSame(empty, FormBodySupport.recoverConsumedBody(json, empty, 10, false));
    }

    @Test
    void declaredEmptyFormBodyIsNeverRebuiltFromInjectedParameters() {
        // A filter-injected parameter (e.g. role=admin) must not become a body the client never sent.
        MockHttpServletRequest req = form("POST");
        req.addParameter("role", "admin");
        byte[] empty = new byte[0];
        assertSame(empty, FormBodySupport.recoverConsumedBody(req, empty, 0, false));
        assertSame(empty, FormBodySupport.recoverConsumedBody(consumed(req, 0), empty, 0, false));
    }

    /**
     * An HTTP/1.1 request with neither Content-Length nor Transfer-Encoding has no
     * body (RFC 9112 6.3), even when a filter drained its (empty) stream or injected
     * a parameter: the injected role=admin must not become a body the client never sent.
     */
    @Test
    void aBodylessHttp1FormRequestIsNotRebuiltFromInjectedParameters() throws IOException {
        MockHttpServletRequest req = form("POST");
        req.addParameter("role", "admin");
        assertEquals(0, ProxyRequestBody.readBody(withStream(req, -1, emptyStream(true)), 0).length);
        assertEquals(0, ProxyRequestBody.readBody(withStream(req, -1, emptyStream(false)), 0).length);
    }

    /**
     * A chunked form body a filter drained before the proxy read it is rebuilt from the
     * parameters the filter parsed. The same body the stream had not drained is the
     * client's own empty chunked body and is not rebuilt.
     */
    @Test
    void aFilterDrainedChunkedFormBodyIsRebuiltButAnUndrainedOneIsNot() throws IOException {
        MockHttpServletRequest req = form("POST");
        req.addHeader("Transfer-Encoding", "chunked");
        req.addParameter("name", "Jane");
        assertEquals("name=Jane", text(ProxyRequestBody.readBody(withStream(req, -1, emptyStream(true)), 0)));
        assertEquals(0, ProxyRequestBody.readBody(withStream(req, -1, emptyStream(false)), 0).length);
    }

    @Test
    void shortBodyWithoutBodyParametersKeepsTheOriginalBytes() {
        MockHttpServletRequest req = form("POST");
        req.setQueryString("only=query");
        req.addParameter("only", "query");
        byte[] partial = "x".getBytes(StandardCharsets.US_ASCII);

        assertSame(partial, FormBodySupport.recoverConsumedBody(req, partial, 10, false));
    }

    @Test
    void formContentTypeDetectionIgnoresCaseParametersAndWhitespace() {
        MockHttpServletRequest req = new MockHttpServletRequest("POST", "/");
        assertFalse(FormBodySupport.isFormUrlEncoded(req));
        req.setContentType("  Application/X-WWW-Form-Urlencoded; charset=UTF-8");
        assertTrue(FormBodySupport.isFormUrlEncoded(req));
        req.setContentType("multipart/form-data; boundary=x");
        assertFalse(FormBodySupport.isFormUrlEncoded(req));
    }

    @Test
    void queryParameterCountsDecodeNamesAndSkipEmptyPairs() {
        Map<String, Integer> expected = new LinkedHashMap<>();
        expected.put("a b", 2);
        expected.put("c", 1);
        expected.put("bad%zz", 1);
        assertEquals(expected, FormBodySupport.queryParameterCounts("a+b=1&&a%20b=2&c&bad%zz=1"));
        assertTrue(FormBodySupport.queryParameterCounts(null).isEmpty());
        assertTrue(FormBodySupport.queryParameterCounts("").isEmpty());
    }

    @Test
    void queryNamesAreDecodedAsUtf8LikeTheContainersParameterKeys() {
        // %C3%A9 is "é" in UTF-8 (the container's URI charset) whatever the body charset is.
        assertEquals(Map.of("é", 1), FormBodySupport.queryParameterCounts("%C3%A9=1"));
    }

    @Test
    void aNonAsciiQueryNameOfAConsumedPostWithoutACharsetIsNotCopiedIntoTheBody() {
        // A POST that declares no charset: the body parameters decode as ISO-8859-1, but the
        // container keys the query parameter "é" (UTF-8 URI decoding). Its query value must be
        // skipped, not re-emitted as a body field (the mismatch made it "%E9=1&x=y").
        MockHttpServletRequest req = form("POST");
        req.setQueryString("%C3%A9=1");
        req.addParameter("é", "1");
        req.addParameter("x", "y");
        HttpServletRequest request = consumed(req, 3);

        assertEquals("x=y", text(FormBodySupport.recoverConsumedBody(request, new byte[0], 3, false)));
    }

    @Test
    void bidirectionalFormRequestsBufferTheRequestBody() {
        MockHttpServletRequest req = form("POST");
        assertEquals(DispatchMode.STREAMING,
                VesperaProxyController.formSafeMode(DispatchMode.BIDIRECTIONAL_STREAMING, req));
        assertEquals(DispatchMode.SYNC, VesperaProxyController.formSafeMode(DispatchMode.SYNC, req));

        MockHttpServletRequest upload = new MockHttpServletRequest("POST", "/upload");
        upload.setContentType("application/octet-stream");
        assertEquals(DispatchMode.BIDIRECTIONAL_STREAMING,
                VesperaProxyController.formSafeMode(DispatchMode.BIDIRECTIONAL_STREAMING, upload));
    }

    @Test
    void rebuiltBodyForwardsItsOwnContentLength() {
        MockHttpServletRequest req = form("PATCH");
        req.setContent("a=1".getBytes(StandardCharsets.US_ASCII));
        RequestShape shape = RequestShape.from(consumed(req, 40));
        assertEquals("3", VesperaProxyController.forwardedContentLength(shape, new byte[3]));

        MockHttpServletRequest same = form("PATCH");
        same.setContent("a=1".getBytes(StandardCharsets.US_ASCII));
        assertNull(VesperaProxyController.forwardedContentLength(RequestShape.from(same), new byte[3]));

        MockHttpServletRequest chunked = form("PATCH");
        chunked.addHeader("Transfer-Encoding", "chunked");
        assertNull(VesperaProxyController.forwardedContentLength(RequestShape.from(chunked), new byte[3]));
    }

    @Test
    void rebuiltBodyMatchesWhatTheFilterParsed() throws IOException {
        // Round trip: the rebuilt bytes decode back to the same body parameters.
        MockHttpServletRequest req = form("DELETE");
        req.setCharacterEncoding("UTF-8");
        req.addParameter("reason", "100% sure & done");
        byte[] body = ProxyRequestBody.readBody(consumed(req, 30), 0);
        assertArrayEquals("reason=100%25+sure+%26+done".getBytes(StandardCharsets.US_ASCII), body);
    }

    /** A request with the declared length whose body stream is the given one. */
    private static HttpServletRequest withStream(MockHttpServletRequest req, long declaredLength,
            ServletInputStream stream) {
        return new HttpServletRequestWrapper(req) {
            @Override
            public long getContentLengthLong() {
                return declaredLength;
            }

            @Override
            public int getContentLength() {
                return (int) declaredLength;
            }

            @Override
            public ServletInputStream getInputStream() {
                return stream;
            }
        };
    }

    /** A servlet stream with no bytes whose end-of-stream state is {@code finished}. */
    private static ServletInputStream emptyStream(boolean finished) {
        return new ServletInputStream() {
            @Override
            public boolean isFinished() {
                return finished;
            }

            @Override
            public boolean isReady() {
                return true;
            }

            @Override
            public void setReadListener(ReadListener listener) {
                // not read asynchronously in these tests
            }

            @Override
            public int read() {
                return -1;
            }
        };
    }

    @Test
    void aFormBodyDrainedByAFilterWithNoParametersIsAServerSideFailure() {
        // Nothing to rebuild from and the stream was already at its end: the server consumed the
        // body, so the proxy answers 500 (FormBodySupport.CONSUMED_MSG) instead of blaming the
        // client's 400.
        HttpServletRequest request = withStream(form("POST"), 3, emptyStream(true));

        ResponseStatusException thrown = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.readBody(request, 0));

        assertEquals(HttpStatus.INTERNAL_SERVER_ERROR, thrown.getStatusCode());
        assertEquals(FormBodySupport.CONSUMED_MSG, thrown.getReason());
    }

    @Test
    void aFormBodyTruncatedByTheClientStaysABadRequest() {
        // The stream is not finished before the read: the client sent fewer bytes than declared.
        HttpServletRequest request = withStream(form("POST"), 3, emptyStream(false));

        ResponseStatusException thrown = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.readBody(request, 0));

        assertEquals(HttpStatus.BAD_REQUEST, thrown.getStatusCode());
        assertEquals("request body ended after 0 of the declared 3 bytes", thrown.getReason());
    }

    @Test
    void drainedBeforeReadNeedsAServletStreamThatReportsItsEnd() throws IOException {
        assertTrue(FormBodySupport.drainedBeforeRead(emptyStream(true)));
        assertFalse(FormBodySupport.drainedBeforeRead(emptyStream(false)));
        // Not a servlet stream: cannot tell, so the short body keeps the client-side 400.
        assertFalse(FormBodySupport.drainedBeforeRead(new ByteArrayInputStream(new byte[0])));
        ServletInputStream unsupported = new ServletInputStream() {
            @Override
            public boolean isFinished() {
                throw new UnsupportedOperationException("no isFinished");
            }

            @Override
            public boolean isReady() {
                return true;
            }

            @Override
            public void setReadListener(ReadListener listener) {
                // not read asynchronously in these tests
            }

            @Override
            public int read() {
                return -1;
            }
        };
        assertFalse(FormBodySupport.drainedBeforeRead(unsupported));
    }
}
