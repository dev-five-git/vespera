package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.call;
import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import com.devfive.vespera.bridge.ReactiveTestSupport.Result;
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
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.slf4j.LoggerFactory;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Configuration;
import org.springframework.core.io.buffer.DataBufferFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ReactorHttpHandlerAdapter;
import org.springframework.http.server.reactive.ServerHttpResponseDecorator;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.test.web.reactive.server.WebTestClient;
import org.springframework.web.reactive.config.EnableWebFlux;
import org.springframework.web.server.adapter.WebHttpHandlerBuilder;
import reactor.netty.DisposableServer;
import reactor.netty.http.server.HttpServer;

/**
 * A {@link Error} inside a streamed response (Netty's
 * {@code OutOfDirectMemoryError} from a body write, a {@code LinkageError}
 * from the native call, ...). Spring's {@code outputStreamPublisher} only
 * catches {@code Exception}, so without the proxy's own handling the
 * subscriber is never terminated: the exchange hangs and no observer runs.
 * The stream must end like any other failure (proxy {@code 500} while
 * uncommitted, an aborted connection afterwards), the observers must run, and
 * the streaming thread must still see the Error.
 */
class ReactiveStreamFatalTest {

    @Configuration(proxyBeanMethods = false)
    @EnableWebFlux
    static class WebFluxConfig {}

    private static final byte[] RUST_HEADER = responseWire(200,
            "{\"content-type\":\"text/event-stream\",\"set-cookie\":\"session=rust\"}", "");

