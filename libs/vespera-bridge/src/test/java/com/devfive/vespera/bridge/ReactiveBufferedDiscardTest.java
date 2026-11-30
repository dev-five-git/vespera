package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.io.OutputStream;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * Guards the premise for NOT snapshotting the buffered path's headers: a body
 * write that fails inside {@code writeWith} has already committed the response
 * (Spring flips its committed state before the write), so {@code fail()} takes
 * the committed branch and never reaches {@code discardRustOutput()}. Driven
 * through {@code handle(exchange)} so the write failure really reaches
 * {@code fail()}.
 */
class ReactiveBufferedDiscardTest {

    @Test
    void aFailedBufferedWriteIsAlreadyCommittedSoFailKeepsRustsHeaders() {
        byte[] wire = responseWire(200,
                "{\"access-control-allow-origin\":\"https://rust\",\"x-upstream\":\"rust\"}", "body");
        VesperaReactiveProxyHandler.Transport answering = new VesperaReactiveProxyHandler.Transport() {
            @Override
            public boolean isInitialized() {
                return true;
            }

            @Override
            public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
                return CompletableFuture.completedFuture(wire);
            }

            @Override
            public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer,
                    OutputStream body) {
                throw new IllegalStateException("unused");
            }
        };
        VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App", null), null, 1024, 1024,
                "X-Request-Id", List.of(), CorsHandling.RUST, answering, Schedulers.parallel(),
                new VesperaStreamingExecutor(1, 1));
        MockServerHttpResponse response = new MockServerHttpResponse() {
            @Override
            protected Mono<Void> writeWithInternal(Publisher<? extends DataBuffer> body) {
                return Mono.error(new IOException("client went away before the commit"));
            }
        };
        response.getHeaders().set("Access-Control-Allow-Origin", "https://spring");
        response.getHeaders().set("X-Frame-Options", "DENY");
        ServerWebExchange exchange = new ServerWebExchangeDecorator(MockServerWebExchange.from(
                MockServerHttpRequest.get("/orders").header(HttpHeaders.ACCEPT, "application/json"))) {
            @Override
            public ServerHttpResponse getResponse() {
                return response;
            }
        };

        RuntimeException thrown = assertThrows(RuntimeException.class,
                () -> handler.handle(exchange).block(Duration.ofSeconds(5)));
        // The write failure itself is the error (block() wraps the checked IOException). A
        // discard on the committed response would throw instead: its headers are read-only.
        Throwable root = thrown.getCause() != null ? thrown.getCause() : thrown;
        assertTrue(root instanceof IOException, "the failed write is the error, got " + thrown);
        assertTrue(response.isCommitted(), "a failed writeWith has committed the response");
        assertEquals("https://rust", response.getHeaders().getFirst("Access-Control-Allow-Origin"),
                "Rust's value stays: fail() keeps the committed response's headers");
        assertEquals("rust", response.getHeaders().getFirst("X-Upstream"));
        assertEquals("DENY", response.getHeaders().getFirst("X-Frame-Options"));
    }
}
