package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertTrue;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.classic.spi.ThrowableProxy;
import ch.qos.logback.core.read.ListAppender;
import jakarta.servlet.Filter;
import jakarta.servlet.FilterChain;
import jakarta.servlet.ReadListener;
import jakarta.servlet.ServletException;
import jakarta.servlet.ServletInputStream;
import jakarta.servlet.ServletRequest;
import jakarta.servlet.ServletResponse;
import jakarta.servlet.http.HttpServletRequest;
import jakarta.servlet.http.HttpServletRequestWrapper;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.SocketException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.zip.GZIPInputStream;
import java.util.zip.GZIPOutputStream;
import java.util.zip.ZipException;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.api.extension.ExtendWith;
import org.slf4j.LoggerFactory;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.SpringBootConfiguration;
import org.springframework.boot.autoconfigure.EnableAutoConfiguration;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.ConfigurableApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.support.GenericApplicationContext;

/**
 * A request body that cannot be read, on a real Tomcat behind a filter that
 * replaces the body (request decompression, a body kept in some store). Who
 * broke it decides the outcome: a client that went away is a {@code 499} without
 * a WARN, framing or timing the container refuses is the container's own answer,
 * and everything else is a failure of this server that the connected client,
 * the observers and the log must all be told as the same {@code 500}.
 */
