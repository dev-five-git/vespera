package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveStreamFixture.header;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import io.netty.util.concurrent.SingleThreadEventExecutor;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.security.Principal;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executor;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.BiFunction;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.http.HttpStatus;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Hooks;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * Which thread ends an exchange on a real reactor-netty server: the event loop
 * of its connection, whichever thread Rust answers on. reactor-netty 1.2 may
 * stop reading a connection whose response another thread completed.
 */
class ReactiveNettyThreadTest {

    /** Answers from a thread of its own, some time after it was asked. */
    private static final class ForeignTransport implements VesperaReactiveProxyHandler.Transport {
        byte[] answer = ReactiveTestSupport.responseWire(200, "{\"content-type\":\"text/plain\"}", "buffered");
        ReactiveStreamFixture.Script stream = (header, body) -> {
            throw new AssertionError("nothing is streamed");
        };
        /** What Rust waits for before it answers. */
        Runnable before = ReactiveNettyThreadTest::pause;

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            CompletableFuture<byte[]> completion = new CompletableFuture<>();
            byte[] completed = answer;
            new Thread(() -> {
                before.run();
                if (completed != null) {
                    completion.complete(completed);
                } else {
                    completion.completeExceptionally(new IllegalStateException("Rust is gone"));
                }
            }, "tokio-worker").start();
            return completion;
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body)
                throws IOException {
            before.run();
            stream.run(header, body);
        }
    }

    /** Long enough for the request thread to have left the proxy. */
    private static void pause() {
        try {
            TimeUnit.MILLISECONDS.sleep(20);
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
        }
    }

    private final ForeignTransport rust = new ForeignTransport();
    /** What ended each exchange: how, and on which thread. */
    private final BlockingQueue<String> ends = new LinkedBlockingQueue<>();
    /** The principal of every request. */
    private Mono<Principal> principal;
    /** The last request the server got. */
    private volatile ServerHttpRequest received;
    /** What a filter makes of the rest of the chain. */
    private BiFunction<ServerWebExchange, Mono<Void>, Mono<Void>> filtered = (exchange, chained) -> chained;
    /** Whether the event loop polls the handler first, which waits for the thread that answers. */
    private boolean pollFirst;

    /** Outside the proxy: sees the signal the server gets, on the thread it gets it on. */
    private final WebFilter watching = (exchange, chain) -> {
        Executor loop = ReactorNettyRequest.eventLoop(exchange.getRequest());
        assertNotNull(loop);
        assertTrue(ReactorNettyRequest.isCurrentThread(loop), "a request arrives on it");
        received = exchange.getRequest();
        Mono<Void> chained = chain.filter(principal == null ? exchange : exchange.mutate().principal(principal).build())
                .doFinally(signal -> ends.add(signal + " " + (ReactorNettyRequest.isCurrentThread(loop)
                        ? "on the event loop" : "on " + Thread.currentThread().getName())));
        return filtered.apply(exchange, chained);
    };

    private ReactiveNettyFixture server(VesperaStreamingExecutor streaming) {
        return new ReactiveNettyFixture(new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 8 << 20, null, List.of(),
                CorsHandling.RUST, rust, Schedulers.parallel(), streaming, pollFirst),
                ctx -> ctx.registerBean("watching", WebFilter.class, () -> watching));
    }

    /**
     * Three requests on one connection, each answered like the first. More than one streaming
     * thread: the client has the answer, and asks again, before the thread that gave it is free.
     */
    private Response exchange(String request) throws Exception {
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(4, 4);
                ReactiveNettyFixture server = server(streaming); Connection client = server.connect()) {
            Response first = client.exchange(request);
            assertEquals("onComplete on the event loop", ends.poll(10, TimeUnit.SECONDS));
            for (int again = 0; again < 2; again++) {
                Response next = client.exchange(request);
                assertEquals(first.statusLine() + first.body(), next.statusLine() + next.body());
                assertEquals("onComplete on the event loop", ends.poll(10, TimeUnit.SECONDS));
            }
            return first;
        }
    }

    private static String get(String accept) {
        return "GET /x HTTP/1.1\r\nHost: x\r\nAccept: " + accept + "\r\n\r\n";
    }

    private static final String POST = "POST /x HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nhi";

    @AfterEach
    void noPropagation() {
        Hooks.disableAutomaticContextPropagation();
    }

    /** {@code propagated}: with Reactor's automatic context propagation, whose operators carry the answer. */
    @ParameterizedTest
    @CsvSource({"false,false", "true,false", "false,true", "true,true"})
    void aBufferedAnswerOfAnotherThread(boolean propagated, boolean polled) throws Exception {
        if (propagated) {
            Hooks.enableAutomaticContextPropagation();
        }
        pollFirst = polled;
        Response answered = exchange(POST);
        assertEquals("200 buffered", answered.status() + " " + answered.body());
        rust.answer = null;
        assertEquals(500, exchange(POST).status());
    }

    /** The principal arrives on a thread of its own, and Rust answers at once on that thread. */
    @Test
    void anAnswerGivenAtOnceToARequestOfAnotherThread() throws Exception {
        principal = Mono.<Principal>fromSupplier(() -> () -> "ada").subscribeOn(Schedulers.boundedElastic());
        assertEquals("buffered", exchange(POST).body());
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void aStreamedBodyThatEndsWhileItIsHeld(boolean propagated) throws Exception {
        if (propagated) {
            Hooks.enableAutomaticContextPropagation();
        }
        rust.stream = (header, body) -> {
            header.accept(header(200, "{\"content-type\":\"text/plain\"}"));
            body.write("held".getBytes(StandardCharsets.US_ASCII));
        };
        Response whole = exchange(get("*/*"));
        assertEquals("4 held", whole.field("content-length") + " " + whole.body());
        rust.stream = (header, body) -> header.accept(header(204, "{}"));
        assertEquals(204, exchange(get("*/*")).status());
    }

    @Test
    void aStream() throws Exception {
        rust.stream = (header, body) -> {
            header.accept(header(200, "{\"content-type\":\"text/event-stream\"}"));
            for (int event = 0; event < 3; event++) {
                body.write(("data: " + event + "\n\n").getBytes(StandardCharsets.US_ASCII));
                body.flush();
            }
            pause();
        };
        assertEquals("data: 0\n\ndata: 1\n\ndata: 2\n\n", exchange(get("text/event-stream")).body());
        rust.stream = (header, body) -> header.accept(header(200, "{\"content-type\":\"text/event-stream\"}"));
        assertEquals("", exchange(get("text/event-stream")).body());
    }

    /** A dispatch that fails is a proxy error while nothing was sent, afterwards an aborted connection. */
    @Test
    void aStreamThatFails() throws Exception {
        rust.stream = (header, body) -> {
            throw new IOException("no answer");
        };
        assertEquals(500, exchange(get("text/event-stream")).status());

        rust.stream = (header, body) -> {
            header.accept(header(200, "{\"content-type\":\"text/event-stream\"}"));
            body.write('x');
            body.flush();
            throw new IOException("half an answer");
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = server(streaming); Connection client = server.connect()) {
            assertThrows(IOException.class, () -> client.exchange(get("text/event-stream")));
            assertEquals("onError on the event loop", ends.poll(10, TimeUnit.SECONDS));
        }
    }

    /**
     * The client leaves, and a filter that caches the chain does not pass that on: Rust answers a
     * connection which has no event loop any more. The exchange has to end all the same, and the
     * fixture finds a buffer nobody released.
     */
    @ParameterizedTest
    @ValueSource(strings = {"POST", "POST polled", "text/event-stream", "*/*"})
    void anAnswerForAClientThatLeft(String how) throws Exception {
        pollFirst = how.endsWith("polled");
        filtered = (exchange, chained) -> chained.cache();
        CountDownLatch asked = new CountDownLatch(1);
        rust.before = () -> {
            asked.countDown();
            while (!ReactorNettyRequest.connectionClosed(received)) {
                pause();
            }
        };
        rust.stream = (header, body) -> {
            header.accept(header(200, "{\"content-type\":\"text/plain\"}"));
            body.write("late".getBytes(StandardCharsets.US_ASCII));
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = server(streaming)) {
            try (Connection client = server.connect()) {
                client.send(how.startsWith("POST") ? POST : get(how));
                assertTrue(asked.await(10, TimeUnit.SECONDS));
            }
            assertNotNull(ends.poll(10, TimeUnit.SECONDS), "the exchange never ended");
        }
    }

    /**
     * A filter gives up on the proxy while the answer of Rust is on its way to the event loop, and
     * answers itself a moment later (an error page, a lookup). The response is the filter's.
     */
    @ParameterizedTest
    @ValueSource(strings = {"POST", "POST polled", "text/event-stream", "*/*"})
    void anAnswerThatComesTooLateForAFilter(String how) throws Exception {
        pollFirst = how.endsWith("polled");
        CompletableFuture<String> patience = new CompletableFuture<>();
        CompletableFuture<Void> page = new CompletableFuture<>();
        filtered = (exchange, chained) -> chained.timeout(Mono.fromFuture(patience),
                Mono.fromFuture(page).then(Mono.defer(() -> {
                    ServerHttpResponse response = exchange.getResponse();
                    response.setStatusCode(HttpStatus.GATEWAY_TIMEOUT);
                    return response.writeWith(Mono.just(
                            response.bufferFactory().wrap("too late".getBytes(StandardCharsets.US_ASCII))));
                })));
        CountDownLatch asked = new CountDownLatch(1);
        CountDownLatch answers = new CountDownLatch(1);
        rust.before = () -> {
            asked.countDown();
            await(answers);
        };
        rust.stream = (header, body) -> {
            header.accept(header(200, "{\"content-type\":\"text/plain\"}"));
            body.write("late".getBytes(StandardCharsets.US_ASCII));
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = server(streaming); Connection client = server.connect()) {
            client.send(how.startsWith("POST") ? POST : get(how));
            await(asked);
            SingleThreadEventExecutor loop = (SingleThreadEventExecutor) ReactorNettyRequest.eventLoop(received);
            CountDownLatch blocked = new CountDownLatch(1);
            CountDownLatch busy = new CountDownLatch(1);
            loop.execute(() -> {
                blocked.countDown();
                await(busy);
            });
            await(blocked);
            answers.countDown();
            while (loop.pendingTasks() == 0) {
                pause();
            }
            patience.complete("is over");
            busy.countDown();
            loop.submit(() -> { }).get(10, TimeUnit.SECONDS);
            page.complete(null);
            Response answered = client.read(false);
            assertEquals("504 too late", answered.status() + " " + answered.body());
        }
    }

    private static void await(CountDownLatch latch) {
        try {
            assertTrue(latch.await(10, TimeUnit.SECONDS));
        } catch (InterruptedException interrupted) {
            throw new AssertionError(interrupted);
        }
    }

    @Test
    void requestsOfNoNettyServerHaveNoEventLoop() {
        assertNull(ReactorNettyRequest.eventLoop(MockServerHttpRequest.get("/x").build()));
    }
}
