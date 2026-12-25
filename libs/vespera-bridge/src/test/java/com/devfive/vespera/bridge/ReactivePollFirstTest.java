package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.IntSummaryStatistics;
import java.util.List;
import java.util.Queue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executor;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import java.util.stream.Collectors;
import java.util.stream.IntStream;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.slf4j.MDC;
import org.springframework.http.HttpStatus;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Hooks;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;
import reactor.netty.ByteBufFlux;
import reactor.netty.http.HttpProtocol;
import reactor.netty.http.client.HttpClient;
import reactor.netty.http.server.HttpServer;
import reactor.netty.resources.ConnectionProvider;
import reactor.netty.resources.LoopResources;

/**
 * {@code vespera.bridge.reactive-poll-first} on a real reactor-netty server: which requests the event
 * loop polls itself, that a request it polled can still be cancelled or fail, and that neither many
 * requests nor slow handlers of one client hold up the others. The answers themselves are compared with
 * those of an ordinary handler in {@link ReactiveNettyOracleTest}, the threads that end an exchange in
 * {@link ReactiveNettyThreadTest}.
 */
class ReactivePollFirstTest {

    /** Rust: a handler that never waits and echoes the request, wherever it runs. */
    private static final class Rust implements VesperaReactiveProxyHandler.Transport {
        /** Every buffered dispatch in order: {@code polled} by the event loop or {@code spawned}, and its path. */
        final Queue<String> dispatches = new ConcurrentLinkedQueue<>();
        /** What the handler does before it answers; gets the path. */
        volatile Consumer<String> computes = path -> { };
        /** Whether the event loop finds the handler waiting; {@link #waiting} is what completes it. */
        volatile boolean waits;
        final LinkedBlockingQueue<CompletableFuture<byte[]>> waiting = new LinkedBlockingQueue<>();
        volatile int lastWireBytes;
        /** Streams wait for it. */
        final CountDownLatch streams = new CountDownLatch(1);
        final CountDownLatch streaming = new CountDownLatch(1);

        @Override
        public boolean isInitialized() {
            return true;
        }

        private String dispatched(String how, byte[] wire) {
            String path = ReactiveTestSupport.header(wire).path("path").asText();
            lastWireBytes = wire.length;
            dispatches.add(how + " " + path);
            return path;
        }

        private byte[] answer(String path, byte[] wire) {
            computes.accept(path);
            int body = 4 + ByteBuffer.wrap(wire).getInt();
            return responseWire(200, "{\"content-type\":\"text/plain\"}",
                    path + new String(wire, body, Math.min(16, wire.length - body), StandardCharsets.US_ASCII));
        }

        @Override
        public CompletableFuture<byte[]> dispatchOnEventLoop(byte[] wireRequest) {
            // The class of future the native transport hands out.
            CompletableFuture<byte[]> future = new AsyncDispatch.ListeningFuture(token -> true);
            byte[] answer = answer(dispatched("polled", wireRequest), wireRequest);
            if (waits) {
                waiting.add(future);
            } else {
                future.complete(answer);
            }
            return future;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            String path = dispatched("spawned", wireRequest);
            return CompletableFuture.supplyAsync(() -> answer(path, wireRequest));
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body) {
            dispatches.add("streamed");
            streaming.countDown();
            await(streams);
            header.accept(responseWire(200, "{\"content-type\":\"text/event-stream\"}", ""));
        }

        /** What the request that was just answered was. */
        String last() {
            List<String> all = List.copyOf(dispatches);
            return all.get(all.size() - 1);
        }
    }

    private final Rust rust = new Rust();
    private final Queue<DispatchEvent> events = new ConcurrentLinkedQueue<>();
    private final VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
    private final LoopResources oneLoop = LoopResources.create("one-loop", 1, true);
    private ReactivePrincipalResolver principals;
    private String requestIdHeader;
    private WebFilter filter = (exchange, chain) -> chain.filter(exchange);