@ExtendWith(NativeConfigReset.class)
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class ServletProxyUnreadableBodyTest {
    /** The modes that read the whole body before anything is dispatched; ASYNC also ends the request elsewhere. */
    private static final DispatchMode[] BUFFERED = {
        DispatchMode.DIRECT, DispatchMode.SYNC, DispatchMode.STREAMING, DispatchMode.ASYNC};
    private static final byte[] ANSWER = ServletProxyFakes.wire("\"content-type\":\"text/plain\"", "ok".getBytes(StandardCharsets.US_ASCII));

    private final BlockingQueue<DispatchEvent> events = new LinkedBlockingQueue<>();
    private final BlockingQueue<byte[]> dispatched = new LinkedBlockingQueue<>();
    /** One entry per request the container has handed to the filters. */
    private final BlockingQueue<String> arrived = new LinkedBlockingQueue<>();
    private final Logger logger = (Logger) LoggerFactory.getLogger(VesperaProxyController.class);
    private final ListAppender<ILoggingEvent> logged = new ListAppender<>();
    private ConfigurableApplicationContext context;
    private int port;

    @SpringBootConfiguration
    @EnableAutoConfiguration
    static class App {
        @Bean
        VesperaProxyController proxy(ServletProxyUnreadableBodyTest test) {
            return test.controller();
        }

        @Bean
        FilterRegistrationBean<Filter> bodyFilter(ServletProxyUnreadableBodyTest test) {
            return new FilterRegistrationBean<>((request, response, chain) -> {
                test.arrived.add(((HttpServletRequest) request).getRequestURI());
                replaceBody(request, response, chain);
            });
        }
    }

    @BeforeAll
    void start() {
        SpringApplication app = new SpringApplication(App.class);
        app.addInitializers(ctx -> ((GenericApplicationContext) ctx)
                .registerBean(ServletProxyUnreadableBodyTest.class, () -> this));
        context = app.run("--server.port=0", "--spring.main.banner-mode=off", "--server.tomcat.connection-timeout=1s",
                "--springdoc.api-docs.enabled=false", "--springdoc.swagger-ui.enabled=false");
        port = Integer.parseInt(context.getEnvironment().getProperty("local.server.port"));
    }

    @AfterAll
    void stop() {
        context.close();
    }

    @BeforeEach
    void listen() {
        events.clear();
        dispatched.clear();
        arrived.clear();
        logged.list.clear();
        logged.start();
        logger.addAppender(logged);
    }

    @AfterEach
    void detach() {
        logger.detachAppender(logged);
    }

    // ── The application ─────────────────────────────────────────────────

    private VesperaProxyController controller() {
        ProxyNatives natives = new ProxyNatives() {
            @Override
            public byte[] sync(byte[] wire, boolean virtual) {
                dispatched.add(wire);
                return ANSWER;
            }

            @Override
            public CompletableFuture<byte[]> async(byte[] wire) {
                dispatched.add(wire);
                return CompletableFuture.completedFuture(ANSWER);
            }

            @Override
            public void stream(byte[] wire, Consumer<byte[]> header, OutputStream body) throws IOException {
                dispatched.add(wire);
                header.accept(ServletProxyFakes.wire("\"content-type\":\"text/plain\"", new byte[0]));
                body.write("ok".getBytes(StandardCharsets.US_ASCII));
            }

            @Override
            public void streamBoth(byte[] wire, Consumer<byte[]> header, InputStream request, OutputStream body) {
                throw new AssertionError("not a buffered mode");
            }
        };
        VesperaDirectBufferPool.DirectDispatcher rust = (in, length, out) -> {
            byte[] wire = new byte[length];
            in.get(0, wire);
            dispatched.add(wire);
            out.put(0, ANSWER);
            return ANSWER.length;
        };
        DirectModeDispatcher direct = new DirectModeDispatcher(true, new DirectModeDispatcher.PooledDispatch() {
            @Override
            public ByteBuffer dispatch(String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, byte[] body, boolean retry, boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        BridgeThreadState.current(), app, method, path, query, headers, body, retry, rust);
            }

            @Override
            public ByteBuffer dispatch(BridgeThreadState state, String app, String method, String path, String query,
                    VesperaBridge.HeaderSource headers, VesperaDirectBufferPool.PooledBody body, boolean retry,
                    boolean virtual) {
                return VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        state, app, method, path, query, headers, body, retry, rust);
            }
        });
        return new VesperaProxyController(request -> null, request -> DispatchMode.valueOf(request.getHeader("x-mode")),
                Runnable::run, VesperaProxyController.DEFAULT_MAX_BUFFERED_REQUEST_BYTES,
                VesperaProxyController.DEFAULT_MAX_BUFFERED_RESPONSE_BYTES, "X-Request-Id", List.of(events::add), null,
                null, direct, natives, true);
    }

    /** An application's filter: {@code x-body} says where the body it hands on comes from. */
    private static void replaceBody(ServletRequest request, ServletResponse response, FilterChain chain)
            throws IOException, ServletException {
        String kind = ((HttpServletRequest) request).getHeader("x-body");
        chain.doFilter(kind == null ? request : new ReplacedBody((HttpServletRequest) request, kind), response);
    }

    private static final class ReplacedBody extends HttpServletRequestWrapper {
        private final String kind;
        private ServletInputStream replaced;

        ReplacedBody(HttpServletRequest request, String kind) {
            super(request);
            this.kind = kind;
        }

        /** {@code -sized}: a filter that does not hide the length of what it replaced. */
        @Override
        public long getContentLengthLong() {
            return kind.endsWith("-sized") ? super.getContentLengthLong() : -1;
        }

        @Override
        public int getContentLength() {
            return (int) getContentLengthLong();
        }

        @Override
        public String getHeader(String name) {
            return name.equalsIgnoreCase("content-length") && getContentLengthLong() < 0 ? null : super.getHeader(name);
        }

        @Override
        public ServletInputStream getInputStream() throws IOException {
            if (replaced == null) {
                InputStream container = super.getInputStream();
                InputStream source = kind.startsWith("gunzip") ? new GZIPInputStream(container) : new FailingStore();
                replaced = new ServletInputStream() {
                    @Override
                    public boolean isFinished() {
                        return false;
                    }

                    @Override
                    public boolean isReady() {
                        return true;
                    }

                    @Override
                    public void setReadListener(ReadListener listener) {
                        throw new IllegalStateException();
                    }

                    @Override
                    public int read() throws IOException {
                        return source.read();
                    }

                    @Override
                    public int read(byte[] b, int off, int len) throws IOException {
                        return source.read(b, off, len);
                    }
                };
            }
            return replaced;
        }
    }

    /** The store a filter reads the body from drops its connection half way. */
    private static final class FailingStore extends InputStream {
        private int left = 100;

        @Override
        public int read() throws IOException {
            if (left-- > 0) {
                return 's';
            }
            throw new SocketException("Connection reset by peer");
        }
    }

    // ── Requests ────────────────────────────────────────────────────────

    private static byte[] request(DispatchMode mode, String replaced, long length, byte[] body) {
        String head = "POST /files HTTP/1.1\r\nHost: test\r\nX-Request-Id: id-1\r\nx-mode: " + mode + "\r\n"
                + (replaced == null ? "" : "x-body: " + replaced + "\r\nContent-Encoding: gzip\r\n")
                + (length < 0 ? "Transfer-Encoding: chunked\r\n\r\n" : "Content-Length: " + length + "\r\n\r\n");
        byte[] start = head.getBytes(StandardCharsets.US_ASCII);
        byte[] request = Arrays.copyOf(start, start.length + body.length);
        System.arraycopy(body, 0, request, start.length, body.length);
        return request;
    }

    private static byte[] file(int length) {
        byte[] file = new byte[length];
        for (int i = 0; i < length; i++) {
            file[i] = (byte) (i * 31 + (i >>> 5));
        }
        return file;
    }

    private static byte[] gzip(int length) throws IOException {
        ByteArrayOutputStream packed = new ByteArrayOutputStream();
        try (GZIPOutputStream out = new GZIPOutputStream(packed)) {
            out.write(file(length));
        }
        return packed.toByteArray();
    }

    private DispatchEvent event(String what) throws InterruptedException {
        DispatchEvent event = events.poll(20, TimeUnit.SECONDS);
        assertTrue(event != null, () -> what + " was never reported");
        return event;
    }

    private List<ILoggingEvent> warnings() {
        return List.copyOf(logged.list).stream().filter(line -> line.getLevel().isGreaterOrEqual(Level.WARN)).toList();
    }

    // ── Outcomes ────────────────────────────────────────────────────────

    /** Whole, whether or not the filter hides the length of the packed body. */
    @Test
    void aBodyTheFilterCanReadIsForwarded() throws Exception {
        byte[] packed = gzip(5000);
        try (RawHttpConnection client = new RawHttpConnection(port)) {
            for (DispatchMode mode : BUFFERED) {
                for (String filter : new String[] {"gunzip", "gunzip-sized"}) {
                    String what = filter + " in " + mode;
                    RawHttpConnection.Response answer =
                            client.exchange(request(mode, filter, packed.length, packed), false);
                    assertEquals(200, answer.status(), what + ": " + answer.describe());
                    assertEquals(200, event(what).status(), what);
                    byte[] wire = dispatched.remove();
                    int body = 4 + VesperaWireCodec.readHeaderLength(wire);
                    assertArrayEquals(file(5000), Arrays.copyOfRange(wire, body, wire.length), what);
                    if (filter.endsWith("-sized")) {
                        String header = new String(wire, 4, body - 4, StandardCharsets.UTF_8);
                        assertTrue(header.contains("\"content-length\":\"5000\""), header);
                    }
                }
            }
        }
        assertTrue(dispatched.isEmpty());
    }

    /**
     * The client is still connected and waits: it must learn that its request
     * failed. Rethrown to Spring, such a failure was Boot's {@code /error} page,
     * or worse: Spring 6.2 takes an {@code EOFException} (a truncated gzip body)
     * and a reset of any connection for a client that went away and leaves the
     * response alone, which was an empty {@code 200}.
     */
    @Test
    void aFailingFilterStreamIsTheSame500ForClientObserverAndLog() throws Exception {
        byte[] packed = gzip(5000);
        // Within its header: a filter that keeps the packed length would else have that many unpacked bytes.
        byte[] truncated = Arrays.copyOf(packed, 12);
        byte[] corrupt = "this is not a gzip body".getBytes(StandardCharsets.US_ASCII);
        for (DispatchMode mode : BUFFERED) {
            for (String suffix : new String[] {"", "-sized"}) {
                refused(mode, "gunzip" + suffix, corrupt, ZipException.class);
                refused(mode, "gunzip" + suffix, truncated, EOFException.class);
                refused(mode, "store" + suffix, packed, SocketException.class);
            }
        }
        // The stream itself cannot be had: known before a streamed upload is handed to Rust.
        refused(DispatchMode.BIDIRECTIONAL_STREAMING, "gunzip", corrupt, ZipException.class);
        assertTrue(dispatched.isEmpty());
    }

    private void refused(DispatchMode mode, String filter, byte[] body, Class<? extends IOException> failure)
            throws Exception {
        String what = failure.getSimpleName() + " behind " + filter + " in " + mode;
        logged.list.clear();
        try (RawHttpConnection client = new RawHttpConnection(port)) {
            RawHttpConnection.Response answer = client.exchange(request(mode, filter, body.length, body), false);
            assertEquals(500, answer.status(), what + ": " + answer.describe());
            assertEquals(ProxyErrors.GENERIC_FAILURE, answer.text(), what);
            assertEquals("id-1", answer.header("X-Request-Id"), what);
            assertEquals(answer.status(), event(what).status(), what);
        }
        assertTrue(events.isEmpty(), what + " was reported twice");
        List<ILoggingEvent> warnings = warnings();
        assertEquals(1, warnings.size(), what);
        assertInstanceOf(failure, ((ThrowableProxy) warnings.get(0).getThrowableProxy()).getThrowable(), what);
    }

    /** With and without a filter in between, closed and reset. */
    @Test
    void aClientThatBreaksOffItsBodyIsReportedAs499WithoutAWarn() throws Exception {
        byte[] packed = gzip(5000);
        for (DispatchMode mode : BUFFERED) {
            for (String filter : new String[] {null, "gunzip", "gunzip-sized"}) {
                for (boolean reset : new boolean[] {false, true}) {
                    String what = (reset ? "a reset" : "a close") + " behind " + filter + " in " + mode;
                    RawHttpConnection client = new RawHttpConnection(port);
                    client.send(request(mode, filter, packed.length, Arrays.copyOf(packed, packed.length / 2)));
                    // A reset discards what the server has not read yet, on some systems the whole request.
                    assertTrue(arrived.poll(20, TimeUnit.SECONDS) != null, () -> what + " never arrived");
                    if (reset) {
                        client.socket.setSoLinger(true, 0);
                    }
                    client.close();
                    DispatchEvent event = event(what);
                    assertEquals(499, event.status(), what);
                    assertEquals("/files", event.path(), what);
                    assertEquals(mode, event.mode(), what);
                }
            }
        }
        assertEquals(List.of(), warnings().stream().map(ILoggingEvent::getFormattedMessage).toList());
        assertTrue(dispatched.isEmpty());
        assertTrue(events.isEmpty());
    }

    /** The container answers these itself; the client is still there to read it. */
    @Test
    void aBodyTheContainerRefusesIsReportedWithTheStatusTheClientGets() throws Exception {
        for (DispatchMode mode : BUFFERED) {
            for (String filter : new String[] {null, "gunzip"}) {
                byte[] framing = "5\r\nhello\r\nzz\r\n".getBytes(StandardCharsets.US_ASCII);
                if (filter != null) {
                    byte[] packed = gzip(5000);
                    ByteArrayOutputStream chunk = new ByteArrayOutputStream();
                    chunk.write("14\r\n".getBytes(StandardCharsets.US_ASCII));
                    chunk.write(packed, 0, 20);
                    chunk.write("\r\nzz\r\n".getBytes(StandardCharsets.US_ASCII));
                    framing = chunk.toByteArray();
                }
                answeredByTheContainer(400, request(mode, filter, -1, framing), "bad chunk in " + mode + " behind " + filter);
            }
            // Three of ten bytes, then silence.
            answeredByTheContainer(408, request(mode, null, 10, new byte[3]), "a stalled body in " + mode);
        }
        assertEquals(List.of(), warnings().stream().map(ILoggingEvent::getFormattedMessage).toList());
        assertTrue(dispatched.isEmpty());
    }

    private void answeredByTheContainer(int status, byte[] request, String what) throws Exception {
        try (RawHttpConnection client = new RawHttpConnection(port)) {
            RawHttpConnection.Response answer = client.exchange(request, false);
            assertEquals(status, answer.status(), what + ": " + answer.describe());
            assertEquals(status, event(what).status(), what);
            assertTrue(events.isEmpty(), what + " was reported twice");
        }
    }
}
