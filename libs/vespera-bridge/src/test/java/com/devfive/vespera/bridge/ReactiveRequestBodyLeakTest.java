package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.handler;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.netty.buffer.ByteBuf;
import io.netty.buffer.Unpooled;
import io.netty.buffer.UnpooledByteBufAllocator;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import org.junit.jupiter.api.Test;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.MediaType;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.util.LinkedMultiValueMap;
import org.springframework.util.MultiValueMap;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.Disposable;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;

/**
 * The WebFlux proxy copies the joined request body straight into the wire and
 * must release the (reference-counted) body buffers on every path: the normal
 * dispatch and each early exit. Netty buffers stand in for reactor-netty's: a
 * buffer left with a positive reference count is a leak.
 */
class ReactiveRequestBodyLeakTest {

    private static final NettyDataBufferFactory FACTORY =
            new NettyDataBufferFactory(UnpooledByteBufAllocator.DEFAULT);

    /** The request body chunks, each a fresh Netty buffer whose reference count is checked. */
    private final List<ByteBuf> chunks = new ArrayList<>();

    private Flux<DataBuffer> body(String... parts) {
        List<DataBuffer> buffers = new ArrayList<>();
        for (String part : parts) {
            ByteBuf buf = Unpooled.copiedBuffer(part, StandardCharsets.UTF_8);
            chunks.add(buf);
            buffers.add(FACTORY.wrap(buf));
        }
        return Flux.fromIterable(buffers);
    }

    private void assertReleased() {
        for (ByteBuf chunk : chunks) {
            assertEquals(0, chunk.refCnt(), "a request body buffer leaked");
        }
    }

    private static int run(VesperaReactiveProxyHandler handler, ServerWebExchange exchange) {
        try {
            handler.handle(exchange).block(Duration.ofSeconds(5));
        } catch (RuntimeException failedWrite) {
            // The status was still set; only the write of the error body failed.
        }
        return exchange.getResponse().getStatusCode().value();
    }

    private static VesperaReactiveProxyHandler proxy(ReactiveTestSupport.FakeTransport transport,
            ReactivePrincipalResolver principals, long maxRequest) {
        return handler(transport, new ReactiveHeaderAppNameResolver("X-Vespera-App", null), principals,
                maxRequest, 1 << 20, "X-Request-Id", List.of(), CorsHandling.RUST);
    }

    @Test
    void aDispatchedBodyIsCopiedOnceAndReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .contentLength(6).contentType(MediaType.TEXT_PLAIN).body(body("abc", "def")));

        assertEquals(200, run(proxy(transport, null, 1024), exchange));
        assertEquals("abcdef", transport.lastBody());
        assertReleased();
    }

    @Test
    void anUnknownLengthBodyIsReleasedToo() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .header(HttpHeaders.TRANSFER_ENCODING, "chunked").body(body("ab", "cd", "ef")));

        assertEquals(200, run(proxy(transport, null, 1024), exchange));
        assertEquals("abcdef", transport.lastBody());
        assertReleased();
    }

    @Test
    void aBodyOverTheCapIsReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .header(HttpHeaders.TRANSFER_ENCODING, "chunked").body(body("abc", "def")));

        assertEquals(413, run(proxy(transport, null, 4), exchange));
        assertTrue(transport.requests.isEmpty());
        assertReleased();
    }

    @Test
    void aShortBodyRefusedByTheGuardIsReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .contentLength(10).contentType(MediaType.TEXT_PLAIN).body(body("abc", "def")));

        assertEquals(400, run(proxy(transport, null, 1024), exchange));
        assertTrue(transport.requests.isEmpty());
        assertReleased();
    }

    @Test
    void aShortFormBodyRebuiltFromTheCachedFormIsReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MultiValueMap<String, String> form = new LinkedMultiValueMap<>();
        form.add("name", "Jane Doe");
        ServerWebExchange exchange = new ServerWebExchangeDecorator(MockServerWebExchange.from(
                MockServerHttpRequest.post("/form").contentLength(13)
                        .contentType(MediaType.APPLICATION_FORM_URLENCODED).body(body("name=")))) {
            @Override
            public Mono<MultiValueMap<String, String>> getFormData() {
                return Mono.just(form);
            }
        };

        assertEquals(200, run(proxy(transport, null, 1024), exchange));
        assertEquals("name=Jane+Doe", transport.lastBody());
        assertReleased();
    }

    @Test
    void aShortMultipartBodyRefusedAsConsumedIsReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/upload")
                .contentLength(100).header(HttpHeaders.CONTENT_TYPE, "multipart/form-data; boundary=x")
                .body(body("--x\r\n")));

        assertEquals(500, run(proxy(transport, null, 1024), exchange));
        assertTrue(transport.requests.isEmpty());
        assertReleased();
    }

    @Test
    void aBodyReadBeforeAFailingPrincipalResolverIsReleased() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .contentLength(6).contentType(MediaType.TEXT_PLAIN).body(body("abc", "def")));
        // Not known at once (that refuses the request unread): it fails when it is asked.
        ReactivePrincipalResolver failing =
                ignored -> Mono.defer(() -> Mono.error(new IllegalStateException("no principal")));

        assertEquals(500, run(proxy(transport, failing, 1024), exchange));
        assertTrue(transport.requests.isEmpty());
        assertReleased();
    }

    @Test
    void aRequestCancelledBeforeTheEncodeReleasesItsBody() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .contentLength(6).contentType(MediaType.TEXT_PLAIN).body(body("abc", "def")));
        // The principal never resolves: the body is read and held until the client goes away.
        ReactivePrincipalResolver never = ignored -> Mono.never();

        Disposable inFlight = proxy(transport, never, 1024).handle(exchange).subscribe();
        inFlight.dispose();

        assertTrue(transport.requests.isEmpty());
        assertReleased();
    }

    @Test
    void aRequestCancelledDuringTheDispatchHasAlreadyReleasedItsBody() {
        ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
        transport.pending = new CompletableFuture<>();
        MockServerWebExchange exchange = MockServerWebExchange.from(MockServerHttpRequest.post("/echo")
                .contentLength(6).contentType(MediaType.TEXT_PLAIN).body(body("abc", "def")));

        Disposable inFlight = proxy(transport, null, 1024).handle(exchange).subscribe();
        assertEquals(1, transport.requests.size(), "dispatched");
        assertReleased();
        inFlight.dispose();
        assertReleased();
    }

    @Test
    void aReleasedBodyRefusesALateCopyInsteadOfReadingFreedMemory() {
        ReactiveRequestBody read = ReactiveTestSupport.collect(body("ab", "c"), -1, 1024, 1024).block();
        read.release();
        read.release();

        assertReleased();
        assertThrows(IllegalStateException.class, () -> read.writeTo(new byte[3], 0));
    }
}
