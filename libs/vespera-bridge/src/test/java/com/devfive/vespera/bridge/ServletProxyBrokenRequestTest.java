package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletInputStream;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collection;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;
import org.springframework.mock.web.MockPart;

/**
 * Requests that do not end the normal way (a body that breaks off, a native
 * call that fails with the body still being read), through the real
 * {@link VesperaProxyController} with only the native call replaced
 * ({@link ProxyNatives}).
 */
class ServletProxyBrokenRequestTest {

    /** What a scripted native bidirectional call does. */
    private interface Rust {
        void run(Consumer<byte[]> header, InputStream request, OutputStream response) throws IOException;
    }

    private static VesperaProxyController controller(Rust rust) {
        return controller(DispatchMode.BIDIRECTIONAL_STREAMING, rust, List.of());
    }

    private static VesperaProxyController controller(DispatchMode mode, Rust rust, List<DispatchObserver> observers) {
        ProxyNatives natives = new ProxyNatives() {
            @Override
            public byte[] sync(byte[] wire, boolean virtual) {
                throw new AssertionError("not a SYNC request");
            }

            @Override
            public CompletableFuture<byte[]> async(byte[] wire) {
                throw new AssertionError("not an ASYNC request");
            }

            @Override
            public void stream(byte[] wire, Consumer<byte[]> header, OutputStream body) {
                throw new AssertionError("not a STREAMING request");
            }

            @Override
            public void streamBoth(byte[] wire, Consumer<byte[]> header, InputStream request, OutputStream body)
                    throws IOException {
                rust.run(header, request, body);
            }
        };
        return new VesperaProxyController(request -> null, request -> mode,
                Runnable::run, 0, 0, "X-Request-Id", observers, null, null,
                new DirectModeDispatcher(true, (app, method, path, query, headers, body, retry, virtual) -> {
                    throw new AssertionError("dispatched");
                }), natives, true);
    }

    /** An upload whose servlet stream is {@code in}, declaring {@code length} bytes ({@code -1}: chunked). */
    private static MockHttpServletRequest upload(InputStream in, long length) {
        MockHttpServletRequest request = new MockHttpServletRequest("PUT", "/files/1") {
            @Override
            public long getContentLengthLong() {
                return length;
            }

            @Override
            public ServletInputStream getInputStream() {
                return new ServletInputStream() {
                    @Override
                    public boolean isFinished() {
                        return false;
                    }

                    @Override
                    public boolean isReady() {
                        return true;
                    }

                    @Override
                    public void setReadListener(ReadListener listener) {}

                    @Override
                    public int read() throws IOException {
                        return in.read();
                    }

                    @Override
                    public int read(byte[] b, int off, int len) throws IOException {
                        return in.read(b, off, len);
                    }
                };
            }
        };
        request.setContentType("application/octet-stream");
        request.addHeader(length < 0 ? "Transfer-Encoding" : "Content-Length", length < 0 ? "chunked" : "" + length);
        return request;
    }

    /**
     * The native call fails while its request producer still sits in a servlet
     * {@code read}: whatever the failure is, the stream position is unknown, so
     * the container must not reuse the connection. Writing the proxy's error
     * dropped the {@code Connection: close} again, because the proxy itself
     * had set it.
     */
    @Test
    void aReadStillInFlightClosesTheConnectionWhateverTheNativeFailure() throws Exception {
        for (Exception failure : new Exception[] {
            new IllegalStateException("scripted"), new VesperaStreamAbortedException("scripted")}) {
            CountDownLatch reading = new CountDownLatch(1);
            CountDownLatch release = new CountDownLatch(1);
            InputStream parked = new InputStream() {
                @Override
                public int read() throws IOException {
                    reading.countDown();
                    try {
                        release.await();
                    } catch (InterruptedException interrupted) {
                        throw new IOException(interrupted);
                    }
                    return -1;
                }
            };
            Thread[] producer = new Thread[1];
            VesperaProxyController controller = controller((header, request, response) -> {
                producer[0] = new Thread(() -> {
                    try {
                        request.read();
                    } catch (IOException ended) {
                        // The test ends the read below.
                    }
                });
                producer[0].start();
                try {
                    assertTrue(reading.await(10, TimeUnit.SECONDS));
                } catch (InterruptedException interrupted) {
                    throw new IOException(interrupted);
                }
                if (failure instanceof RuntimeException unchecked) {
                    throw unchecked;
                }
                throw (IOException) failure;
            });
            MockHttpServletResponse response = new MockHttpServletResponse();
            controller.proxy(upload(parked, -1), response);
            release.countDown();
            producer[0].join(10_000);

            assertEquals(500, response.getStatus());
            assertEquals("close", response.getHeader("Connection"), failure.getClass().getSimpleName());
            assertEquals(List.of("close"), response.getHeaders("Connection"));
        }
    }

