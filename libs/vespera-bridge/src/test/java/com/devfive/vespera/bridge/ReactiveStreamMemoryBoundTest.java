package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.Disposable;
import reactor.core.scheduler.Schedulers;

/**
 * What a stream can queue ahead of a client that stops reading: reactor-netty's
 * {@code sendGroups} prefetches 32 groups, so the response writer here requests
 * exactly 32 and never more. Every buffer the publisher emits is at most
 * {@link VesperaReactiveProxyHandler#STREAM_CHUNK_BYTES} (a larger Rust write
 * is split), so the Rust side can only write 32 such buffers before its next
 * write blocks: about 2 MiB, where 256 KiB writes (one buffer each) plus the
 * former 32-element merge prefetch let a slow stream queue about 16 MiB.
 */
class ReactiveStreamMemoryBoundTest {

    /** reactor-netty's {@code NettyOutbound.sendGroups} prefetch. */
    private static final int SEND_GROUPS_PREFETCH = 32;
    private static final int RUST_WRITE = 256 * 1024;

    /** Fake native stream: header, then 256 KiB writes until the sink refuses. */
    static final class EndlessTransport implements VesperaReactiveProxyHandler.Transport {
        final AtomicLong produced = new AtomicLong();
        final CountDownLatch ended = new CountDownLatch(1);

        @Override
        public boolean isInitialized() {
            return true;
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            throw new AssertionError("buffered path not expected");
        }

        @Override
        public void dispatchStreaming(byte[] wireRequest, Consumer<byte[]> headerConsumer, OutputStream body)
                throws IOException {
            headerConsumer.accept(responseWire(200, "{\"content-type\":\"text/event-stream\"}", ""));
            byte[] chunk = new byte[RUST_WRITE];
            try {
                while (true) {
                    body.write(chunk);
                    produced.addAndGet(chunk.length);
                    body.flush();
                }
            } finally {
                ended.countDown();
            }
        }
    }

    /** A response whose writer requests {@value #SEND_GROUPS_PREFETCH} groups and then nothing. */
    static final class StalledResponse extends MockServerHttpResponse {
        final AtomicReference<Subscription> subscription = new AtomicReference<>();
        final List<Integer> bufferSizes = new ArrayList<>();

        @Override
        protected reactor.core.publisher.Mono<Void> writeAndFlushWithInternal(
                Publisher<? extends Publisher<? extends DataBuffer>> body) {
            body.subscribe(new Subscriber<Publisher<? extends DataBuffer>>() {
                @Override
                public void onSubscribe(Subscription s) {
                    subscription.set(s);
                    s.request(SEND_GROUPS_PREFETCH);
                }

                @Override
                public void onNext(Publisher<? extends DataBuffer> group) {
                    reactor.core.publisher.Flux.from(group).subscribe(buffer -> {
                        synchronized (bufferSizes) {
                            bufferSizes.add(buffer.readableByteCount());
                        }
                    });
                }

                @Override
                public void onError(Throwable t) {}

                @Override
                public void onComplete() {}
            });
            return reactor.core.publisher.Mono.never();
        }
    }

    @Test
    void aStalledClientBoundsWhatTheStreamCanQueue() throws Exception {
        EndlessTransport transport = new EndlessTransport();
        StalledResponse response = new StalledResponse();
        ServerWebExchange exchange = new ServerWebExchangeDecorator(MockServerWebExchange.from(
                MockServerHttpRequest.get("/events").header("Accept", "text/event-stream"))) {
            @Override
            public ServerHttpResponse getResponse() {
                return response;
            }
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                    new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20, null, List.of(),
                    CorsHandling.RUST, transport, Schedulers.parallel(), streaming);
            Disposable flow = handler.handle(exchange).subscribe();
            // Wait until the Rust side is blocked (nothing produced for a while).
            long last = -1;
            for (int stable = 0; stable < 10; ) {
                TimeUnit.MILLISECONDS.sleep(50);
                long now = transport.produced.get();
                stable = now == last ? stable + 1 : 0;
                last = now;
            }
            long bound = (long) SEND_GROUPS_PREFETCH * VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;
            assertTrue(last <= bound, "produced " + last + " bytes, bound " + bound);
            assertTrue(last >= bound - RUST_WRITE, "the writer's whole demand was used: " + last);
            synchronized (response.bufferSizes) {
                assertEquals(SEND_GROUPS_PREFETCH, response.bufferSizes.size());
                assertTrue(response.bufferSizes.stream()
                        .allMatch(size -> size <= VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES));
            }
            // The client goes away: the blocked Rust write fails and the stream ends.
            flow.dispose();
            response.subscription.get().cancel(); // the writer's own subscription (Mono.never above)
            assertTrue(transport.ended.await(5, TimeUnit.SECONDS), "the stalled stream ends on cancel");
        }
    }

    @Test
    void chunkedSinkSplitsLargeWritesWithoutCopying() throws IOException {
        List<Integer> writes = new ArrayList<>();
        ByteArrayOutputStream all = new ByteArrayOutputStream();
        OutputStream sink = new OutputStream() {
            @Override
            public void write(int b) {
                writes.add(1);
                all.write(b);
            }

            @Override
            public void write(byte[] b, int off, int len) {
                writes.add(len);
                all.write(b, off, len);
            }
        };
        VesperaReactiveProxyHandler.ChunkedSink chunks = new VesperaReactiveProxyHandler.ChunkedSink(sink);
        int chunk = VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;
        byte[] big = new byte[4 * chunk + 100];
        for (int i = 0; i < big.length; i++) {
            big[i] = (byte) i;
        }
        chunks.write(big, 0, big.length);
        chunks.write(big, 7, chunk);
        chunks.write(big, 0, 0);
        chunks.write(42);
        assertEquals(List.of(chunk, chunk, chunk, chunk, 100, chunk, 1), writes);
        byte[] expected = new byte[big.length + chunk + 1];
        System.arraycopy(big, 0, expected, 0, big.length);
        System.arraycopy(big, 7, expected, big.length, chunk);
        expected[expected.length - 1] = 42;
        org.junit.jupiter.api.Assertions.assertArrayEquals(expected, all.toByteArray());
    }
}
