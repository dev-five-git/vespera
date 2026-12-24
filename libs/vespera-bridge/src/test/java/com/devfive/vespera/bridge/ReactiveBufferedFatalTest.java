package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.classic.spi.ThrowableProxy;
import ch.qos.logback.core.read.ListAppender;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.reactivestreams.Publisher;
import org.slf4j.LoggerFactory;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.server.reactive.ServerHttpResponseDecorator;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Hooks;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * A JVM-level {@link Error} around the native call (no memory for the wire request of a
 * large upload, a {@code LinkageError} in an application's resolver, ...). Reactor rethrows
 * such an Error instead of signalling it, so nothing ended the exchange: the connection was
 * dropped without an answer or an event, and one raised after the native call completed left
 * the client waiting for good. It must end like the same Error in a streamed response
 * ({@link ReactiveStreamFatalTest}): the proxy {@code 500}, one event, one WARN line with
 * the Error, and a connection that serves the next request.
 */
class ReactiveBufferedFatalTest {

    private static final byte[] OK = responseWire(200, "{\"content-type\":\"text/plain\"}", "ok");
    private static final String GET = "GET /users HTTP/1.1\r\nHost: x\r\nAccept: application/json\r\n\r\n";
    private static final String POST = "POST /users HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\nbody";

    /** Fails the next dispatch with {@link #failure}, else answers {@link #answer}. */
    private static final class FailingTransport implements VesperaReactiveProxyHandler.Transport {
        final AtomicReference<Error> failure = new AtomicReference<>();
        volatile CompletableFuture<byte[]> answer = CompletableFuture.completedFuture(OK);

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            Error fatal = failure.getAndSet(null);
            if (fatal != null) {
                throw fatal;
            }
            return answer;
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body)
                throws IOException {
            byte[] wire = answer.join();
            int from = 4 + ByteBuffer.wrap(wire).getInt();
            header.accept(Arrays.copyOf(wire, from));
            body.write(wire, from, wire.length - from);
        }
    }

    private final FailingTransport transport = new FailingTransport();
    private final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
    private final ListAppender<ILoggingEvent> logged = new ListAppender<>();
    private final ch.qos.logback.classic.Logger logger =
            (ch.qos.logback.classic.Logger) LoggerFactory.getLogger(VesperaReactiveProxyHandler.class);
    private final VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 1);

    @BeforeEach
    void captureTheLog() {
        logged.start();
        logger.addAppender(logged);
    }

    @AfterEach
    void close() {
        Hooks.disableAutomaticContextPropagation();
        logger.detachAppender(logged);
        streaming.close();
    }

    private VesperaReactiveProxyHandler handler(ReactiveAppNameResolver apps, ReactivePrincipalResolver principals) {
        return new VesperaReactiveProxyHandler(apps, principals, 1 << 20, 1 << 20, "X-Request-Id",
                List.of(events::add), CorsHandling.RUST, transport, Schedulers.parallel(), streaming);
    }

    /** The request is answered with the proxy 500 and reported once, and its connection still works. */
    private void assertProxy500(Connection connection, Response response, Error fatal) throws Exception {
        assertEquals(500, response.status());
        assertEquals(ProxyErrors.GENERIC_FAILURE, response.body(), "never the Error's message");
        assertEquals(ProxyErrors.CONTENT_TYPE, response.field("content-type"));
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (events.isEmpty() && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(5);
        }
        assertEquals(1, events.size(), "reported once: " + events);
        assertEquals(500, events.get(0).status());
        List<ILoggingEvent> warnings = logged.list.stream().filter(e -> e.getLevel() == Level.WARN).toList();
        assertEquals(1, warnings.size(), warnings.toString());
        assertSame(fatal, ((ThrowableProxy) warnings.get(0).getThrowableProxy()).getThrowable());

        events.clear();
        logged.list.clear();
        Response next = connection.exchange(GET);
        assertEquals(200, next.status(), "the connection serves the next request");
        assertEquals("ok", next.body());
        while (events.isEmpty() && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(5);
        }
        events.clear();
    }

    @Test
    void anErrorFromTheDispatchIsAnswered() throws Exception {
        ReactivePrincipalResolver alice = exchange -> Mono.just(VesperaPrincipal.of("alice"));
        for (ReactivePrincipalResolver principals : new ReactivePrincipalResolver[] {null, alice}) {
            try (ReactiveNettyFixture server = new ReactiveNettyFixture(
                    handler(new ReactiveHeaderAppNameResolver("X-Vespera-App"), principals), ctx -> { });
                    Connection connection = server.connect()) {
                for (String request : List.of(GET, POST)) {
                    OutOfMemoryError fatal = new OutOfMemoryError("injected: no memory for the wire request");
                    transport.failure.set(fatal);
                    assertProxy500(connection, connection.exchange(request), fatal);
                }
            }
        }
    }

    @Test
    void anErrorInAResolverIsAnswered() throws Exception {
        AtomicReference<Error> inAppResolver = new AtomicReference<>();
        AtomicReference<Error> inPrincipalResolver = new AtomicReference<>();
        ReactiveAppNameResolver apps = exchange -> {
            Error fatal = inAppResolver.getAndSet(null);
            if (fatal != null) {
                throw fatal;
            }
            return null;
        };
        ReactivePrincipalResolver principals = exchange -> {
            Error fatal = inPrincipalResolver.getAndSet(null);
            if (fatal != null) {
                throw fatal;
            }
            return Mono.empty();
        };
        try (ReactiveNettyFixture server = new ReactiveNettyFixture(handler(apps, principals), ctx -> { });
                Connection connection = server.connect()) {
            for (String request : List.of(GET, POST)) {
                NoClassDefFoundError missing = new NoClassDefFoundError("com/example/Tenants");
                inAppResolver.set(missing);
                assertProxy500(connection, connection.exchange(request), missing);
                StackOverflowError deep = new StackOverflowError("injected");
                inPrincipalResolver.set(deep);
                assertProxy500(connection, connection.exchange(request), deep);
            }
        }
    }

    /**
     * Rust answers on another thread and the response write then dies: the client is not left waiting.
     * With Reactor's automatic context propagation it dies inside an operator, which drops the Error.
     */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void anErrorWritingAPendingResponseIsAnswered(boolean propagated) throws Exception {
        if (propagated) {
            Hooks.enableAutomaticContextPropagation();
        }
        AtomicReference<Error> inWrite = new AtomicReference<>();
        WebFilter failing = (exchange, chain) -> chain.filter(exchange.mutate()
                .response(new ServerHttpResponseDecorator(exchange.getResponse()) {
                    @Override
                    public Mono<Void> writeWith(Publisher<? extends DataBuffer> body) {
                        Error fatal = inWrite.getAndSet(null);
                        if (fatal != null) {
                            throw fatal;
                        }
                        return super.writeWith(body);
                    }
                }).build());
        try (ReactiveNettyFixture server = new ReactiveNettyFixture(
                handler(new ReactiveHeaderAppNameResolver("X-Vespera-App"), null),
                ctx -> ctx.registerBean("failing", WebFilter.class, () -> failing));
                Connection connection = server.connect()) {
            for (String request : List.of(GET, POST, GET.replace("application/json", "*/*"))) {
                CompletableFuture<byte[]> pending = new CompletableFuture<>();
                transport.answer = pending;
                OutOfMemoryError fatal = new OutOfMemoryError("injected: no memory for the response");
                inWrite.set(fatal);
                connection.send(request);
                TimeUnit.MILLISECONDS.sleep(100);
                pending.completeAsync(() -> responseWire(200, "{\"set-cookie\":\"session=rust\"}", "late"));
                Response response = connection.read(false);
                assertNull(response.field("set-cookie"), "Rust's headers are dropped");
                transport.answer = CompletableFuture.completedFuture(OK);
                assertProxy500(connection, response, fatal);
            }
        }
    }
}
