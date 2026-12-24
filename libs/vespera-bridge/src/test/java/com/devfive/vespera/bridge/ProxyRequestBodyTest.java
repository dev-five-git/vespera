package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import java.io.ByteArrayInputStream;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.web.server.ResponseStatusException;

/**
 * Single-copy request bodies ({@link ProxyRequestBody#encodeWithBody}), the
 * form / multipart-only drained-stream probe, and the stackless
 * client-triggerable rejections.
 */
class ProxyRequestBodyTest {

    private static byte[] bytes(int size) {
        byte[] body = new byte[size];
        for (int i = 0; i < size; i++) {
            body[i] = (byte) i;
        }
        return body;
    }

    /** A POST whose stream delivers {@code sent} while declaring {@code declared} bytes. */
    private static MockHttpServletRequest post(String contentType, byte[] sent, int declared,
            AtomicInteger isFinishedCalls) {
        MockHttpServletRequest request = new MockHttpServletRequest("POST", "/items") {
            @Override
            public ServletInputStream getInputStream() {
                ByteArrayInputStream in = new ByteArrayInputStream(sent);
                return new ServletInputStream() {
                    @Override
                    public int read() {
                        return in.read();
                    }

                    @Override
                    public int read(byte[] b, int off, int len) {
                        return in.read(b, off, len);
                    }

                    @Override
                    public boolean isFinished() {
                        isFinishedCalls.incrementAndGet();
                        return in.available() == 0;
                    }

                    @Override
                    public boolean isReady() {
                        return true;
                    }

                    @Override
                    public void setReadListener(ReadListener listener) {
                        throw new UnsupportedOperationException();
                    }
                };
            }

            @Override
            public long getContentLengthLong() {
                return declared;
            }
        };
        request.setContentType(contentType);
        request.addHeader("Content-Length", Integer.toString(declared));
        return request;
    }

    @Test
    void singleCopyWireIsByteIdenticalToTheBufferedPath() throws Exception {
        for (int size : new int[] {1, 2048, 8193, 64 * 1024}) {
            byte[] body = bytes(size);
            AtomicInteger probes = new AtomicInteger();
            MockHttpServletRequest request = post("application/json", body, size, probes);
            RequestShape shape = RequestShape.from(request);
            assertTrue(ProxyRequestBody.singleCopy(request, shape, 0, 256 * 1024));

            byte[] wire = ProxyRequestBody.encodeWithBody("admin", "POST", "/items", "a=1",
                    VesperaProxyController.requestHeaders(request, null, null), request, shape, 0);
            byte[] expected = VesperaBridge.encodeRequest("admin", "POST", "/items", "a=1",
                    VesperaProxyController.requestHeaders(request, null, null), body);
            assertArrayEquals(expected, wire, "size " + size);
            assertEquals(0, probes.get(), "no drained-stream probe for a JSON body");
        }
    }

