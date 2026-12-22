package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;

import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DefaultDataBufferFactory;
import org.springframework.http.HttpMethod;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * Allocation budget of the WebFlux proxy's buffered path
 * ({@code dispatchAsync}): a browser {@code GET} with a concrete
 * {@code Accept} and a 2 KiB JSON {@code POST}, each through the real
 * {@link VesperaReactiveProxyHandler#handle} on the calling thread (the fake
 * native transport answers with a completed future and the completion
 * scheduler is {@code immediate}, so nothing hops threads).
 *
 * <p>The mock exchange a request needs is built per request and costs several
 * kilobytes of its own, which also differ between the two supported Spring
 * lines. Each budget is therefore the cost <em>net</em> of that harness: the
 * same exchange built and completed with the same response by a trivial
 * handler, measured the same way and subtracted. What remains is the proxy's
 * own work (wire encode, header source, response header parse, Reactor
 * operators it adds).
 */
class ReactiveAllocationBudgetTest {

    private static final String RESPONSE_BODY = "{\"id\":42,\"name\":\"vespera\",\"tags\":[\"a\",\"b\",\"c\"]}";
    private static final byte[] RESPONSE_BYTES = RESPONSE_BODY.getBytes(StandardCharsets.UTF_8);
    private static final byte[] JSON_2K = ServletProxyFakes.json2k();

    private static final class CannedTransport implements VesperaReactiveProxyHandler.Transport {
        private final CompletableFuture<byte[]> answer = CompletableFuture.completedFuture(responseWire(200,
                "{\"content-type\":\"application/json\",\"cache-control\":\"no-store\"}", RESPONSE_BODY));

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            return answer;
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body) {
            throw new AssertionError("the budgeted requests take the buffered path");
        }
    }

    private static VesperaStreamingExecutor streaming;
    private static VesperaReactiveProxyHandler handler;

    @BeforeAll
    static void start() {
        streaming = new VesperaStreamingExecutor(1, 1);
        handler = new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(), CorsHandling.RUST, new CannedTransport(), Schedulers.immediate(),
                streaming);
    }

    @AfterAll
    static void stop() {
        streaming.close();
    }

    private static MockServerHttpRequest.BaseBuilder<?> browser(MockServerHttpRequest.BaseBuilder<?> request) {
        for (String[] header : ServletProxyFakes.BROWSER_HEADERS) {
            if (!header[0].equals("Accept")) {
                request.header(header[0], header[1]);
            }
        }
        return request.header("Accept", "application/json");
    }

    private static MockServerWebExchange get() {
        return MockServerWebExchange.from(browser(MockServerHttpRequest.get("/api/users/42?page=1")).build());
    }

    private static MockServerWebExchange post() {
        MockServerHttpRequest.BodyBuilder request = MockServerHttpRequest.method(HttpMethod.POST, "/api/items");
        browser(request);
        request.header("Content-Type", "application/json").header("Content-Length", "" + JSON_2K.length);
        return MockServerWebExchange.from(request.body(Mono.fromSupplier(
                () -> (DataBuffer) DefaultDataBufferFactory.sharedInstance.wrap(JSON_2K))));
    }

    /** The harness alone: the exchange, answered with the same status / headers / body. */
    private static int harness(MockServerWebExchange exchange) {
        exchange.getResponse().setRawStatusCode(200);
        exchange.getResponse().getHeaders().add("content-type", "application/json");
        exchange.getResponse().getHeaders().add("cache-control", "no-store");
        exchange.getResponse().getHeaders().setContentLength(RESPONSE_BYTES.length);
        exchange.getResponse().writeWith(Mono.just(
                exchange.getResponse().bufferFactory().wrap(RESPONSE_BYTES))).block();
        return exchange.getResponse().getStatusCode().value();
    }

    private static int proxied(MockServerWebExchange exchange) {
        handler.handle(exchange).block();
        return exchange.getResponse().getStatusCode().value();
    }

    private static long net(String name, long measuredWhenWritten,
            java.util.function.Supplier<MockServerWebExchange> exchange) throws Exception {
        assertEquals(200, proxied(exchange.get()));
        // The budget applies to the net cost; the harness is measured, not budgeted.
        long harness = AllocationBudget.bytesPerOp(() -> harness(exchange.get()));
        long gross = AllocationBudget.bytesPerOp(() -> proxied(exchange.get()));
        return AllocationBudget.assertWithin(name, measuredWhenWritten, gross - harness);
    }

    @Test
    void bufferedGet() throws Exception {
        net("webflux buffered GET (net of the mock exchange)", 9_400, ReactiveAllocationBudgetTest::get);
    }

    @Test
    void bufferedPostOfTwoKib() throws Exception {
        net("webflux buffered POST 2 KiB (net of the mock exchange)", 11_590, ReactiveAllocationBudgetTest::post);
    }
}