    /**
     * A servlet filter that read (part of) a streamed body leaves the proxy a
     * stream that just ends. Rust must see a failed body, not a complete
     * shorter one under the original {@code content-length}: an upload handler
     * would store an empty file and answer {@code 200}. The buffered modes
     * answer such a request {@code 400}.
     */
    @Test
    void aBodyThatEndsBeforeItsDeclaredLengthFailsInsteadOfEnding() throws Exception {
        byte[] sent = "0123456789".getBytes(StandardCharsets.US_ASCII);
        for (int drained : new int[] {0, 4, 10}) {
            Object[] seen = new Object[1];
            VesperaProxyController controller = controller((header, request, response) -> {
                try {
                    seen[0] = request.readAllBytes().length;
                } catch (IOException failed) {
                    seen[0] = failed;
                }
                header.accept(ServletProxyFakes.wire("\"content-type\":\"text/plain\"", new byte[0]));
            });
            InputStream rest = new ByteArrayInputStream(sent, drained, sent.length - drained);
            MockHttpServletResponse response = new MockHttpServletResponse();
            controller.proxy(upload(rest, sent.length), response);
            assertEquals(200, response.getStatus(), "the handler answers");
            assertNull(response.getHeader("Connection"));
            if (drained == 0) {
                assertEquals(sent.length, seen[0], "a whole body ends normally");
            } else {
                IOException failed = assertInstanceOf(IOException.class, seen[0], "drained " + drained);
                assertEquals("request body ended after " + (sent.length - drained) + " of the declared "
                        + sent.length + " bytes", failed.getMessage());
            }
        }
    }

    /**
     * A client that goes away while its body is still being read into a
     * buffered mode: nothing was dispatched and the server did nothing wrong.
     * Observers saw a {@code 500} and every aborted upload logged a WARN with a
     * stack trace; the ASYNC completion path and the WebFlux proxy report the
     * same event as {@code 499} without one. On a real container:
     * {@link ServletProxyUnreadableBodyTest}.
     */
    @Test
    void aClientGoneWhileItsBodyIsReadIsReportedAs499WithoutAWarn() {
        IOException gone = new org.apache.catalina.connector.ClientAbortException(
                new IOException("Connection reset by peer"));
        InputStream breaks = new InputStream() {
            private int left = 3;

            @Override
            public int read() throws IOException {
                if (left-- > 0) {
                    return 'x';
                }
                throw gone;
            }
        };
        Logger logger = (Logger) LoggerFactory.getLogger(VesperaProxyController.class);
        ListAppender<ILoggingEvent> logged = new ListAppender<>();
        logged.start();
        logger.addAppender(logged);
        try {
            for (DispatchMode mode : new DispatchMode[] {
                DispatchMode.DIRECT, DispatchMode.SYNC, DispatchMode.STREAMING, DispatchMode.ASYNC}) {
                for (long length : new long[] {10, -1}) {
                    List<DispatchEvent> events = new ArrayList<>();
                    VesperaProxyController controller = controller(mode, null, List.of(events::add));
                    MockHttpServletResponse response = new MockHttpServletResponse();
                    assertSame(gone, assertThrows(IOException.class,
                            () -> controller.proxy(upload(breaks, length), response)), "the container ends the request");
                    assertEquals(1, events.size());
                    assertEquals(499, events.get(0).status(), mode + " with length " + length);
                    assertEquals("/files/1", events.get(0).path());
                    assertEquals(mode, events.get(0).mode());
                }
            }
            assertEquals(List.of(), logged.list.stream().filter(event -> event.getLevel().isGreaterOrEqual(Level.WARN))
                    .map(ILoggingEvent::getFormattedMessage).toList());
        } finally {
            logger.detachAppender(logged);
        }
    }

