package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.netty.buffer.ByteBuf;
import io.netty.buffer.UnpooledByteBufAllocator;
import java.io.IOException;
import java.io.OutputStream;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.core.io.buffer.NettyDataBuffer;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;
import org.springframework.mock.web.server.MockServerWebExchange;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.ServerWebExchangeDecorator;
import reactor.core.Disposable;
import reactor.core.publisher.BaseSubscriber;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * Every buffer of a streamed response is released exactly once, also the ones
 * still queued ahead of the response writer when the client goes away or the
 * Rust body fails: on a real server they are pooled Netty buffers, and one that
 * is only dropped is direct memory that never returns to the pool.
 *
 * <p>The writer here is reactor-netty's {@code NettyOutbound.sendGroups}:
 * {@code Flux.from(groups).concatMap(group -> group, 32)}, so up to 32 groups
 * wait in its queue behind a client that reads slowly.
 */
class ReactiveStreamBufferLeakTest {

    /** Reference-counted (unpooled) buffers, all of them remembered. */
    static class TrackingFactory extends NettyDataBufferFactory {
        final List<ByteBuf> allocated = new CopyOnWriteArrayList<>();

        TrackingFactory() {
            super(UnpooledByteBufAllocator.DEFAULT);
        }

        private NettyDataBuffer track(NettyDataBuffer buffer) {
            allocated.add(buffer.getNativeBuffer());
            return buffer;
        }

        @Override
        public NettyDataBuffer allocateBuffer() {
            return track(super.allocateBuffer());
        }

        @Override
        public NettyDataBuffer allocateBuffer(int initialCapacity) {
            return track(super.allocateBuffer(initialCapacity));
        }

        long live() {
            return allocated.stream().filter(buffer -> buffer.refCnt() > 0).count();
        }
    }

    /** Header, then {@code chunks} chunks (endless when negative), then an optional failure. */
    static final class ChunkTransport implements VesperaReactiveProxyHandler.Transport {
        final int chunks;
        final boolean failAtEnd;
        final AtomicLong written = new AtomicLong();
        final CountDownLatch ended = new CountDownLatch(1);

