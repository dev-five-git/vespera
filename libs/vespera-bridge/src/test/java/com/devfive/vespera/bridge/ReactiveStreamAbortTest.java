package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.call;
import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import com.devfive.vespera.bridge.ReactiveTestSupport.Result;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.net.SocketException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.test.web.reactive.server.WebTestClient;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.server.WebFilter;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;

/**
 * The reactive twin of {@link StreamAbortHandlingTest}: a streamed response
 * that fails after the Rust header was applied. While the response is
 * uncommitted, Rust's status and headers are discarded and the proxy answers
 * its own {@code 500} (flagged panicked for a Rust panic); once committed, the
 * connection is aborted so the client never sees a cleanly completed body.
 */
class ReactiveStreamAbortTest {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    private static final String BODY_ABORTED =
            "vespera: response body stream aborted after the header was committed";

    /** A Rust header carrying headers that must not survive a proxy error. */
    private static final byte[] RUST_HEADER = responseWire(200,
            "{\"content-type\":\"text/event-stream\",\"set-cookie\":\"session=rust\","
                    + "\"cache-control\":\"max-age=600\",\"x-upstream\":\"rust\","
                    + "\"access-control-allow-origin\":\"https://rust\",\"x-request-id\":\"rust-rid\"}",
            "");

    private final FakeTransport transport = new FakeTransport();
    private final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
    private final List<AnnotationConfigApplicationContext> contexts = new ArrayList<>();
    private DisposableServer server;
    /** Own pool: no other test can saturate it (a 503 would hide the abort path). */
    private final VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(2, 4);

    @AfterEach
    void close() {
        if (server != null) {
            server.disposeNow();
        }
        contexts.forEach(AnnotationConfigApplicationContext::close);
        streaming.close();
    }

    private AnnotationConfigApplicationContext context() {
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(events::add), CorsHandling.RUST, streaming);
        AnnotationConfigApplicationContext ctx = new AnnotationConfigApplicationContext();
        ctx.register(WebFluxConfig.class);
        ctx.registerBean(VesperaReactiveHandlerMapping.class,
                () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
        // A filter-owned header and a CORS header Rust's value replaces (CorsHandling.RUST).
        ctx.registerBean("securityHeaders", WebFilter.class, () -> (exchange, chain) -> {
            exchange.getResponse().getHeaders().set("X-Frame-Options", "DENY");
            exchange.getResponse().getHeaders().set("Access-Control-Allow-Origin", "https://spring");
            return chain.filter(exchange);
        });
        ctx.refresh();
        contexts.add(ctx);
        return ctx;
    }

    private Result stream() {
        return call(WebTestClient.bindToApplicationContext(context()).build().get().uri("/events")
                .header(HttpHeaders.ACCEPT, "text/event-stream")
                .header("X-Request-Id", "rid-1"));
    }

    private DispatchEvent awaitEvent() throws InterruptedException {
        long deadline = System.nanoTime() + Duration.ofSeconds(5).toNanos();
        while (events.isEmpty() && System.nanoTime() < deadline) {
            Thread.sleep(5);
        }
        assertFalse(events.isEmpty(), "no DispatchEvent");
        return events.get(events.size() - 1);
    }

