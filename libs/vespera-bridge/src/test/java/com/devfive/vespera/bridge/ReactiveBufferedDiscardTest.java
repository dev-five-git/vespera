package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.util.List;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.slf4j.LoggerFactory;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import reactor.core.publisher.Mono;

/**
 * Guards the premise for NOT snapshotting the buffered path's headers: a body
 * write that fails inside {@code writeWith} has already committed the response
 * (Spring flips its committed state before the write), so {@code fail()} takes
 * the committed branch and never reaches {@code discardRustOutput()}.
 */
class ReactiveBufferedDiscardTest {

    @Test
    void aFailedBufferedWriteIsAlreadyCommittedSoFailKeepsRustsHeaders() {
        MockServerHttpResponse response = new MockServerHttpResponse() {
            @Override
            protected Mono<Void> writeWithInternal(Publisher<? extends DataBuffer> body) {
                return Mono.error(new IOException("client went away before the commit"));
            }
        };
        response.getHeaders().set("Access-Control-Allow-Origin", "https://spring");
        response.getHeaders().set("X-Frame-Options", "DENY");
        ReactiveProxyResponse out = new ReactiveProxyResponse(response, null, null, CorsHandling.RUST);
        ProxyExchange exchange = new ProxyExchange(
                LoggerFactory.getLogger(VesperaReactiveProxyHandler.class), List.of(), "GET", null);
        byte[] wire = responseWire(200,
                "{\"access-control-allow-origin\":\"https://rust\",\"x-upstream\":\"rust\"}", "body");

        assertThrows(RuntimeException.class, () -> VesperaReactiveProxyHandler
                .writeBuffered(wire, out, exchange, "GET", 0).block());

        assertTrue(response.isCommitted(), "a failed writeWith has committed the response");
        assertTrue(out.headerApplied());
        assertEquals("https://rust", response.getHeaders().getFirst("Access-Control-Allow-Origin"),
                "Rust's value stays: fail() keeps the committed response's headers");
        assertEquals("rust", response.getHeaders().getFirst("X-Upstream"));
        assertEquals("DENY", response.getHeaders().getFirst("X-Frame-Options"));
    }
}