    /**
     * The container parsed a chunked multipart upload into parts (a CSRF filter asking for
     * {@code getParameter("_csrf")}). Its parser stops at the last delimiter, so the stream has
     * not ended yet and only turns out to be empty once it is read: every mode handed Rust an
     * empty body instead of answering the documented {@code 500}.
     */
    @Test
    void aChunkedMultipartBodyParsedByAFilterIsNeverForwardedEmpty() throws Exception {
        for (DispatchMode mode : DispatchMode.values()) {
            // Nothing is left, or the line break behind the last delimiter.
            for (String left : new String[] {"", "\r\n"}) {
                List<DispatchEvent> events = new ArrayList<>();
                VesperaProxyController controller = controller(mode, (header, request, response) -> {
                    int status = 200;
                    try {
                        request.readAllBytes();
                    } catch (IOException aborted) {
                        status = 400;
                    }
                    byte[] answer = ServletProxyFakes.wire("", new byte[0]);
                    answer[new String(answer, StandardCharsets.ISO_8859_1).indexOf("200")] = (byte) ('0' + status / 100);
                    header.accept(answer);
                    response.write("rust".getBytes(StandardCharsets.US_ASCII));
                }, List.of(events::add));
                MockHttpServletRequest upload =
                        upload(new ByteArrayInputStream(left.getBytes(StandardCharsets.US_ASCII)), -1);
                upload.setContentType("multipart/form-data; boundary=b");
                upload.addPart(new MockPart("file", "a.txt", new byte[3]));
                MockHttpServletResponse response = new MockHttpServletResponse();
                controller.proxy(upload, response);
                assertEquals(500, response.getStatus(), mode + " with " + left.length() + " bytes left");
                assertEquals(MultipartBodySupport.CONSUMED_MSG, response.getContentAsString());
                assertEquals(1, events.size());
                assertEquals(500, events.get(0).status());
            }
        }
    }

    /** An empty upload that nothing parsed is the client's own, and so is a body with content. */
    @Test
    void aChunkedMultipartBodyOfTheClientIsForwardedAsItIs() throws Exception {
        for (String sent : new String[] {"", "--b--", "--b\r\n\r\nx\r\n--b--\r\n"}) {
            String[] seen = new String[1];
            VesperaProxyController controller = controller((header, request, response) -> {
                seen[0] = new String(request.readAllBytes(), StandardCharsets.US_ASCII);
                header.accept(ServletProxyFakes.wire("", new byte[0]));
            });
            MockHttpServletRequest upload =
                    upload(new ByteArrayInputStream(sent.getBytes(StandardCharsets.US_ASCII)), -1);
            upload.setContentType("multipart/form-data; boundary=b");
            MockHttpServletResponse response = new MockHttpServletResponse();
            controller.proxy(upload, response);
            assertEquals(200, response.getStatus());
            assertEquals(sent, seen[0]);
        }
    }

    /** Without a declared length the end of the stream is the end of the body, wherever it is. */
    @Test
    void aBodyOfUndeclaredLengthMayEndAnywhere() throws Exception {
        for (int length : new int[] {0, 7}) {
            Object[] seen = new Object[1];
            VesperaProxyController controller = controller((header, request, response) -> {
                int count = 0;
                while (request.read() >= 0) {
                    count++;
                }
                seen[0] = count;
                header.accept(ServletProxyFakes.wire("", new byte[0]));
            });
            controller.proxy(upload(new ByteArrayInputStream(new byte[length]), -1), new MockHttpServletResponse());
            assertEquals(length, seen[0]);
        }
    }

    /**
     * Tomcat lists a response header once per line, in the spelling it was
     * added with: a filter's {@code Vary} and Rust's {@code vary} are two
     * names there. A proxy error keeps the filter's value once, not once per
     * spelling.
     */
    @Test
    void aProxyErrorKeepsAFilterHeaderOnceWhateverSpellingsTheContainerLists() {
        MockHttpServletResponse container = new MockHttpServletResponse() {
            @Override
            public Collection<String> getHeaderNames() {
                return List.of("Vary", "vary", "Set-Cookie", "set-cookie");
            }
        };
        container.addHeader("Vary", "Origin");
        container.addHeader("Set-Cookie", "filter=1");
        ProxyServletResponse response = new ProxyServletResponse(container, null, null);
        response.addHeader("vary", "accept-encoding");
        response.addHeader("set-cookie", "rust=1");

        response.resetProxyOutput();

        assertEquals(List.of("Origin"), container.getHeaders("Vary"));
        assertEquals(List.of("filter=1"), container.getHeaders("Set-Cookie"));
    }
}