    private VesperaReactiveProxyHandler handler(boolean pollFirst) {
        return new VesperaReactiveProxyHandler(new ReactiveHeaderAppNameResolver("X-Vespera-App"), principals,
                1 << 20, 1 << 20, requestIdHeader, List.of(events::add), CorsHandling.RUST, rust,
                Schedulers.parallel(), streaming, pollFirst);
    }

    private ReactiveNettyFixture server(boolean pollFirst) {
        return new ReactiveNettyFixture(handler(pollFirst),
                ctx -> ctx.registerBean("filter", WebFilter.class, () -> filter), http -> http.runOn(oneLoop));
    }

    @AfterEach
    void close() {
        Hooks.disableAutomaticContextPropagation();
        rust.streams.countDown();
        streaming.close();
        oneLoop.disposeLater(Duration.ZERO, Duration.ofSeconds(5)).block();
    }

    private static void await(CountDownLatch latch) {
        try {
            assertTrue(latch.await(20, TimeUnit.SECONDS));
        } catch (InterruptedException interrupted) {
            throw new AssertionError(interrupted);
        }
    }

    private static String get(String path, String accept) {
        return "GET " + path + " HTTP/1.1\r\nHost: x\r\nAccept: " + accept + "\r\n\r\n";
    }

    private static String get(String path) {
        return get(path, "application/json");
    }

    private static String post(String path, int size) {
        return "POST " + path + " HTTP/1.1\r\nHost: x\r\nContent-Length: " + size + "\r\n\r\n" + "b".repeat(size);
    }

    // ── What is polled ───────────────────────────────────────────────────