    @Test
    void uncommittedPanicIsReplacedByAPanicked500() throws Exception {
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of();
        transport.streamFailure = new VesperaStreamAbortedException(VesperaStreamAbortedException.PANIC_MESSAGE);

        Result result = stream();

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.CONTENT_TYPE, result.header(HttpHeaders.CONTENT_TYPE));
        assertEquals(ProxyErrors.RUST_PANIC, result.body());
        assertNull(result.header(HttpHeaders.SET_COOKIE), "Rust's Set-Cookie is dropped");
        assertNull(result.header(HttpHeaders.CACHE_CONTROL), "Rust's Cache-Control is dropped");
        assertNull(result.header("X-Upstream"));
        assertEquals("rid-1", result.header("X-Request-Id"), "the request-id echo is restored");
        assertEquals("DENY", result.header("X-Frame-Options"), "filter headers survive");
        assertEquals("https://spring", result.header("Access-Control-Allow-Origin"),
                "a filter value Rust replaced is restored");
        DispatchEvent event = awaitEvent();
        assertEquals(500, event.status());
        assertTrue(event.panicked());
        assertEquals(DispatchMode.STREAMING, event.mode());
    }

    @Test
    void uncommittedBodyAbortIsReplacedByA500() throws Exception {
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of();
        transport.streamFailure = new VesperaStreamAbortedException(BODY_ABORTED);

        Result result = stream();

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.STREAM_ABORTED, result.body());
        assertNull(result.header(HttpHeaders.SET_COOKIE));
        DispatchEvent event = awaitEvent();
        assertEquals(500, event.status());
        assertFalse(event.panicked());
    }

    @Test
    void bodyThatFailsBeforeItsFirstFlushHintIsReplacedByA500() throws Exception {
        // Rust coalesced a ready event and the error: one body write, no flush
        // hint. The event must not commit Rust's 200 and headers.
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of("data: 1\n\n");
        transport.streamFlush = false;
        transport.streamFailure = new VesperaStreamAbortedException(BODY_ABORTED);

        Result result = stream();

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.STREAM_ABORTED, result.body());
        assertNull(result.header(HttpHeaders.SET_COOKIE), "Rust's Set-Cookie is dropped");
        assertNull(result.header(HttpHeaders.CACHE_CONTROL), "Rust's Cache-Control is dropped");
        assertEquals(500, awaitEvent().status());
    }

    /**
     * The same failure on the implicit path (a bodyless GET with a wildcard
     * or no {@code Accept}, what {@code curl} / {@code fetch()} send): a Rust
     * event-stream {@code Content-Type} must keep the hold, so the error
     * shape does not depend on the client's {@code Accept}.
     */
    @Test
    void implicitStreamThatFailsBeforeItsFirstFlushHintIsReplacedByA500() throws Exception {
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of("data: 1\n\n");
        transport.streamFlush = false;
        transport.streamFailure = new VesperaStreamAbortedException(VesperaStreamAbortedException.PANIC_MESSAGE);
        transport.streamImplicitRequests = true;
        WebTestClient client = WebTestClient.bindToApplicationContext(context()).build();

        Result wildcard = call(client.get().uri("/events").header(HttpHeaders.ACCEPT, "*/*"));
        assertEquals(500, wildcard.status());
        assertEquals(ProxyErrors.RUST_PANIC, wildcard.body());
        assertNull(wildcard.header(HttpHeaders.SET_COOKIE), "Rust's Set-Cookie is dropped");
        assertNull(wildcard.header(HttpHeaders.CACHE_CONTROL), "Rust's Cache-Control is dropped");
        DispatchEvent event = awaitEvent();
        assertEquals(500, event.status());
        assertTrue(event.panicked());
        assertEquals(DispatchMode.STREAMING, event.mode());

        events.clear();
        Result noAccept = call(client.get().uri("/events"));
        assertEquals(500, noAccept.status());
        assertEquals(ProxyErrors.RUST_PANIC, noAccept.body());
        assertEquals(500, awaitEvent().status());
    }

    /**
     * An implicit stream's gate with a stream {@code Content-Type} holds like
     * the explicit {@link VesperaReactiveProxyHandler.BodyGate}: until the
     * flush hint, past {@value VesperaReactiveProxyHandler#STREAM_CHUNK_BYTES}
     * bytes (even with a larger implicit limit) or the end of the body, which
     * writes no {@code Content-Length}.
     */
    @Test
    void spillingGateWithAStreamContentTypeHoldsLikeTheBodyGate() throws IOException {
        int chunk = VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;
        MockServerHttpResponse response = new MockServerHttpResponse();
        ReactiveProxyResponse out = new ReactiveProxyResponse(response, null, null, null);
        java.io.ByteArrayOutputStream sink = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.SpillingGate gate =
                new VesperaReactiveProxyHandler.SpillingGate(sink, out, "GET", 4 * chunk);
        gate.onHeader(out.applyWireHeader(RUST_HEADER, 4, RUST_HEADER.length - 4, true), "GET");
        gate.write("data: 1\n\n".getBytes(), 0, 9);
        assertTrue(gate.holding(), "held until the flush hint");
        assertEquals(0, sink.size());
        gate.flush();
        assertFalse(gate.holding());
        assertEquals("data: 1\n\n", sink.toString());

        java.io.ByteArrayOutputStream big = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.SpillingGate limited =
                new VesperaReactiveProxyHandler.SpillingGate(big, out, "GET", 4 * chunk);
        limited.onHeader(out.applyWireHeader(RUST_HEADER, 4, RUST_HEADER.length - 4, true), "GET");
        limited.write(new byte[chunk], 0, chunk);
        assertEquals(0, big.size());
        limited.write('x');
        assertEquals(chunk + 1, big.size(), "released past the STREAM_CHUNK_BYTES threshold");

        MockServerHttpResponse endedResponse = new MockServerHttpResponse();
        ReactiveProxyResponse endedOut = new ReactiveProxyResponse(endedResponse, null, null, null);
        java.io.ByteArrayOutputStream ended = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.SpillingGate finished =
                new VesperaReactiveProxyHandler.SpillingGate(ended, endedOut, "GET", 4 * chunk);
        finished.onHeader(endedOut.applyWireHeader(RUST_HEADER, 4, RUST_HEADER.length - 4, true), "GET");
        finished.write('z');
        finished.finish();
        assertEquals("z", ended.toString(), "released at the end of the body");
        assertNull(endedResponse.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH),
                "a stream never gets a Content-Length");
    }

    @Test
    void bodyGateHoldsUntilTheFlushHintTheChunkLimitOrTheEnd() throws IOException {
        java.io.ByteArrayOutputStream sink = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.BodyGate gate = new VesperaReactiveProxyHandler.BodyGate(sink);
        gate.write('a');
        assertEquals(0, sink.size(), "held until the flush hint");
        gate.flush();
        assertEquals("a", sink.toString());
        assertFalse(gate.pending());
        gate.write('b');
        assertEquals("ab", sink.toString(), "pass-through once released");

        java.io.ByteArrayOutputStream big = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.BodyGate limited = new VesperaReactiveProxyHandler.BodyGate(big);
        limited.write(new byte[VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES], 0,
                VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES);
        assertEquals(0, big.size());
        limited.write('x');
        assertEquals(VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES + 1, big.size(), "released past the limit");

        java.io.ByteArrayOutputStream ended = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.BodyGate finished = new VesperaReactiveProxyHandler.BodyGate(ended);
        finished.write(new byte[] {'z'}, 0, 1);
        finished.write(new byte[0], 0, 0);
        finished.finish();
        assertEquals("z", ended.toString(), "released at the end of the body");

        java.io.ByteArrayOutputStream none = new java.io.ByteArrayOutputStream();
        VesperaReactiveProxyHandler.BodyGate noBody = new VesperaReactiveProxyHandler.BodyGate(none);
        noBody.permit(false);
        noBody.write('n');
        noBody.finish();
        assertEquals(0, none.size(), "a no-body status drops the bytes");
    }

    @Test
    void plainIOExceptionWithThePanicMessageCountsAsAPanic() throws Exception {
        // Fallback when the cdylib could not resolve the typed exception class.
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of();
        transport.streamFailure = new IOException(VesperaStreamAbortedException.PANIC_MESSAGE);

        Result result = stream();

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.RUST_PANIC, result.body());
        assertTrue(awaitEvent().panicked());
    }

    @Test
    void committedPanicAbortsTheConnectionAndIsReportedAsAPanic() throws Exception {
        transport.streamChunks = List.of("data: 1\n\n");
        transport.streamFailure = new VesperaStreamAbortedException(VesperaStreamAbortedException.PANIC_MESSAGE);
        // The panic waits until the client has the head and the first event: the abort is then
        // deterministic, not a race between the failure and the flushed chunk.
        CountDownLatch firstEventRead = new CountDownLatch(1);
        transport.streamBeforeFailure = firstEventRead;
        server = HttpServer.create().host("127.0.0.1").port(0)
                .handle(new ReactorHttpHandlerAdapter(WebHttpHandlerBuilder.applicationContext(context()).build()))
                .bindNow();
        try (Socket socket = new Socket(InetAddress.getLoopbackAddress(), server.port())) {
            socket.setSoTimeout(5000);
            socket.getOutputStream().write(("GET /events HTTP/1.1\r\nHost: localhost\r\n"
                    + "Accept: text/event-stream\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
            InputStream in = socket.getInputStream();
            String head = readHead(in);
            assertTrue(head.startsWith("HTTP/1.1 200 "), head);
            assertEquals("9", readLine(in), "the first event is one 9-byte chunk");
            assertEquals("data: 1\n\n", new String(in.readNBytes(9), StandardCharsets.US_ASCII));
            assertEquals("", readLine(in), "the chunk ends with its CRLF");
            firstEventRead.countDown();
            // Cut short: no terminating chunk and no clean proxy 500 after the delivered head.
            String rest;
            try {
                rest = new String(in.readAllBytes(), StandardCharsets.US_ASCII);
            } catch (SocketException reset) {
                rest = "";
            }
            assertFalse(rest.contains("0\r\n\r\n"), rest);
            assertFalse(rest.contains("HTTP/1.1"), rest);
        } finally {
            // Releases the streaming worker that parks until the first event is read, also when an
            // assertion above failed first (close() does not interrupt it).
            firstEventRead.countDown();
        }

        DispatchEvent event = awaitEvent();
        assertEquals(200, event.status());
        assertTrue(event.panicked());
    }

    /** The response head up to and including its blank line. */
    private static String readHead(InputStream in) throws IOException {
        StringBuilder head = new StringBuilder();
        while (!head.toString().endsWith("\r\n\r\n")) {
            int b = in.read();
            if (b < 0) {
                throw new EOFException("connection closed inside the response head: " + head);
            }
            head.append((char) b);
        }
        return head.toString();
    }

    /** One chunked-framing line, without its CRLF. */
    private static String readLine(InputStream in) throws IOException {
        StringBuilder line = new StringBuilder();
        for (int b = in.read(); b != '\n'; b = in.read()) {
            if (b < 0) {
                throw new EOFException("connection closed inside a chunk line: " + line);
            }
            if (b != '\r') {
                line.append((char) b);
            }
        }
        return line.toString();
    }

    @Test
    void aNullHeaderValueSurvivesTheSnapshotAndTheDiscardOfAStreamedRustHeader() {
        MockServerHttpResponse response = new MockServerHttpResponse();
        response.getHeaders().add("X-Null", null);
        ReactiveProxyResponse out = new ReactiveProxyResponse(response, null, null, CorsHandling.RUST);

        // The snapshot copies every header: a null value must not throw.
        out.applyWireHeader(RUST_HEADER, 4, RUST_HEADER.length - 4, true);
        assertTrue(out.headerApplied());

        out.discardRustOutput();
        assertFalse(out.headerApplied());
        boolean[] restored = {false};
        response.getHeaders().forEach((name, values) -> {
            if ("X-Null".equals(name)) {
                restored[0] = values.size() == 1 && values.get(0) == null;
            }
        });
        assertTrue(restored[0], "the null-valued header is restored");
    }

    @Test
    void discardWithoutASnapshotDropsTheRustHeadersByName() {
        MockServerHttpResponse response = new MockServerHttpResponse();
        response.getHeaders().set("X-Frame-Options", "DENY");
        ReactiveProxyResponse out = new ReactiveProxyResponse(response, "X-Request-Id", "rid-1", CorsHandling.RUST);
        out.applyDefaultRequestId();
        out.applyWireHeader(RUST_HEADER, 4, RUST_HEADER.length - 4);
        assertEquals("rust-rid", response.getHeaders().getFirst("X-Request-Id"));
        assertTrue(out.headerApplied());

        out.discardRustOutput();

        assertFalse(out.headerApplied());
        assertNull(response.getHeaders().getFirst(HttpHeaders.SET_COOKIE));
        assertNull(response.getHeaders().getFirst("X-Upstream"));
        assertEquals("DENY", response.getHeaders().getFirst("X-Frame-Options"));
        assertEquals("rid-1", response.getHeaders().getFirst("X-Request-Id"));
    }
}