    private final FakeTransport transport = new FakeTransport();
    private final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
    private final List<AnnotationConfigApplicationContext> contexts = new ArrayList<>();
    /** What the streaming threads' uncaught-exception handler received. */
    private final List<Throwable> uncaught = new CopyOnWriteArrayList<>();
    private DisposableServer server;
    private final VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(
            2, 4, TimeUnit.SECONDS.toNanos(30), task -> {
                Thread thread = new Thread(task);
                thread.setUncaughtExceptionHandler((ignored, failure) -> uncaught.add(failure));
                return thread;
            });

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
        ctx.refresh();
        contexts.add(ctx);
        return ctx;
    }

    private DispatchEvent awaitEvent() throws InterruptedException {
        long deadline = System.nanoTime() + Duration.ofSeconds(5).toNanos();
        while (events.isEmpty() && System.nanoTime() < deadline) {
            Thread.sleep(5);
        }
        assertFalse(events.isEmpty(), "no DispatchEvent: the exchange never ended");
        return events.get(events.size() - 1);
    }

    private void awaitUncaught(Error expected) throws InterruptedException {
        long deadline = System.nanoTime() + Duration.ofSeconds(5).toNanos();
        while (uncaught.isEmpty() && System.nanoTime() < deadline) {
            Thread.sleep(5);
        }
        assertEquals(1, uncaught.size(), "the streaming thread still sees the Error, once");
        assertSame(expected, uncaught.get(0));
    }

    @Test
    void anErrorBeforeTheFirstBodyByteAnswersTheProxy500AndRunsTheObservers() throws Exception {
        OutOfMemoryError fatal = new OutOfMemoryError("injected: no direct memory");
        transport.streamHeader = RUST_HEADER;
        transport.streamChunks = List.of();
        transport.streamFailure = fatal;
        WebTestClient client = WebTestClient.bindToApplicationContext(context()).build();

        Result result = call(client.get().uri("/events").header(HttpHeaders.ACCEPT, "text/event-stream"));

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.CONTENT_TYPE, result.header(HttpHeaders.CONTENT_TYPE));
        assertEquals(ProxyErrors.GENERIC_FAILURE, result.body(), "never the Error's message");
        assertNull(result.header(HttpHeaders.SET_COOKIE), "Rust's headers are dropped");
        DispatchEvent event = awaitEvent();
        assertEquals(500, event.status());
        assertFalse(event.panicked());
        assertEquals(DispatchMode.STREAMING, event.mode());
        awaitUncaught(fatal);
        assertEquals(0, streaming.inUse(), "the slot is free");

        // The thread survived and the pool still streams.
        transport.streamFailure = null;
        transport.streamChunks = List.of("data: a\n\n");
        Result next = call(client.get().uri("/events").header(HttpHeaders.ACCEPT, "text/event-stream"));
        assertEquals(200, next.status());
        assertEquals("data: a\n\n", next.body());
    }

    @Test
    void anErrorInAnImplicitlyStreamedGetAnswersTheProxy500() throws Exception {
        StackOverflowError fatal = new StackOverflowError("injected");
        transport.streamImplicitRequests = true;
        transport.streamHeader = responseWire(200, "{\"content-type\":\"application/json\"}", "");
        transport.streamChunks = List.of("{\"half\":");
        transport.streamFlush = false;
        transport.streamFailure = fatal;

        Result result = call(WebTestClient.bindToApplicationContext(context()).build().get().uri("/plain"));

        assertEquals(500, result.status());
        assertEquals(ProxyErrors.GENERIC_FAILURE, result.body(), "the held half body is never sent");
        assertEquals(500, awaitEvent().status());
        awaitUncaught(fatal);
    }

    @Test
    void anErrorAfterTheBodyStartedAbortsTheConnectionAndRunsTheObservers() throws Exception {
        OutOfMemoryError fatal = new OutOfMemoryError("injected: no direct memory");
        transport.streamChunks = List.of("data: 1\n\n");
        transport.streamFailure = fatal;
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
            StringBuilder head = new StringBuilder();
            while (head.indexOf("data: 1\n\n\r\n") < 0) {
                int b = in.read();
                assertTrue(b >= 0, "connection closed before the first event: " + head);
                head.append((char) b);
            }
            assertTrue(head.toString().startsWith("HTTP/1.1 200 "), head.toString());
            firstEventRead.countDown();
            // Cut short (a SocketTimeoutException here is the hang this test guards against):
            // no terminating chunk, no clean proxy 500 after the delivered head.
            String rest;
            try {
                rest = new String(in.readAllBytes(), StandardCharsets.US_ASCII);
            } catch (SocketException reset) {
                rest = "";
            }
            assertFalse(rest.contains("0\r\n\r\n"), rest);
            assertFalse(rest.contains("HTTP/1.1"), rest);
        } finally {
            firstEventRead.countDown();
        }

        DispatchEvent event = awaitEvent();
        assertEquals(200, event.status(), "the committed status");
        assertFalse(event.panicked());
        awaitUncaught(fatal);
        assertEquals(0, streaming.inUse());
    }

    @Test
    void aFailureWhoseErrorBodyCannotBeBuiltIsStillReported() {
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                null, List.of(events::add), null, streaming);
        OutOfMemoryError noMemory = new OutOfMemoryError("injected: no memory for the error body");
        ReactiveProxyResponse out = new ReactiveProxyResponse(
                new ServerHttpResponseDecorator(new MockServerHttpResponse()) {
                    @Override
                    public DataBufferFactory bufferFactory() {
                        throw noMemory;
                    }
                }, null, null, null);
        ProxyExchange px = new ProxyExchange(
                LoggerFactory.getLogger(ReactiveStreamFatalTest.class), List.of(events::add), "GET", null);
        px.path = "/events";
        StackOverflowError fatal = new StackOverflowError("injected");

        Error propagated = assertThrows(Error.class,
                () -> handler.fail(out, px, new VesperaReactiveProxyHandler.StreamFatal(fatal)).block());

        assertSame(fatal, propagated, "the Error that ended the stream, unwrapped");
        assertTrue(px.isCompleted());
        assertEquals(1, events.size());
        assertEquals(500, events.get(0).status());
    }

    @Test
    void theHandlerAlreadyRanWarnCoversAResponseOverTheJavaSideCap() {
        ch.qos.logback.classic.Logger logger = (ch.qos.logback.classic.Logger)
                LoggerFactory.getLogger(VesperaReactiveProxyHandler.class);
        ch.qos.logback.core.read.ListAppender<ch.qos.logback.classic.spi.ILoggingEvent> logged =
                new ch.qos.logback.core.read.ListAppender<>();
        logged.start();
        logger.addAppender(logged);
        try {
            VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                    new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1024,
                    null, List.of(events::add), null, streaming);
            AnnotationConfigApplicationContext ctx = new AnnotationConfigApplicationContext();
            ctx.register(WebFluxConfig.class);
            ctx.registerBean(VesperaReactiveHandlerMapping.class,
                    () -> new VesperaReactiveHandlerMapping(handler, ProxyPathPatterns.defaults()));
            ctx.refresh();
            contexts.add(ctx);
            WebTestClient client = WebTestClient.bindToApplicationContext(ctx).build();
            // Rust answered 200 with a body over the Java-side cap: the handler ran, the answer is lost.
            transport.response = responseWire(200, "{}", "r".repeat(1025));

            Result post = call(client.post().uri("/orders").bodyValue("{}"));
            Result get = call(client.get().uri("/orders").header(HttpHeaders.ACCEPT, "application/json"));

            assertEquals(500, post.status());
            assertTrue(post.body().contains("max-buffered-response-bytes=1024"), post.body());
            assertEquals(500, get.status());
            List<String> warnings = logged.list.stream()
                    .filter(e -> e.getLevel() == ch.qos.logback.classic.Level.WARN)
                    .map(ch.qos.logback.classic.spi.ILoggingEvent::getFormattedMessage)
                    .toList();
            assertEquals(2, warnings.size(), warnings.toString());
            assertTrue(warnings.get(0).startsWith(
                    "vespera handler already ran (response lost; do not retry blindly) on POST /orders "),
                    warnings.get(0));
            // A safe method may be retried: the plain wording.
            assertTrue(warnings.get(1).startsWith("vespera server error on GET /orders "), warnings.get(1));
        } finally {
            logger.detachAppender(logged);
        }
    }
}