    @Test
    void singleCopyShortBodyIsAStacklessBadRequest() {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest request = post("application/json", bytes(10), 32, probes);
        RequestShape shape = RequestShape.from(request);
        ResponseStatusException rejected = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.encodeWithBody(null, "POST", "/items", "",
                        VesperaProxyController.requestHeaders(request, null, null), request, shape, 0));
        assertEquals(400, rejected.getStatusCode().value());
        assertEquals("request body ended after 10 of the declared 32 bytes", rejected.getReason());
        assertEquals(0, rejected.getStackTrace().length, "client-triggerable: no stack captured");
    }

    /**
     * A filter's stream may go on behind the declared length: the whole body then, for the
     * array path to forward with its own length, still under the cap. The container's own
     * stream ends there and is not read again.
     */
    @Test
    void aBodyLongerThanDeclaredIsReadToItsEnd() throws Exception {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest container = post("application/json", bytes(300), 32, probes);
        HttpServletRequest filtered = new HttpServletRequestWrapper(container);
        RequestShape shape = RequestShape.from(filtered);
        for (long cap : new long[] {0, 300, 1000, Long.MAX_VALUE}) {
            ProxyRequestBody.LongerBody longer = assertThrows(ProxyRequestBody.LongerBody.class,
                    () -> encode(filtered, shape, cap));
            assertArrayEquals(bytes(300), longer.body);
            assertArrayEquals(bytes(300), ProxyRequestBody.readBody(filtered, shape, cap));
        }
        for (long cap : new long[] {32, 33, 299}) {
            for (Executable read : new Executable[] {
                () -> encode(filtered, shape, cap), () -> ProxyRequestBody.readBody(filtered, shape, cap)}) {
                ResponseStatusException rejected = assertThrows(ResponseStatusException.class, read);
                assertEquals(413, rejected.getStatusCode().value());
                assertTrue(rejected.getReason().contains("more than " + cap + " bytes"), rejected.getReason());
            }
        }
        assertArrayEquals(bytes(32), ProxyRequestBody.readBody(container, shape, 0));
        byte[] wire = encode(container, shape, 0);
        assertArrayEquals(bytes(32), Arrays.copyOfRange(wire, wire.length - 32, wire.length));
    }

    private static byte[] encode(HttpServletRequest request, RequestShape shape, long cap) throws Exception {
        return ProxyRequestBody.encodeWithBody(null, "POST", "/items", "",
                VesperaProxyController.requestHeaders(request, null, null), request, shape, cap);
    }

    @Test
    void singleCopyEligibility() {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest json = post("application/json", bytes(100), 100, probes);
        assertTrue(ProxyRequestBody.singleCopy(json, RequestShape.from(json), 100, 100));
        assertFalse(ProxyRequestBody.singleCopy(json, RequestShape.from(json), 99, 100), "over the cap");
        assertFalse(ProxyRequestBody.singleCopy(json, RequestShape.from(json), 0, 99), "over the gate");
        MockHttpServletRequest form = post("application/x-www-form-urlencoded", bytes(10), 10, probes);
        assertFalse(ProxyRequestBody.singleCopy(form, RequestShape.from(form), 0, 100), "form keeps recovery");
        MockHttpServletRequest multipart = post("multipart/form-data; boundary=x", bytes(10), 10, probes);
        assertFalse(ProxyRequestBody.singleCopy(multipart, RequestShape.from(multipart), 0, 100));
        MockHttpServletRequest empty = post("application/json", new byte[0], 0, probes);
        assertFalse(ProxyRequestBody.singleCopy(empty, RequestShape.from(empty), 0, 100));
    }

    @Test
    void drainedProbeRunsOnlyForFormAndMultipartBodies() throws Exception {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest json = post("application/json", bytes(5), 5, probes);
        assertArrayEquals(bytes(5), ProxyRequestBody.readBody(json, RequestShape.from(json), 0));
        assertEquals(0, probes.get());

        MockHttpServletRequest form = post("application/x-www-form-urlencoded", "a=b".getBytes(), 3, probes);
        assertArrayEquals("a=b".getBytes(), ProxyRequestBody.readBody(form, RequestShape.from(form), 0));
        assertEquals(1, probes.get());

        MockHttpServletRequest multipart = post("multipart/form-data; boundary=x", bytes(4), 4, probes);
        ProxyRequestBody.readBody(multipart, RequestShape.from(multipart), 0);
        assertEquals(2, probes.get());
    }

    @Test
    void exactReadTrimsAShortBodyAndRejectsItLikeBefore() {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest request = post("application/octet-stream", bytes(7), 20, probes);
        ResponseStatusException rejected = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.readBody(request, RequestShape.from(request), 0));
        assertEquals(400, rejected.getStatusCode().value());
        assertEquals("request body ended after 7 of the declared 20 bytes", rejected.getReason());
    }

    @Test
    void exactReadReturnsWhatArrived() throws Exception {
        byte[] sent = bytes(300);
        byte[] read = ProxyRequestBody.readBufferedBody(new ByteArrayInputStream(sent), 500, 0, 1 << 20);
        assertArrayEquals(sent, read, "short stream: trimmed to the bytes that arrived");
        byte[] large = bytes((int) ProxyRequestBody.EXACT_READ_GATE + 1);
        assertArrayEquals(large, ProxyRequestBody.readBufferedBody(
                new ByteArrayInputStream(large), large.length, 0, Integer.MAX_VALUE - 64));
    }

    @Test
    void tooLargeRejectionsAreStackless() {
        AtomicInteger probes = new AtomicInteger();
        MockHttpServletRequest request = post("application/json", bytes(10), 10, probes);
        ResponseStatusException rejected = assertThrows(ResponseStatusException.class,
                () -> ProxyRequestBody.readBody(request, RequestShape.from(request), 5));
        assertEquals(413, rejected.getStatusCode().value());
        assertEquals(0, rejected.getStackTrace().length);
        assertInstanceOf(ProxyRejection.class, ProxyRequestBody.undeclaredPayloadTooLarge(1));
    }

    @Test
    void unknownAppFromTheBuiltInResolverIsStacklessWithTheSameMessage() {
        AppHeaderSelection selection = new AppHeaderSelection(
                org.slf4j.LoggerFactory.getLogger(ProxyRequestBodyTest.class), "X-Vespera-App",
                java.util.List.of("admin"));
        UnknownAppException unknown = assertThrows(UnknownAppException.class,
                () -> selection.resolve("nope"));
        assertEquals(0, unknown.getStackTrace().length);
        assertEquals(new UnknownAppException("nope").getMessage(), unknown.getMessage());
        assertEquals("nope", unknown.appName());
        assertTrue(new UnknownAppException("nope").getStackTrace().length > 0,
                "the public constructor keeps its stack");
        assertFalse(Arrays.asList(unknown.getSuppressed()).iterator().hasNext());
    }
}
