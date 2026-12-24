package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import org.junit.jupiter.api.Test;
import org.springframework.http.HttpHeaders;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.mock.web.server.MockServerWebExchange;
import reactor.core.Fuseable;
import reactor.core.publisher.Mono;

/**
 * The per-request shortcuts of the WebFlux proxy: a buffered request never
 * touches the streaming pool, an empty body nothing could have consumed
 * skips the recovery chain, and the {@code remote_addr} text and the response
 * header names are remembered (the implicit-GET hold buffer:
 * {@link ReactiveStreamBodyTest}).
 */
class ReactiveProxyFastPathTest {

    private final FakeTransport transport = new FakeTransport();
    private final List<DispatchEvent> events = new CopyOnWriteArrayList<>();

    private VesperaReactiveProxyHandler handler(VesperaStreamingExecutor streaming) {
        return ReactiveTestSupport.handler(transport, new ReactiveHeaderAppNameResolver("X-Vespera-App"),
                null, 1 << 20, 1 << 20, null, List.of(events::add), null, streaming);
    }

    @Test
    void aBufferedRequestNeverTouchesTheStreamingPool() {
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(2, 2)) {
            VesperaReactiveProxyHandler handler = handler(streaming);
            // A concrete non-streaming Accept: the cancellable buffered path.
            MockServerWebExchange buffered = MockServerWebExchange.from(
                    MockServerHttpRequest.get("/plain").header(HttpHeaders.ACCEPT, "application/json"));
            handler.handle(buffered).block(Duration.ofSeconds(5));
            assertEquals(200, buffered.getResponse().getStatusCode().value());
            assertEquals(0, streaming.threadCount(), "no streaming thread was ever started");
            assertEquals(0, streaming.inUse());

            // The probe is live: a bodyless GET with no Accept is an implicit-streaming candidate.
            MockServerWebExchange implicit = MockServerWebExchange.from(MockServerHttpRequest.get("/implicit"));
            handler.handle(implicit).block(Duration.ofSeconds(5));
            assertEquals(200, implicit.getResponse().getStatusCode().value());
            assertEquals(1, streaming.threadCount(), "the implicit GET ran on the streaming pool");
        }
    }

    @Test
    void anEmptyBodyNothingCouldHaveConsumedSkipsTheRecoveryChain() {
        MockServerWebExchange get = MockServerWebExchange.from(MockServerHttpRequest.get("/x"));
        // Empty, no declared length, no Content-Type: no check can act on it.
        assertFalse(ReactiveRequestBody.consumedBodyCheckNeeded(get, 0, -1));
        Mono<ReactiveRequestBody> checked =
                ReactiveRequestBody.checkConsumedBody(get, ReactiveRequestBody.EMPTY, -1);
        assertInstanceOf(Fuseable.ScalarCallable.class, checked, "a plain Mono.just: no recovery chain");
        assertSame(ReactiveRequestBody.EMPTY, checked.block());

        // A form body that came back empty may have been consumed by a WebFilter: still checked.
        MockServerWebExchange form = MockServerWebExchange.from(MockServerHttpRequest.post("/x")
                .header(HttpHeaders.CONTENT_TYPE, "application/x-www-form-urlencoded"));
        assertTrue(ReactiveRequestBody.consumedBodyCheckNeeded(form, 0, -1));
        // Any Content-Type keeps the full checks (they decide what it means).
        MockServerWebExchange json = MockServerWebExchange.from(MockServerHttpRequest.post("/x")
                .header(HttpHeaders.CONTENT_TYPE, "application/json"));
        assertTrue(ReactiveRequestBody.consumedBodyCheckNeeded(json, 0, -1));
        // A declared length the body falls short of: the multipart rejection / short-body guard.
        assertTrue(ReactiveRequestBody.consumedBodyCheckNeeded(get, 0, 10));
        assertTrue(ReactiveRequestBody.consumedBodyCheckNeeded(get, 5, 10));
        // Complete bodies and a declared empty one were never checked.
        assertFalse(ReactiveRequestBody.consumedBodyCheckNeeded(form, 10, 10));
        assertFalse(ReactiveRequestBody.consumedBodyCheckNeeded(form, 7, -1));
        assertFalse(ReactiveRequestBody.consumedBodyCheckNeeded(form, 0, 0));
    }

    @Test
    void aBodylessRequestThatHadToBeReadIsForwardedEmpty() {
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 1)) {
            // A mock request is not a reactor one (unknown protocol, like HTTP/2): its body is read.
            MockServerWebExchange delete = MockServerWebExchange.from(
                    MockServerHttpRequest.delete("/items/7").header(HttpHeaders.ACCEPT, "application/json"));
            handler(streaming).handle(delete).block(Duration.ofSeconds(5));
            assertEquals(200, delete.getResponse().getStatusCode().value());
            assertEquals(1, transport.requests.size());
            assertEquals("", transport.lastBody());
            assertEquals("DELETE", transport.lastHeader().path("method").asText());
            assertFalse(transport.lastHeader().path("headers").has("content-type"));
        }
    }

    @Test
    void theApplicationsOwnResponseHeaderNamesAreRememberedPerThread() {
        byte[] wire = ReactiveTestSupport.responseWire(200, "{\"x-rate-limit-remaining\":\"41\"}", "");
        String[] names = new String[2];
        for (int i = 0; i < 2; i++) {
            MockServerHttpResponse response = new MockServerHttpResponse();
            names[i] = new ReactiveProxyResponse(response, null, null, null)
                    .applyWireHeader(wire, 4, wire.length - 4).name(0);
            assertEquals("41", response.getHeaders().getFirst("x-rate-limit-remaining"));
        }
        assertEquals("x-rate-limit-remaining", names[0]);
        assertSame(names[0], names[1], "read once, not once per response");
    }

    @Test
    void theRemoteAddrTextIsRememberedPerAddress() throws Exception {
        InetSocketAddress client = new InetSocketAddress(InetAddress.getByName("198.51.100.23"), 40123);
        String first = ReactiveHeaderSource.remoteAddr(client);
        assertEquals("198.51.100.23:40123", first);
        assertSame(first, ReactiveHeaderSource.remoteAddr(client), "the same address: no new string");
        // An equal address of another connection object (a ForwardedHeaderTransformer builds one per request).
        assertSame(first, ReactiveHeaderSource.remoteAddr(
                new InetSocketAddress(InetAddress.getByName("198.51.100.23"), 40123)));
        // Another port or host is another client.
        assertEquals("198.51.100.23:40124", ReactiveHeaderSource.remoteAddr(
                new InetSocketAddress(InetAddress.getByName("198.51.100.23"), 40124)));
        assertEquals("198.51.100.24:40123", ReactiveHeaderSource.remoteAddr(
                new InetSocketAddress(InetAddress.getByName("198.51.100.24"), 40123)));
        // IPv6: bracketed, the scope id dropped, as uncached.
        InetSocketAddress v6 = new InetSocketAddress(InetAddress.getByName("2001:db8::7"), 443);
        assertEquals("[2001:db8:0:0:0:0:0:7]:443", ReactiveHeaderSource.remoteAddr(v6));
        assertSame(ReactiveHeaderSource.remoteAddr(v6), ReactiveHeaderSource.remoteAddr(v6));
    }

    @Test
    void remoteAddrCacheCollisionsNeverAnswerAnotherClient() throws Exception {
        InetAddress host = InetAddress.getByName("203.0.113.77");
        // Far more addresses than slots: every slot is overwritten several times.
        int clients = 8 << ReactiveHeaderSource.REMOTE_ADDR_SLOT_BITS;
        for (int round = 0; round < 2; round++) {
            for (int i = 0; i < clients; i++) {
                InetSocketAddress client = new InetSocketAddress(host, 1 + i % 65535);
                assertEquals(ReactiveHeaderSource.formatRemoteAddr(client), ReactiveHeaderSource.remoteAddr(client));
            }
        }
    }

    @Test
    void addressesWhoseTextIsNotAFunctionOfEqualsAreNotRemembered() {
        // An unresolved host is forwarded as spelled, while equals() ignores its case.
        InetSocketAddress upper = InetSocketAddress.createUnresolved("Client.Example", 8080);
        InetSocketAddress lower = InetSocketAddress.createUnresolved("client.example", 8080);
        assertEquals(upper, lower);
        assertEquals("Client.Example:8080", ReactiveHeaderSource.remoteAddr(upper));
        assertEquals("client.example:8080", ReactiveHeaderSource.remoteAddr(lower));
        assertNotSame(ReactiveHeaderSource.remoteAddr(upper), ReactiveHeaderSource.remoteAddr(upper));
        // No client port: omitted, cached or not.
        assertNull(ReactiveHeaderSource.remoteAddr(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0)));
        assertNull(ReactiveHeaderSource.remoteAddr(null));
    }
}
