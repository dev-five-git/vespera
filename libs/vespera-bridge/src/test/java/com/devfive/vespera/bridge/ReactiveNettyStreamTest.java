package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveStreamFixture.header;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.server.reactive.ServerHttpResponseDecorator;
import org.springframework.web.server.WebFilter;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;

/** Streamed responses on a real reactor-netty server: when the client gets what. */
class ReactiveNettyStreamTest {

    private static final byte[] EVENTS = header(200, "{\"content-type\":\"text/event-stream\",\"x-stream\":\"7\"}");

    private static void await(CountDownLatch latch) throws IOException {
        try {
            assertTrue(latch.await(30, TimeUnit.SECONDS));
        } catch (InterruptedException interrupted) {
            throw new IOException(interrupted);
        }
    }

    private static byte[] ascii(String text) {
        return text.getBytes(StandardCharsets.US_ASCII);
    }

    /**
     * An SSE stream that has no event yet: Rust answers its header, polls its
     * body, finds nothing and sends the flush hint. The client must see the
     * response open then ({@code EventSource.onopen}, a connect timeout), not
     * with the first event minutes later.
     */
    @Test
    void theHeadOfAQuietStreamArrivesBeforeItsFirstEvent() throws Exception {
        for (String accept : List.of("Accept: text/event-stream\r\n", "Accept: */*\r\n", "")) {
            CountDownLatch headRead = new CountDownLatch(1);
            ReactiveStreamFixture stream = new ReactiveStreamFixture();
            try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                    ReactiveNettyFixture server = new ReactiveNettyFixture(stream.handler(streaming, (header, body) -> {
                        header.accept(EVENTS);
                        body.flush();
                        await(headRead);
                        body.write(ascii("data: 1\n\n"));
                        body.flush();
                    }), ctx -> { });
                    Connection client = server.connect()) {
                try {
                    client.send("GET /events HTTP/1.1\r\nHost: x\r\n" + accept + "\r\n");
                    Response head = client.readHead();
                    assertEquals(200, head.status());
                    assertEquals("text/event-stream", head.field("content-type"));
                    assertEquals("7", head.field("x-stream"));
                    assertNull(head.field("content-length"));
                } finally {
                    headRead.countDown();
                }
                assertEquals("data: 1\n\n", new String(client.chunk(), StandardCharsets.US_ASCII));
                assertEquals(0, client.chunk().length, "the stream ends");
            }
        }
    }

    /** Every event is its own chunk, sent when Rust wrote it: none waits for the next one. */
    @Test
    void everyEventArrivesBeforeTheNextOneIsProduced() throws Exception {
        CountDownLatch[] read = {new CountDownLatch(1), new CountDownLatch(1), new CountDownLatch(1)};
        ReactiveStreamFixture stream = new ReactiveStreamFixture();
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = new ReactiveNettyFixture(stream.handler(streaming, (header, body) -> {
                    header.accept(EVENTS);
                    for (int i = 0; i < read.length; i++) {
                        body.write(ascii("data: " + i + "\n\n"));
                        body.flush();
                        await(read[i]);
                    }
                }), ctx -> { });
                Connection client = server.connect()) {
            client.send("GET /events HTTP/1.1\r\nHost: x\r\nAccept: text/event-stream\r\n\r\n");
            assertEquals(200, client.readHead().status());
            for (int i = 0; i < read.length; i++) {
                assertEquals("data: " + i + "\n\n", new String(client.chunk(), StandardCharsets.US_ASCII));
                read[i].countDown();
            }
            assertEquals(0, client.chunk().length);
            // The connection is kept for the next request.
            assertFalse(client.socket.isClosed());
        }
    }

    /** Rust's side of an endless stream: an event (or, of a quiet one, only a pause) every few milliseconds. */
    private static void endless(java.io.OutputStream body, boolean quiet, CountDownLatch refused) throws IOException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20);
        try {
            while (System.nanoTime() < deadline) {
                if (!quiet) {
                    body.write(ascii("data: 2\n\n"));
                }
                body.flush();
                TimeUnit.MILLISECONDS.sleep(5);
            }
        } catch (IOException gone) {
            refused.countDown();
            throw gone;
        } catch (InterruptedException interrupted) {
            throw new IOException(interrupted);
        }
    }

    private static List<Integer> reported(ReactiveStreamFixture stream) throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        while (stream.events.isEmpty() && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(5);
        }
        return stream.events.stream().map(DispatchEvent::status).toList();
    }

    private static void leave(boolean quiet) throws Exception {
        CountDownLatch refused = new CountDownLatch(1);
        ReactiveStreamFixture stream = new ReactiveStreamFixture();
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = new ReactiveNettyFixture(stream.handler(streaming, (header, body) -> {
                    header.accept(EVENTS);
                    body.write(ascii("data: 1\n\n"));
                    body.flush();
                    endless(body, quiet, refused);
                }), ctx -> { })) {
            try (Connection client = server.connect()) {
                client.send("GET /events HTTP/1.1\r\nHost: x\r\nAccept: text/event-stream\r\n\r\n");
                assertEquals(200, client.readHead().status());
                assertEquals("data: 1\n\n", new String(client.chunk(), StandardCharsets.US_ASCII));
            }
            assertTrue(refused.await(10, TimeUnit.SECONDS), "Rust is told that the client is gone");
            assertEquals(List.of(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST), reported(stream));
        }
    }

    /**
     * A client that leaves ends the stream at its next event and is reported as
     * gone: reactor-netty completes the write it was busy with, which looks like
     * a stream that ended.
     */
    @Test
    void aClientThatLeavesABusyStreamEndsItAndIsReportedAsGone() throws Exception {
        leave(false);
    }

    /** The same without an event to write: the pause is enough to notice. */
    @Test
    void aClientThatLeavesAQuietStreamEndsItAndIsReportedAsGone() throws Exception {
        leave(true);
    }

    /** A filter that takes only the first event answers in full: nobody left. */
    @Test
    void aStreamCutShortByAFilterIsACompletedResponse() throws Exception {
        CountDownLatch refused = new CountDownLatch(1);
        ReactiveStreamFixture stream = new ReactiveStreamFixture();
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0);
                ReactiveNettyFixture server = new ReactiveNettyFixture(stream.handler(streaming, (header, body) -> {
                    header.accept(EVENTS);
                    body.write(ascii("data: 1\n\n"));
                    body.flush();
                    endless(body, false, refused);
                }), ctx -> ctx.registerBean("firstEvent", WebFilter.class, () -> (exchange, chain) ->
                        chain.filter(exchange.mutate()
                                .response(new ServerHttpResponseDecorator(exchange.getResponse()) {
                                    @Override
                                    public Mono<Void> writeAndFlushWith(
                                            Publisher<? extends Publisher<? extends DataBuffer>> body) {
                                        return super.writeAndFlushWith(Flux.from(body).take(1));
                                    }
                                }).build())));
                Connection client = server.connect()) {
            assertEquals("data: 1\n\n", client.exchange("GET /events HTTP/1.1\r\nHost: x\r\n"
                    + "Accept: text/event-stream\r\n\r\n").body());
            assertTrue(refused.await(10, TimeUnit.SECONDS), "the rest is not taken");
            assertEquals(List.of(200), reported(stream));
        }
    }
}
