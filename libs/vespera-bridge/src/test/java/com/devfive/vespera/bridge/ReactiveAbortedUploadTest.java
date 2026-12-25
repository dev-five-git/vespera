package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import ch.qos.logback.classic.Level;
import ch.qos.logback.classic.Logger;
import ch.qos.logback.classic.spi.ILoggingEvent;
import ch.qos.logback.core.read.ListAppender;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveNettyFixture.Response;
import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import java.io.EOFException;
import java.io.IOException;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.UnaryOperator;
import java.util.stream.Stream;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;
import org.slf4j.LoggerFactory;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import org.springframework.web.server.WebFilter;
import reactor.core.Disposable;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.netty.ByteBufFlux;
import reactor.netty.http.HttpProtocol;
import reactor.netty.http.client.HttpClient;
import reactor.netty.http.server.HttpServer;
import reactor.netty.resources.ConnectionProvider;

/**
 * A request body that does not arrive whole, on a real reactor-netty server. Rust never sees a part
 * of one, and who ended it decides the outcome: a client that left is a {@code 499} without a word in
 * the log, as one that leaves later is; a body the server refuses is the server's answer; a filter
 * that cannot read on is a failure of this server, which the client and the log are told.
 */
class ReactiveAbortedUploadTest {

    private final FakeTransport transport = new FakeTransport();
    private final BlockingQueue<DispatchEvent> events = new LinkedBlockingQueue<>();
    /** How each exchange ended for a filter around the proxy. */
    private final BlockingQueue<String> ends = new LinkedBlockingQueue<>();
    private final BlockingQueue<String> arrived = new LinkedBlockingQueue<>();
    private final Logger everything = (Logger) LoggerFactory.getLogger(Logger.ROOT_LOGGER_NAME);
    private final ListAppender<ILoggingEvent> logged = new ListAppender<>();
    /** What the proxy reads instead of the body the client sends. */
    private UnaryOperator<Flux<DataBuffer>> replaced = body -> body;

    private final WebFilter watching = (exchange, chain) -> {
        ServerHttpRequest request = new ServerHttpRequestDecorator(exchange.getRequest()) {
            @Override
            public Flux<DataBuffer> getBody() {
                return replaced.apply(super.getBody());
            }
        };
        return chain.filter(exchange.mutate().request(request).build())
                .doOnSubscribe(subscribed -> arrived.add(request.getURI().getPath()))
                .doFinally(signal -> ends.add(signal.toString()));
    };

    @BeforeEach
    void captureTheLog() {
        logged.start();
        everything.addAppender(logged);
    }

    @AfterEach
    void close() {
        everything.detachAppender(logged);
    }