    /** {@code propagated}: with Reactor's automatic context propagation, whose operators carry the answer. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void theEventLoopPollsASmallBufferedRequestItself(boolean propagated) throws Exception {
        if (propagated) {
            Hooks.enableAutomaticContextPropagation();
        }
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            for (int again = 0; again < 3; again++) {
                assertEquals("/a", client.exchange(get("/a")).body());
                assertEquals("polled /a", rust.last());
                assertEquals("/bbb", client.exchange(post("/b", 2)).body());
                assertEquals("polled /b", rust.last());
                assertEquals("2", client.exchange("HEAD /c HTTP/1.1\r\nHost: x\r\n\r\n").field("content-length"));
                assertEquals("polled /c", rust.last());
                assertEquals("/d", client.exchange("DELETE /d HTTP/1.1\r\nHost: x\r\n\r\n").body());
                assertEquals("polled /d", rust.last());
            }
        }
        assertEquals(List.of("200 ASYNC"),
                events.stream().map(event -> event.status() + " " + event.mode()).distinct().toList());
        assertEquals(12, events.size());
    }

    /** Java code that a handler calls logs the id of the request; what follows on the loop does not. */
    @ParameterizedTest
    @ValueSource(ints = {0, 2})
    void aPolledHandlerRunsUnderTheIdOfItsRequest(int bodyBytes) throws Exception {
        requestIdHeader = "X-Request-Id";
        Queue<String> ids = new ConcurrentLinkedQueue<>();
        rust.computes = path -> ids.add(path + " " + MDC.get("requestId"));
        String request = bodyBytes == 0 ? get("/a") : post("/a", bodyBytes);
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            assertEquals(200, client.exchange(request.replace("Host: x", "Host: x\r\nX-Request-Id: one")).status());
            oneLoop.onServer(true).next().submit(() -> ids.add("later " + MDC.get("requestId")))
                    .get(20, TimeUnit.SECONDS);
        }
        assertEquals("polled /a", rust.last());
        assertEquals(List.of("/a one", "later null"), List.copyOf(ids));
    }

    @Test
    void nothingIsPolledWithoutTheProperty() throws Exception {
        try (ReactiveNettyFixture server = server(false); Connection client = server.connect()) {
            assertEquals("/a", client.exchange(get("/a")).body());
            assertEquals("spawned /a", rust.last());
            assertEquals("/bbb", client.exchange(post("/b", 2)).body());
            assertEquals("spawned /b", rust.last());
        }
    }

    /** A handler that parses a larger request is not one that is ready at once. */
    @Test
    void aLargeRequestGoesToAWorker() throws Exception {
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            assertEquals(200, client.exchange(post("/a", 100_000)).status());
            int largest = ReactiveProxyCall.POLLED_WIRE_BYTES - (rust.lastWireBytes - 100_000);
            assertEquals(200, client.exchange(post("/a", largest)).status());
            assertEquals(ReactiveProxyCall.POLLED_WIRE_BYTES, rust.lastWireBytes);
            assertEquals("polled /a", rust.last());
            assertEquals(200, client.exchange(post("/a", largest + 1)).status());
            assertEquals("spawned /a", rust.last());
        }
    }

    /**
     * A GET any media type answers may turn out to be a stream. It is not polled when the pool of the
     * streams is full, which makes it a buffered one: an endless stream never waits for its reader there.
     */
    @Test
    void aRequestThatMayBeAStreamGoesToAWorker() throws Exception {
        try (ReactiveNettyFixture server = server(true); Connection stream = server.connect();
                Connection client = server.connect()) {
            stream.send(get("/events", "text/event-stream"));
            await(rust.streaming);
            assertEquals("/a", client.exchange(get("/a", "*/*")).body());
            assertEquals("spawned /a", rust.last());
            rust.streams.countDown();
            assertEquals(200, stream.read(false).status());
        }
    }

    /** The last input of the request arrives on a thread that must not run the handler. */
    @Test
    void aRequestCompletedByAnotherThreadGoesToAWorker() throws Exception {
        principals = exchange -> Mono.fromSupplier(() -> VesperaPrincipal.of("ada"))
                .subscribeOn(Schedulers.boundedElastic());
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            assertEquals("/a", client.exchange(get("/a")).body());
            assertEquals("spawned /a", rust.last());
        }
    }

    /** The property is for servers with an event loop; another one goes on as before. */
    @Test
    void aServerWithoutAnEventLoopPollsNothing() {
        MockServerWebExchange exchange = MockServerWebExchange.from(
                MockServerHttpRequest.get("/a").header("Accept", "application/json"));
        handler(true).handle(exchange).block(Duration.ofSeconds(20));
        assertEquals("/a", exchange.getResponse().getBodyAsString().block());
        assertEquals("spawned /a", rust.last());
    }

    // ── Failures and cancellation ────────────────────────────────────────

    @ParameterizedTest
    @ValueSource(classes = {IllegalStateException.class, OutOfMemoryError.class, NoClassDefFoundError.class})
    void whatTheNativeCallThrowsIsAnswered(Class<? extends Throwable> thrown) throws Exception {
        Throwable failure = thrown.getConstructor(String.class).newInstance("no answer");
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            rust.computes = path -> {
                if (failure instanceof Error error) {
                    throw error;
                }
                throw (RuntimeException) failure;
            };
            assertEquals(500, client.exchange(get("/a")).status());
            rust.computes = path -> { };
            // A failure that took the loop its millisecond sends the next request to a worker. Its answer ends that.
            assertEquals("/b", client.exchange(get("/b")).body());
            assertEquals("/c", client.exchange(get("/c")).body());
            assertEquals("polled /c", rust.last());
        }
        assertEquals(List.of(500, 200, 200), events.stream().map(DispatchEvent::status).toList());
    }

    /**
     * A filter gives up while the event loop is inside the handler, or when the answer is there but not
     * written yet: the response is the filter's, the request is reported once, and a handler that waits is
     * aborted.
     */
    @ParameterizedTest
    @ValueSource(strings = {"inside the handler", "inside a handler that waits", "before the answer is written"})
    void aFilterThatGivesUp(String when) throws Exception {
        CompletableFuture<String> patience = new CompletableFuture<>();
        CompletableFuture<Executor> loop = new CompletableFuture<>();
        filter = (exchange, chain) -> {
            loop.complete(ReactorNettyRequest.eventLoop(exchange.getRequest()));
            return chain.filter(exchange).timeout(Mono.fromFuture(patience), Mono.defer(() -> {
                ServerHttpResponse response = exchange.getResponse();
                response.setStatusCode(HttpStatus.GATEWAY_TIMEOUT);
                return response.writeWith(Mono.just(
                        response.bufferFactory().wrap("too late".getBytes(StandardCharsets.US_ASCII))));
            }));
        };
        rust.waits = when.endsWith("waits");
        rust.computes = path -> {
            if (when.startsWith("inside")) {
                patience.complete("is over");
            } else {
                loop.join().execute(() -> patience.complete("is over"));
            }
        };
        try (ReactiveNettyFixture server = server(true); Connection client = server.connect()) {
            Response answered = client.exchange(get("/a"));
            assertEquals("504 too late", answered.status() + " " + answered.body());
            assertEquals("polled /a", rust.last());
        }
        assertEquals(List.of(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST),
                events.stream().map(DispatchEvent::status).toList());
        if (rust.waits) {
            assertTrue(rust.waiting.remove().isCancelled(), "the handler goes on");
        }
    }

    /** A handler that waits after its first poll is dropped when its client leaves. */
    @Test
    void aClientThatLeavesCancelsAHandlerThatWaits() throws Exception {
        rust.waits = true;
        try (ReactiveNettyFixture server = server(true)) {
            CompletableFuture<byte[]> waiting;
            try (Connection client = server.connect()) {
                client.send(get("/a"));
                waiting = rust.waiting.poll(20, TimeUnit.SECONDS);
            }
            CountDownLatch ended = new CountDownLatch(1);
            waiting.whenComplete((answer, failure) -> ended.countDown());
            await(ended);
            assertTrue(waiting.isCancelled());
        }
    }

    // ── Fairness ─────────────────────────────────────────────────────────

    /**
     * One client pipelines, again and again as many requests as the server takes, each answered by the event
     * loop itself. While they queue up another client asks once: it is the next but a few, not the last. The
     * stack does not grow with their number either, and reactor-netty 1.2 reads on to the end without
     * {@link ReactiveNettyFixture#pipelined help}, which it does not when a response is complete before the
     * request has been handed over.
     */
    @Test
    void aClientThatPipelinesHoldsUpNobody() throws Exception {
        int batches = 30;
        CountDownLatch busy = new CountDownLatch(1);
        CountDownLatch asked = new CountDownLatch(1);
        Queue<Integer> depths = new ConcurrentLinkedQueue<>();
        rust.computes = path -> {
            if (Thread.currentThread().getName().startsWith("one-loop")) {
                depths.add(Thread.currentThread().getStackTrace().length);
            }
            if (path.equals("/greedy/1510")) {
                busy.countDown();
                await(asked);
            }
        };
        try (ReactiveNettyFixture server = server(true); Connection greedy = server.connect();
                Connection modest = server.connect()) {
            assertEquals("/modest", modest.exchange(get("/modest")).body());
            CompletableFuture<Void> once = CompletableFuture.runAsync(() -> {
                await(busy);
                try {
                    modest.send(get("/modest/once"));
                    // It gets to the server's socket, which nobody reads at the moment.
                    TimeUnit.MILLISECONDS.sleep(100);
                } catch (IOException | InterruptedException failed) {
                    throw new AssertionError(failed);
                } finally {
                    asked.countDown();
                }
            });
            for (int batch = 0; batch < batches; batch++) {
                int first = batch * 100;
                greedy.send(IntStream.range(first, first + 100).mapToObj(i -> get("/greedy/" + i))
                        .collect(Collectors.joining()));
                for (int i = first; i < first + 100; i++) {
                    assertEquals("/greedy/" + i, greedy.read(false).body());
                }
            }
            assertEquals("/modest/once", modest.read(false).body());
            once.get(20, TimeUnit.SECONDS);
        }
        List<String> paths = rust.dispatches.stream().map(dispatch -> dispatch.substring(dispatch.indexOf('/')))
                .toList();
        assertEquals(batches * 100 + 2, paths.size());
        int before = paths.indexOf("/modest/once") - paths.indexOf("/greedy/1510");
        assertTrue(before <= 10, before + " queued requests of the other client went first");
        IntSummaryStatistics depth = depths.stream().mapToInt(Integer::intValue).summaryStatistics();
        assertTrue(depth.getCount() > batches * 50, depth.getCount() + " polled");
        assertTrue(depth.getMax() - depth.getMin() < 60, "the stack grows: " + depth);
    }

    /**
     * Many requests arrive at once and their handlers are slow: the event loop runs the first and leaves
     * the others to the workers, instead of holding up all its connections for the sum of them. It polls
     * again afterwards.
     */
    @Test
    void slowHandlersAreNotAllRunInOneTurnOfTheLoop() throws Exception {
        int clients = 12;
        rust.computes = path -> {
            long until = System.nanoTime() + ReactiveProxyCall.POLL_NANOS;
            while (System.nanoTime() < until) {
                Thread.onSpinWait();
            }
        };
        try (ReactiveNettyFixture server = server(true)) {
            List<Connection> connections = new ArrayList<>();
            try {
                for (int i = 0; i < clients; i++) {
                    connections.add(server.connect());
                    assertEquals("/warm", connections.get(i).exchange(get("/warm")).body());
                    assertEquals("polled /warm", rust.last(), "each in a turn of its own");
                }
                rust.dispatches.clear();
                CountDownLatch busy = new CountDownLatch(1);
                oneLoop.onServer(true).execute(() -> await(busy));
                for (Connection connection : connections) {
                    connection.send(get("/a"));
                }
                TimeUnit.MILLISECONDS.sleep(100);
                busy.countDown();
                for (Connection connection : connections) {
                    assertEquals("/a", connection.read(false).body());
                }
                assertEquals(clients, rust.dispatches.size());
                long polled = rust.dispatches.stream().filter("polled /a"::equals).count();
                assertTrue(polled >= 1 && polled <= clients / 2, polled + " of " + clients + " polled");
                assertEquals("/b", connections.get(0).exchange(get("/b")).body());
                assertEquals("polled /b", rust.last());
            } finally {
                for (Connection connection : connections) {
                    connection.close();
                }
            }
        }
    }

    /** HTTP/2: every stream gets its own answer, while another connection of the same loop is served. */
    @Test
    void manyStreamsOfOneHttp2Connection() throws Exception {
        int streams = 1_000;
        ConnectionProvider one = ConnectionProvider.create("one", 1);
        try (ReactiveNettyFixture server = new ReactiveNettyFixture(handler(true), ctx -> { },
                (HttpServer http) -> http.runOn(oneLoop).protocol(HttpProtocol.H2C, HttpProtocol.HTTP11));
                Connection other = server.connect()) {
            HttpClient client = HttpClient.create(one).protocol(HttpProtocol.H2C).host("127.0.0.1")
                    .port(server.port());
            CompletableFuture<List<String>> answers = Flux.range(0, streams)
                    .flatMap(i -> client.post().uri("/stream/" + i)
                            .send(ByteBufFlux.fromString(Mono.just("," + i)))
                            .responseSingle((response, body) -> body.asString()
                                    .map(text -> response.version() + " " + response.status().code() + " " + text)),
                            100)
                    .collectList().toFuture();
            for (int i = 0; i < 20; i++) {
                assertEquals("/other", other.exchange(get("/other")).body());
            }
            assertEquals(IntStream.range(0, streams).mapToObj(i -> "HTTP/2.0 200 /stream/" + i + "," + i).sorted()
                    .toList(), answers.get(60, TimeUnit.SECONDS).stream().sorted().toList());
        } finally {
            one.dispose();
        }
        assertEquals(streams + 20, rust.dispatches.size());
        assertTrue(rust.dispatches.stream().anyMatch(dispatch -> dispatch.startsWith("polled /stream")));
        assertEquals(streams + 20, events.stream().filter(event -> event.status() == 200).count());
    }
}
