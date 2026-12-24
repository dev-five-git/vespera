package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;

import io.netty.buffer.UnpooledByteBufAllocator;
import java.io.IOException;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Consumer;
import java.util.function.UnaryOperator;
import org.reactivestreams.Publisher;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferFactory;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.core.io.buffer.NettyDataBuffer;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import org.springframework.http.HttpMethod;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * One streamed exchange of the WebFlux proxy over a scripted native dispatch
 * and a response that records what it is asked to write: the flush groups of a
 * streamed body, or the one write of a whole one, and every buffer allocated.
 */
final class ReactiveStreamFixture {

    static final int CHUNK = VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;

    /** What Rust does with one streaming dispatch. */
    interface Script {
        void run(Consumer<byte[]> header, OutputStream body) throws IOException;
    }

    /** Reference-counted buffers, each with the capacity it was asked for. */
    static final class RecordingFactory extends NettyDataBufferFactory {
        final List<Integer> capacities = new CopyOnWriteArrayList<>();
        final List<DataBuffer> allocated = new CopyOnWriteArrayList<>();

        RecordingFactory() {
            super(UnpooledByteBufAllocator.DEFAULT);
        }

        @Override
        public NettyDataBuffer allocateBuffer(int initialCapacity) {
            NettyDataBuffer buffer = super.allocateBuffer(initialCapacity);
            capacities.add(initialCapacity);
            allocated.add(buffer);
            return buffer;
        }

        /** Buffers not released yet (Netty throws when one is released twice). */
        long live() {
            return allocated.stream().filter(buffer -> ((NettyDataBuffer) buffer).getNativeBuffer().refCnt() > 0)
                    .count();
        }
    }

    /** Records each flush group as one string per buffer; a whole body in {@link #whole}. */
    static class RecordingResponse extends MockServerHttpResponse {
        final List<List<String>> groups = new CopyOnWriteArrayList<>();
        final List<String> whole = new CopyOnWriteArrayList<>();
        volatile boolean streamed;

        RecordingResponse(DataBufferFactory factory) {
            super(factory);
        }

        /** Written to the socket: the transport releases it. */
        private static String text(DataBuffer buffer) {
            byte[] bytes = new byte[buffer.readableByteCount()];
            buffer.read(bytes);
            DataBufferUtils.release(buffer);
            return new String(bytes, StandardCharsets.ISO_8859_1);
        }

        @Override
        protected Mono<Void> writeAndFlushWithInternal(Publisher<? extends Publisher<? extends DataBuffer>> body) {
            streamed = true;
            return Flux.from(body)
                    .concatMap(group -> Flux.from(group).map(RecordingResponse::text).collectList()
                            .doOnNext(groups::add))
                    .then();
        }

        @Override
        protected Mono<Void> writeWithInternal(Publisher<? extends DataBuffer> body) {
            return Flux.from(body).doOnNext(buffer -> whole.add(text(buffer))).then();
        }

        /** All body bytes, streamed or whole. */
        String body() {
            StringBuilder all = new StringBuilder();
            groups.forEach(group -> group.forEach(all::append));
            whole.forEach(all::append);
            return all.toString();
        }
    }

    final RecordingFactory factory = new RecordingFactory();
    RecordingResponse response = new RecordingResponse(factory);
    /** A filter's response around {@link #response}. */
    UnaryOperator<ServerHttpResponse> decorator = UnaryOperator.identity();
    final List<DispatchEvent> events = new CopyOnWriteArrayList<>();
    long maxBufferedResponse = 8 << 20;
    /** {@code null}: no {@code Accept}, an implicit stream. */
    String accept;

    /** The headers of a Rust answer. */
    static byte[] header(int status, String headersJson) {
        return ReactiveTestSupport.responseWire(status, headersJson, "");
    }

    static ReactiveStreamFixture implicit() {
        return new ReactiveStreamFixture();
    }

    static ReactiveStreamFixture explicit() {
        ReactiveStreamFixture fixture = new ReactiveStreamFixture();
        fixture.accept = "text/event-stream";
        return fixture;
    }

    ServerWebExchange exchange() {
        MockServerHttpRequest.BodyBuilder request = MockServerHttpRequest.method(HttpMethod.GET, "/stream");
        if (accept != null) {
            request.header("Accept", accept);
        }
        ServerHttpResponse shown = decorator.apply(response);
        return new ServerWebExchangeDecorator(MockServerWebExchange.from(request)) {
            @Override
            public ServerHttpResponse getResponse() {
                return shown;
            }
        };
    }

    VesperaReactiveProxyHandler handler(VesperaStreamingExecutor streaming, Script script) {
        return new VesperaReactiveProxyHandler(new ReactiveHeaderAppNameResolver("X-Vespera-App"), null,
                1 << 20, maxBufferedResponse, null, List.of(events::add), CorsHandling.RUST,
                new VesperaReactiveProxyHandler.Transport() {
                    @Override
                    public boolean isInitialized() {
                        return true;
                    }

                    @Override
                    public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
                        throw new AssertionError("the streamed path only");
                    }

                    @Override
                    public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> header, OutputStream body)
                            throws IOException {
                        script.run(header, body);
                    }
                }, Schedulers.parallel(), streaming);
    }

    /**
     * Serves one request to its end, with every buffer released; an assertion
     * that fails inside {@code script} fails the test.
     */
    ReactiveStreamFixture serve(Script script) {
        AtomicReference<AssertionError> failed = new AtomicReference<>();
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            handler(streaming, (header, body) -> {
                try {
                    script.run(header, body);
                } catch (AssertionError wrong) {
                    failed.set(wrong);
                    throw wrong;
                }
            }).handle(exchange()).block(Duration.ofSeconds(20));
        } catch (RuntimeException aborted) {
            if (failed.get() == null) {
                throw aborted;
            }
        }
        if (failed.get() != null) {
            throw failed.get();
        }
        assertEquals(0, factory.live(), () -> "live of " + factory.allocated.size() + " buffers");
        return this;
    }

    /** The lengths of the buffers of each group. */
    List<List<Integer>> groupSizes() {
        List<List<Integer>> sizes = new ArrayList<>();
        response.groups.forEach(group -> sizes.add(group.stream().map(String::length).toList()));
        return sizes;
    }
}