        ChunkTransport(int chunks, boolean failAtEnd) {
            this.chunks = chunks;
            this.failAtEnd = failAtEnd;
        }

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
            byte[] chunk = new byte[4096];
            try {
                for (int i = 0; chunks < 0 || i < chunks; i++) {
                    body.write(chunk);
                    body.flush();
                    written.incrementAndGet();
                }
                if (failAtEnd) {
                    throw new VesperaStreamAbortedException("response body stream error");
                }
            } finally {
                ended.countDown();
            }
        }
    }

    /** A response written the way reactor-netty writes groups, by a client that reads {@code demand} buffers. */
    static final class SlowClientResponse extends MockServerHttpResponse {
        final int demand;
        final AtomicLong received = new AtomicLong();
        volatile Subscription subscription;
        final CompletableFuture<Void> done = new CompletableFuture<>();

        SlowClientResponse(TrackingFactory factory, int demand) {
            super(factory);
            this.demand = demand;
        }

        @Override
        protected Mono<Void> writeAndFlushWithInternal(Publisher<? extends Publisher<? extends DataBuffer>> body) {
            Flux.from(body).concatMap(group -> Flux.from(group), 32).subscribe(new BaseSubscriber<DataBuffer>() {
                @Override
                protected void hookOnSubscribe(Subscription s) {
                    subscription = s;
                    s.request(demand);
                }

                @Override
                protected void hookOnNext(DataBuffer buffer) {
                    // Written to the socket: the transport releases it.
                    received.incrementAndGet();
                    DataBufferUtils.release(buffer);
                }

                @Override
                protected void hookOnError(Throwable failure) {
                    done.completeExceptionally(failure);
                }

                @Override
                protected void hookOnComplete() {
                    done.complete(null);
                }
            });
            return Mono.fromFuture(done);
        }
    }

    private static Disposable serve(ChunkTransport transport, SlowClientResponse response,
            VesperaStreamingExecutor streaming) {
        ServerWebExchange exchange = new ServerWebExchangeDecorator(MockServerWebExchange.from(
                MockServerHttpRequest.get("/events").header("Accept", "text/event-stream"))) {
            @Override
            public ServerHttpResponse getResponse() {
                return response;
            }
        };
        VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20, null, List.of(),
                CorsHandling.RUST, transport, Schedulers.parallel(), streaming);
        return handler.handle(exchange).subscribe(ignored -> {}, failure -> {});
    }

    /** Wait until the transport stopped writing (its sink is blocked on the queue). */
    private static long awaitStall(ChunkTransport transport) throws InterruptedException {
        long last = -1;
        for (int stable = 0; stable < 10; ) {
            TimeUnit.MILLISECONDS.sleep(30);
            long now = transport.written.get();
            stable = now == last ? stable + 1 : 0;
            last = now;
        }
        return last;
    }

    private static void awaitReleased(TrackingFactory factory) throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (factory.live() > 0 && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(10);
        }
    }

    @Test
    void buffersQueuedBehindASlowClientAreReleasedWhenItDisconnects() throws Exception {
        TrackingFactory factory = new TrackingFactory();
        ChunkTransport transport = new ChunkTransport(-1, false);
        SlowClientResponse response = new SlowClientResponse(factory, 1);
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            Disposable flow = serve(transport, response, streaming);
            long written = awaitStall(transport);
            assertTrue(written >= 32, "the writer's queue filled up: " + written);
            assertEquals(1, response.received.get());
            assertTrue(factory.live() >= 16, "buffers wait in the queue: " + factory.live());

            // The client disconnects: the server cancels the write.
            response.subscription.cancel();
            flow.dispose();
            assertTrue(transport.ended.await(5, TimeUnit.SECONDS), "the stream ends on cancel");
            awaitReleased(factory);
            assertEquals(0, factory.live(), "of " + factory.allocated.size() + " buffers");
        }
    }

    @Test
    void buffersQueuedWhenTheRustBodyFailsAreReleased() throws Exception {
        TrackingFactory factory = new TrackingFactory();
        ChunkTransport transport = new ChunkTransport(20, true);
        SlowClientResponse response = new SlowClientResponse(factory, 1);
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            Disposable flow = serve(transport, response, streaming);
            assertTrue(transport.ended.await(5, TimeUnit.SECONDS));
            // The failure is behind 19 queued groups; the connection is then aborted.
            TimeUnit.MILLISECONDS.sleep(100);
            response.subscription.cancel();
            flow.dispose();
            awaitReleased(factory);
            assertEquals(0, factory.live(), "of " + factory.allocated.size() + " buffers");
        }
    }

    /**
     * The Rust body is over (every buffer emitted, the source completed) while
     * the writer still holds groups it has not subscribed yet: a client that
     * disconnects then cancels a source that is already complete. The real
     * reactor operators, wired as the proxy wires them: the cancel must still
     * reach the group registry, the queued buffers must be released, and the
     * one group that was subscribed but not requested releases its own.
     */
    @Test
    void buffersStillQueuedAfterTheBodyCompletedAreReleasedWhenTheClientDisconnects() {
        for (int requested : new int[] {0, 1, 5}) {
            TrackingFactory factory = new TrackingFactory();
            ReactiveBodyGroups groups = new ReactiveBodyGroups();
            Flux<DataBuffer> body = Flux.range(0, 20).map(i -> factory.allocateBuffer(16).write(new byte[16]));
            List<DataBuffer> delivered = new CopyOnWriteArrayList<>();
            Subscription[] writer = new Subscription[1];
            body.map(groups::group)
                    .doOnCancel(groups::close)
                    .doOnError(failure -> groups.close())
                    // reactor-netty's sendGroups
                    .concatMap(group -> group, 32)
                    .subscribe(new BaseSubscriber<DataBuffer>() {
                        @Override
                        protected void hookOnSubscribe(Subscription subscription) {
                            writer[0] = subscription;
                            if (requested > 0) {
                                subscription.request(requested); // a slow client
                            }
                        }

                        @Override
                        protected void hookOnNext(DataBuffer buffer) {
                            delivered.add(buffer);
                        }
                    });
            assertEquals(20, factory.allocated.size(), "the body completed: every buffer was emitted");
            assertEquals(requested, delivered.size());
            assertEquals(20, factory.live(), "nothing released yet");
            assertTrue(groups.waiting() >= 20 - requested - 1, "queued, unsubscribed groups: " + groups.waiting());

            writer[0].cancel(); // the client is gone
            // A lambda: a method reference would name a class Spring Framework 6.2 does not have.
            delivered.forEach(buffer -> DataBufferUtils.release(buffer));
            assertEquals(0, factory.live(), "requested " + requested + ": every queued buffer was released");
            assertEquals(0, groups.waiting());
        }
    }

    @Test
    void aCompletedStreamReleasesNothingTwice() throws Exception {
        TrackingFactory factory = new TrackingFactory();
        ChunkTransport transport = new ChunkTransport(50, false);
        SlowClientResponse response = new SlowClientResponse(factory, Integer.MAX_VALUE);
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            serve(transport, response, streaming);
            response.done.get(5, TimeUnit.SECONDS);
            assertEquals(50, response.received.get(), "every chunk reached the client, in one buffer each");
            awaitReleased(factory);
            assertEquals(0, factory.live());
            // A double release of a Netty buffer throws IllegalReferenceCountException:
            // the stream completing normally is the proof that none happened.
        }
    }

    /**
     * A body write dies of an {@link Error} inside the native call. The native
     * side clears whatever the Java sink throws and reports a plain stream
     * abort, so the proxy has to bring the Error back itself: the streaming
     * thread's handler must see it, as for an Error thrown outside the call.
     */
    @Test
    void anErrorInABodyWriteInsideTheNativeCallStillReachesTheStreamingThread() throws Exception {
        OutOfMemoryError fatal = new OutOfMemoryError("injected: no direct memory");
        TrackingFactory failing = new TrackingFactory() {
            @Override
            public NettyDataBuffer allocateBuffer(int initialCapacity) {
                throw fatal;
            }

            @Override
            public NettyDataBuffer allocateBuffer() {
                throw fatal;
            }
        };
        CountDownLatch ended = new CountDownLatch(1);
        VesperaReactiveProxyHandler.Transport swallowing = new VesperaReactiveProxyHandler.Transport() {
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
                try {
                    body.write(new byte[128 * 1024]);
                    body.flush();
                } catch (Throwable clearedByTheNativeSide) {
                    throw new VesperaStreamAbortedException("response body stream error");
                } finally {
                    ended.countDown();
                }
            }
        };
        List<Throwable> uncaught = new CopyOnWriteArrayList<>();
        SlowClientResponse response = new SlowClientResponse(failing, Integer.MAX_VALUE);
        ServerWebExchange exchange = new ServerWebExchangeDecorator(MockServerWebExchange.from(
                MockServerHttpRequest.get("/events").header("Accept", "text/event-stream"))) {
            @Override
            public ServerHttpResponse getResponse() {
                return response;
            }
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(
                1, 0, TimeUnit.SECONDS.toNanos(30), task -> {
                    Thread thread = new Thread(task);
                    thread.setUncaughtExceptionHandler((ignored, failure) -> uncaught.add(failure));
                    return thread;
                })) {
            VesperaReactiveProxyHandler handler = new VesperaReactiveProxyHandler(
                    new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20, null, List.of(),
                    CorsHandling.RUST, swallowing, Schedulers.parallel(), streaming);
            handler.handle(exchange).subscribe(ignored -> {}, failure -> {});
            assertTrue(ended.await(5, TimeUnit.SECONDS));
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (uncaught.isEmpty() && System.nanoTime() < deadline) {
                TimeUnit.MILLISECONDS.sleep(5);
            }
            assertEquals(List.of(fatal), uncaught, "the Error the write died of, not the abort that hid it");
        }
    }
}