    private ReactiveNettyFixture server(UnaryOperator<HttpServer> options) {
        return new ReactiveNettyFixture(ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20, null,
                List.of(events::add), CorsHandling.RUST),
                ctx -> ctx.registerBean("watching", WebFilter.class, () -> watching), options);
    }

    private static <T> T next(BlockingQueue<T> queue) throws InterruptedException {
        T next = queue.poll(10, TimeUnit.SECONDS);
        assertNotNull(next);
        return next;
    }

    /**
     * What the bridge and Spring wrote at WARN or above. The lines of others are not ours to judge:
     * Reactor's, and Netty's about a DNS library it misses on macOS once a client is made.
     */
    private List<String> warnings() {
        return List.copyOf(logged.list).stream()
                .filter(line -> line.getLevel().isGreaterOrEqual(Level.WARN))
                .filter(line -> Stream.of("com.devfive.", "org.springframework.")
                        .anyMatch(line.getLoggerName()::startsWith))
                .map(ILoggingEvent::getFormattedMessage).toList();
    }

    /** One event with {@code status}, nothing in the log, and nothing reached Rust. */
    private void assertNeverDispatched(int status, String end) throws InterruptedException {
        assertEquals(status, next(events).status());
        assertEquals(end, next(ends));
        assertEquals(List.of(), warnings());
        assertNull(events.poll(100, TimeUnit.MILLISECONDS), "reported once");
        assertEquals(0, transport.requests.size());
    }

    @ParameterizedTest
    @CsvSource({"false, Content-Length: 1000", "true, Content-Length: 1000",
            "false, Transfer-Encoding: chunked", "true, Transfer-Encoding: chunked"})
    void aClientThatLeavesDuringItsUploadIsReportedAsGone(boolean resets, String framing) throws Exception {
        try (ReactiveNettyFixture server = server(UnaryOperator.identity())) {
            try (Connection client = server.connect()) {
                client.send("POST /upload HTTP/1.1\r\nHost: x\r\n" + framing + "\r\n\r\n4\r\npart\r\n");
                next(arrived);
                if (resets) {
                    client.socket.setSoLinger(true, 0);
                }
            }
            assertNeverDispatched(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST, "cancel");
        }
    }

    @Test
    void anHttp2StreamResetDuringItsUploadIsReportedAsGone() throws Exception {
        ConnectionProvider one = ConnectionProvider.create("one", 1);
        try (ReactiveNettyFixture server = server(http -> http.protocol(HttpProtocol.H2C))) {
            HttpClient client = HttpClient.create(one).protocol(HttpProtocol.H2C).host("127.0.0.1")
                    .port(server.port());
            Disposable upload = client.post().uri("/upload")
                    .send(ByteBufFlux.fromString(Flux.just("part").concatWith(Flux.never())))
                    .response().subscribe();
            next(arrived);
            upload.dispose();
            assertNeverDispatched(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST, "cancel");
            assertEquals("ok", client.post().uri("/upload").send(ByteBufFlux.fromString(Mono.just("whole")))
                    .responseSingle((response, body) -> body.asString()).block(Duration.ofSeconds(10)),
                    "the connection serves the next stream");
            assertEquals("whole", transport.lastBody());
        } finally {
            one.dispose();
        }
    }

    /**
     * reactor-netty answers {@code 400} itself and then ends the body like one that is complete: Rust
     * would have worked on the part before the malformed chunk.
     */
    @Test
    void thePartOfABodyBeforeAMalformedChunkIsNotDispatched() throws Exception {
        try (ReactiveNettyFixture server = server(UnaryOperator.identity()); Connection client = server.connect()) {
            client.send("POST /upload HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n4\r\npart\r\n");
            next(arrived);
            client.send("nonsense\r\n");
            assertEquals(400, client.read(false).status());
            assertNeverDispatched(400, "onComplete");
        }
    }

    /** A server that waits only so long for a body closes the connection; the client is told why. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void aStalledUploadIsAnswered408(boolean wholeRequest) throws Exception {
        Duration patience = Duration.ofMillis(200);
        try (ReactiveNettyFixture server = server(
                http -> wholeRequest ? http.requestTimeout(patience) : http.readTimeout(patience));
                Connection client = server.connect()) {
            Response refused = client.exchange("POST /upload HTTP/1.1\r\nHost: x\r\nContent-Length: 1000\r\n\r\npart");
            assertEquals(408, refused.status());
            assertEquals("request body timed out", refused.body());
            assertNeverDispatched(408, "onComplete");
            assertThrows(EOFException.class, client::readHead);
        }
    }

    @Test
    void aBodyAFilterCannotReadIsAFailureTheClientIsTold() throws Exception {
        try (ReactiveNettyFixture server = server(UnaryOperator.identity()); Connection client = server.connect()) {
            String request = "POST /upload HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\nbody";
            replaced = body -> body.concatWith(Flux.error(new IOException("no such object")));
            Response refused = client.exchange(request);
            assertEquals(500, refused.status());
            assertEquals(ProxyErrors.GENERIC_FAILURE, refused.body());
            assertEquals(500, next(events).status());
            assertEquals("onComplete", next(ends));
            assertEquals(1, warnings().size(), () -> warnings().toString());
            assertEquals(0, transport.requests.size());
            replaced = body -> body;
            assertEquals("ok", client.exchange(request).body(), "the connection serves the next request");
        }
    }
}
