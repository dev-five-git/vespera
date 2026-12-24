package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveStreamFixture.CHUNK;
import static com.devfive.vespera.bridge.ReactiveStreamFixture.explicit;
import static com.devfive.vespera.bridge.ReactiveStreamFixture.header;
import static com.devfive.vespera.bridge.ReactiveStreamFixture.implicit;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.lang.management.ManagementFactory;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Random;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.UnaryOperator;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DefaultDataBufferFactory;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ServerHttpResponseDecorator;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import reactor.core.Disposable;
import reactor.core.publisher.Flux;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * What {@link ReactiveStreamBody} holds back, when the response becomes a
 * stream, and what it writes in which buffers: every native write is copied
 * once, into the buffer it is sent in.
 */
class ReactiveStreamBodyTest {

    private static final byte[] PLAIN = header(200, "{\"content-type\":\"application/json\"}");
    private static final byte[] EVENTS = header(200, "{\"content-type\":\"text/event-stream\"}");

    private static byte[] ascii(String text) {
        return text.getBytes(StandardCharsets.US_ASCII);
    }

    @Test
    void aWholeBodyIsWrittenOnceFromOneBufferOfItsDeclaredLength() {
        ReactiveStreamFixture served = implicit();
        served.serve((header, body) -> {
            header.accept(header(200, "{\"content-type\":\"application/json\",\"content-length\":\"8192\"}"));
            assertEquals(List.of(), served.factory.capacities, "nothing is allocated before the first body byte");
            for (int i = 0; i < 16; i++) {
                body.write(new byte[512]);
                assertEquals(List.of(8192), served.factory.capacities, "allocated once, at the declared length");
                assertEquals(8192, served.factory.allocated.get(0).capacity(), "never regrown");
            }
            assertFalse(served.response.isCommitted(), "nothing is sent while the body is held");
        });
        assertFalse(served.response.streamed);
        assertEquals(1, served.response.whole.size(), "one write");
        assertEquals(8192, served.response.whole.get(0).length());
        assertEquals(8192, served.response.getHeaders().getContentLength());
        assertEquals(200, served.events.get(0).status());
    }

    @Test
    void aWholeBodyOfUndeclaredLengthGetsAContentLengthToo() {
        ReactiveStreamFixture served = implicit().serve((header, body) -> {
            header.accept(PLAIN);
            body.write('h');
            body.write(ascii("ey"));
            body.write(new byte[0]);
        });
        assertEquals(List.of(ReactiveStreamBody.MIN_HOLD_BYTES), served.factory.capacities);
        assertEquals(List.of("hey"), served.response.whole);
        assertEquals(3, served.response.getHeaders().getContentLength());

        ReactiveStreamFixture empty = implicit().serve((header, body) -> header.accept(PLAIN));
        assertEquals(List.of(), empty.factory.capacities);
        assertEquals("", empty.response.body());
        assertEquals(0, empty.response.getHeaders().getContentLength());
        assertTrue(empty.response.isCommitted());
    }

    /** Above the hold limit the body will stream, so nothing that large is allocated up front. */
    @Test
    void aDeclaredLengthAboveTheHoldLimitIsNotAllocatedUpFront() {
        ReactiveStreamFixture served = implicit();
        served.maxBufferedResponse = 4096;
        served.serve((header, body) -> {
            header.accept(header(200, "{\"content-type\":\"application/json\",\"content-length\":\"5000\"}"));
            body.write(new byte[1000]);
            assertEquals(List.of(1000), served.factory.capacities);
            assertFalse(served.response.isCommitted());
            body.write(new byte[4000]);
            assertTrue(served.response.isCommitted(), "past the limit: streamed");
        });
        assertEquals(List.of(1000, 4000), served.factory.capacities, "each write copied once");
        assertEquals(List.of(List.of(1000), List.of(4000)), served.groupSizes());
        assertNull(served.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH));
    }

    /** An event stream is held like an explicitly requested one, whatever length it declares. */
    @Test
    void aStreamContentTypeNeverGetsAContentLength() {
        for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
            served.serve((header, body) -> {
                header.accept(header(200, "{\"content-type\":\"text/event-stream\",\"content-length\":\"8192\"}"));
                body.write(new byte[10]);
                assertEquals(List.of(ReactiveStreamBody.MIN_HOLD_BYTES), served.factory.capacities);
                assertFalse(served.response.isCommitted(), "held until the flush hint or the end");
            });
            assertTrue(served.response.streamed);
            assertEquals(List.of(List.of(10)), served.groupSizes());
            assertNull(served.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH));
        }
        // An explicit stream of another type does not get one either.
        ReactiveStreamFixture plain = explicit().serve((header, body) -> {
            header.accept(PLAIN);
            body.write('x');
        });
        assertEquals(List.of(List.of("x")), plain.response.groups);
        assertNull(plain.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH));
    }

    @Test
    void theFlushHintReleasesTheHoldAndLaterWritesGoOutAtOnce() {
        for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
            for (byte[] type : List.of(PLAIN, EVENTS)) {
                served.response = new ReactiveStreamFixture.RecordingResponse(served.factory);
                served.serve((header, body) -> {
                    header.accept(type);
                    body.write(ascii("ab"));
                    body.write('c');
                    assertEquals(List.of(), served.response.groups);
                    assertFalse(served.response.isCommitted(), "held");
                    body.flush();
                    assertEquals(List.of(List.of("abc")), served.response.groups);
                    body.write(ascii("de"));
                    assertEquals(List.of(List.of("abc"), List.of("de")), served.response.groups);
                    body.flush();
                    body.flush();
                    assertEquals(2, served.response.groups.size(), "nothing to flush");
                });
                assertEquals("abcde", served.response.body());
                assertNull(served.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH));
            }
        }
    }

    /**
     * A stream that has nothing to say yet: its head goes out with the first
     * flush hint (as from the servlet proxy and from axum itself), not with its
     * first event.
     */
    @Test
    void aFlushHintBeforeTheFirstByteSendsTheHead() {
        for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
            served.serve((header, body) -> {
                header.accept(EVENTS);
                assertFalse(served.response.isCommitted());
                body.flush();
                assertTrue(served.response.isCommitted(), "the head is on its way");
                assertEquals(List.of(List.of()), served.response.groups);
                body.write(ascii("data: 1\n\n"));
                assertEquals(List.of(List.of(), List.of("data: 1\n\n")), served.response.groups);
            });
            assertEquals("data: 1\n\n", served.response.body());
        }
    }

    @Test
    void aHeldStreamIsReleasedPastTheChunkLimit() {
        for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
            served.serve((header, body) -> {
                header.accept(EVENTS);
                body.write(new byte[CHUNK]);
                assertFalse(served.response.isCommitted(), "at the limit: still held");
                body.write('x');
                assertEquals(List.of(List.of(CHUNK), List.of(1)), served.groupSizes());
            });
            assertEquals(CHUNK + 1, served.response.body().length());
        }
    }

    /** One buffer per 64 KiB of a write, each filled from the native array: no intermediate copy. */
    @Test
    void largeWritesAreSplitIntoChunksAndCopiedOnce() {
        byte[] big = new byte[4 * CHUNK + 100];
        new Random(7).nextBytes(big);
        for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
            served.maxBufferedResponse = 1024;
            served.serve((header, body) -> {
                header.accept(PLAIN);
                body.write(big, 0, big.length);
                body.write(big, 7, CHUNK);
                body.write(big, 0, 0);
                body.write(42);
            });
            assertEquals(List.of(CHUNK, CHUNK, CHUNK, CHUNK, 100, CHUNK, 1), served.factory.capacities);
            assertEquals(List.of(List.of(CHUNK), List.of(CHUNK), List.of(CHUNK), List.of(CHUNK), List.of(100),
                    List.of(CHUNK), List.of(1)), served.groupSizes());
            assertEquals(new String(big, StandardCharsets.ISO_8859_1)
                    + new String(big, 7, CHUNK, StandardCharsets.ISO_8859_1) + '*', served.response.body());
        }
    }

    @Test
    void aStatusWithoutABodyDropsTheBytes() {
        for (int status : new int[] {204, 304}) {
            for (ReactiveStreamFixture served : List.of(implicit(), explicit())) {
                served.serve((header, body) -> {
                    header.accept(header(status, "{\"content-type\":\"text/event-stream\"}"));
                    body.write(ascii("not allowed"));
                    body.write(new byte[2 * CHUNK]);
                    body.flush();
                    body.write('n');
                });
                assertEquals(List.of(), served.factory.capacities);
                assertEquals("", served.response.body());
                assertEquals(status, served.response.getStatusCode().value());
                assertNull(served.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH));
                assertEquals(status, served.events.get(0).status());
            }
        }
    }

    /**
     * Any sequence of writes and flush hints delivers the same bytes, in one buffer per group: of
     * at most one chunk, but for the first of an implicit stream (all that was held for a length).
     */
    @Test
    void generatedWritesArriveCompleteAndInOrder() {
        Random random = new Random(20261224);
        for (int round = 0; round < 60; round++) {
            byte[] source = new byte[random.nextInt(5 * CHUNK)];
            random.nextBytes(source);
            boolean implicit = random.nextBoolean();
            ReactiveStreamFixture served = implicit ? implicit() : explicit();
            served.maxBufferedResponse = 1 + random.nextInt(3 * CHUNK);
            byte[] type = random.nextBoolean() ? PLAIN : EVENTS;
            long held = implicit && type == PLAIN ? Math.max(CHUNK, served.maxBufferedResponse) : CHUNK;
            List<Integer> cuts = new ArrayList<>();
            for (int i = random.nextInt(12); i > 0; i--) {
                cuts.add(random.nextInt(source.length + 1));
            }
            Collections.sort(cuts);
            cuts.add(source.length);
            long flushes = random.nextLong();
            served.serve((header, body) -> {
                header.accept(type);
                int from = 0;
                for (int i = 0; i < cuts.size(); i++) {
                    body.write(source, from, cuts.get(i) - from);
                    from = cuts.get(i);
                    if ((flushes >>> i & 7) == 0) {
                        body.flush();
                    }
                }
            });
            assertEquals(new String(source, StandardCharsets.ISO_8859_1), served.response.body(), "round " + round);
            String length = served.response.getHeaders().getFirst(HttpHeaders.CONTENT_LENGTH);
            assertEquals(served.response.streamed ? null : String.valueOf(source.length), length);
            List<List<Integer>> groups = served.groupSizes();
            for (int i = 0; i < groups.size(); i++) {
                long most = i == 0 ? held : CHUNK;
                assertTrue(groups.get(i).size() <= 1
                        && groups.get(i).stream().allMatch(size -> size > 0 && size <= most),
                        "round " + round + ", group " + i + ": " + groups.get(i));
            }
        }
    }

    /**
     * A writer that has the groups before it writes them, as reactor-netty has
     * while the head of the response or an earlier group is on its way.
     */
    private static ReactiveStreamFixture.RecordingResponse writingLater(ReactiveStreamFixture served) {
        return new ReactiveStreamFixture.RecordingResponse(served.factory) {
            @Override
            protected Mono<Void> writeAndFlushWithInternal(
                    Publisher<? extends Publisher<? extends DataBuffer>> body) {
                return Flux.<Publisher<? extends DataBuffer>>from(body).collectList()
                        .flatMap(all -> super.writeAndFlushWithInternal(Flux.fromIterable(all)));
            }
        };
    }

    /** A filter around the groups of a stream. */
    private static ReactiveStreamFixture filtered(UnaryOperator<Flux<Publisher<? extends DataBuffer>>> filter) {
        ReactiveStreamFixture served = explicit();
        served.response = writingLater(served);
        served.decorator = response -> new ServerHttpResponseDecorator(response) {
            @Override
            public Mono<Void> writeAndFlushWith(Publisher<? extends Publisher<? extends DataBuffer>> body) {
                return super.writeAndFlushWith(filter.apply(Flux.from(body)));
            }
        };
        return served;
    }

    /**
     * What a filter let through reaches the client: `take(n)` cancels the body
     * as it passes the last event on, which is still to be written then.
     */
    @Test
    void theEventsAFilterTookBeforeItEndedTheStreamAreWritten() throws Exception {
        CompletableFuture<Integer> refusedAt = new CompletableFuture<>();
        ReactiveStreamFixture served = filtered(groups -> groups.take(2)).serve((header, body) -> {
            header.accept(EVENTS);
            for (int event = 1; event < 10; event++) {
                try {
                    body.write('0' + event);
                    body.flush();
                } catch (IOException ended) {
                    refusedAt.complete(event);
                    throw ended;
                }
            }
        });
        assertEquals(List.of(List.of("1"), List.of("2")), served.response.groups);
        assertEquals(2, refusedAt.get(10, TimeUnit.SECONDS), "the flush after the second event");
        assertEquals(List.of(200), served.events.stream().map(DispatchEvent::status).toList());
    }

    /** So do the events before a failure that a filter replaces with a last event of its own. */
    @Test
    void theEventsBeforeAFailureAFilterHandlesAreWritten() {
        DataBuffer bye = DefaultDataBufferFactory.sharedInstance.wrap(ascii("bye"));
        ReactiveStreamFixture served = filtered(groups ->
                groups.onErrorResume(failed -> Flux.just(Mono.just(bye)))).serve((header, body) -> {
            header.accept(EVENTS);
            body.write('1');
            body.flush();
            body.write('2');
            throw new VesperaStreamAbortedException("response body stream error");
        });
        assertEquals(List.of(List.of("1"), List.of("2"), List.of("bye")), served.response.groups);
        assertEquals(List.of(200), served.events.stream().map(DispatchEvent::status).toList());
    }

    /** A group that a filter drops without looking into it does not keep its buffer (see {@code serve}). */
    @Test
    void aGroupAFilterDropsIsReleased() {
        ReactiveStreamFixture served = filtered(groups -> groups.skip(1)).serve((header, body) -> {
            header.accept(EVENTS);
            body.write('1');
            body.flush();
            body.write('2');
        });
        assertEquals(List.of(List.of("2")), served.response.groups);
        assertEquals(2, served.factory.allocated.size());
    }

    /**
     * Once the client is gone the next write and the next flush fail, whether
     * the body is still held, streaming, or not even allowed: that is how Rust
     * learns to stop.
     */
    @Test
    void aCancelledStreamFailsItsNextWriteAndFlush() throws Exception {
        record Phase(int status, boolean flushFirst) {}
        for (Phase phase : List.of(new Phase(200, false), new Phase(200, true), new Phase(204, false))) {
            ReactiveStreamFixture served = explicit();
            CountDownLatch waiting = new CountDownLatch(1);
            CountDownLatch gone = new CountDownLatch(1);
            CountDownLatch ended = new CountDownLatch(1);
            AtomicReference<Throwable> wrong = new AtomicReference<>();
            try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
                Disposable client = served.handler(streaming, (header, body) -> {
                    try {
                        header.accept(header(phase.status, "{\"content-type\":\"text/event-stream\"}"));
                        body.write('a');
                        if (phase.flushFirst) {
                            body.flush();
                        }
                        waiting.countDown();
                        gone.await();
                        assertThrows(IOException.class, () -> body.write('b'));
                        assertThrows(IOException.class, () -> body.write(new byte[0]));
                        assertThrows(IOException.class, body::flush);
                    } catch (Throwable failure) {
                        wrong.set(failure);
                    } finally {
                        ended.countDown();
                    }
                    throw new IOException("the write failed");
                }).handle(served.exchange()).subscribe();
                assertTrue(waiting.await(10, TimeUnit.SECONDS));
                client.dispose();
                gone.countDown();
                assertTrue(ended.await(10, TimeUnit.SECONDS));
                assertNull(wrong.get(), () -> phase + ": " + wrong.get());
                awaitFree(streaming);
            }
            assertEquals(List.of(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST),
                    served.events.stream().map(DispatchEvent::status).toList(), phase.toString());
        }
    }

    /**
     * The native side clears whatever a callback throws and reports a plain
     * abort: an Error of the header callback is the failure all the same, seen
     * by the streaming thread.
     */
    @Test
    void anErrorInTheHeaderCallbackIsTheFailureNotTheAbortThatHidIt() throws Exception {
        LinkageError fatal = new LinkageError("injected");
        List<Throwable> uncaught = new CopyOnWriteArrayList<>();
        ReactiveStreamFixture served = explicit();
        served.response = new ReactiveStreamFixture.RecordingResponse(served.factory) {
            @Override
            public boolean setStatusCode(HttpStatusCode status) {
                if (status.value() == 200) {
                    throw fatal;
                }
                return super.setStatusCode(status);
            }
        };
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(
                1, 0, TimeUnit.SECONDS.toNanos(30), task -> {
                    Thread thread = new Thread(task);
                    thread.setUncaughtExceptionHandler((ignored, failure) -> uncaught.add(failure));
                    return thread;
                })) {
            served.handler(streaming, (header, body) -> {
                try {
                    header.accept(EVENTS);
                } catch (Throwable clearedByTheNativeSide) {
                    throw new VesperaStreamAbortedException("response body stream error");
                }
            }).handle(served.exchange()).block(Duration.ofSeconds(10));
            awaitFree(streaming);
        }
        assertEquals(500, served.response.getStatusCode().value());
        assertEquals(ProxyErrors.GENERIC_FAILURE, served.response.body());
        assertEquals(List.of(500), served.events.stream().map(DispatchEvent::status).toList());
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        while (uncaught.isEmpty() && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(2);
        }
        assertEquals(List.of(fatal), uncaught);
    }

    /** A client that reads: every group is written as it comes. */
    private static ReactiveStreamFixture.RecordingResponse reading(ReactiveStreamFixture served) {
        return new ReactiveStreamFixture.RecordingResponse(served.factory);
    }

    /** A client that stopped reading: reactor-netty keeps up to 32 groups queued, none is subscribed. */
    private static ReactiveStreamFixture.RecordingResponse stalled(ReactiveStreamFixture served) {
        return new ReactiveStreamFixture.RecordingResponse(served.factory) {
            @Override
            protected Mono<Void> writeAndFlushWithInternal(
                    Publisher<? extends Publisher<? extends DataBuffer>> body) {
                return Flux.concat(Flux.just(Flux.<DataBuffer>never()), body).concatMap(group -> group, 32).then();
            }
        };
    }

    /**
     * The client leaves right before any one of the native side's calls: that
     * call and every later one do nothing or fail, no buffer stays alive, the
     * exchange is reported once and the streaming thread is free again.
     */
    @Test
    void aClientLeavingAtAnyPointOfTheStreamLeaksNothing() throws Exception {
        interface Call {
            void run(java.util.function.Consumer<byte[]> header, java.io.OutputStream body) throws IOException;
        }
        List<Call> calls = List.of(
                (header, body) -> header.accept(EVENTS),
                (header, body) -> body.write(new byte[10]),
                (header, body) -> body.write(new byte[20]),
                (header, body) -> body.flush(),
                (header, body) -> body.write(new byte[30]),
                (header, body) -> body.flush(),
                (header, body) -> body.write(new byte[2 * CHUNK + 1]),
                (header, body) -> body.write('x'),
                (header, body) -> body.flush());
        for (boolean reads : new boolean[] {true, false}) {
            for (boolean asked : new boolean[] {true, false}) {
                for (int leaveAt = 0; leaveAt <= calls.size(); leaveAt++) {
                    String what = "leaves at call " + leaveAt + ", reads " + reads + ", asked for a stream " + asked;
                    ReactiveStreamFixture served = asked ? explicit() : implicit();
                    served.response = reads ? reading(served) : stalled(served);
                    AtomicReference<Disposable> client = new AtomicReference<>();
                    CountDownLatch subscribed = new CountDownLatch(1);
                    AtomicReference<Integer> failedAt = new AtomicReference<>();
                    int leave = leaveAt;
                    try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
                        client.set(served.handler(streaming, (header, body) -> {
                            await(subscribed);
                            for (int i = 0; i < calls.size(); i++) {
                                if (i == leave) {
                                    client.get().dispose();
                                }
                                try {
                                    calls.get(i).run(header, body);
                                } catch (IOException gone) {
                                    failedAt.compareAndSet(null, i);
                                }
                            }
                            if (leave == calls.size()) {
                                client.get().dispose();
                            }
                            if (failedAt.get() != null) {
                                throw new VesperaStreamAbortedException("response body stream error");
                            }
                        }).handle(served.exchange()).subscribe(ignored -> { }, failure -> { }));
                        subscribed.countDown();
                        awaitFree(streaming);
                    }
                    assertEquals(leaveAt == calls.size() ? null : Integer.valueOf(Math.max(1, leaveAt)),
                            failedAt.get(), what);
                    assertEquals(0, served.factory.live(), what + ": live of " + served.factory.allocated.size());
                    assertEquals(List.of(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST),
                            served.events.stream().map(DispatchEvent::status).toList(), what);
                }
            }
        }
    }

    /** The same from another thread, at whatever point the native side has reached. */
    @Test
    void aClientLeavingWhileTheStreamRunsLeaksNothing() throws Exception {
        // Two threads per round: on a busy machine the time runs out first.
        long until = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
        for (int round = 0; round < 40 || round < 400 && System.nanoTime() < until; round++) {
            ReactiveStreamFixture served = round % 2 == 0 ? explicit() : implicit();
            served.response = round % 4 < 2 ? reading(served) : stalled(served);
            CountDownLatch running = new CountDownLatch(1);
            try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
                Disposable client = served.handler(streaming, (header, body) -> {
                    running.countDown();
                    header.accept(EVENTS);
                    for (int i = 0; ; i++) {
                        body.write(new byte[16]);
                        if (i % 3 == 0) {
                            body.flush();
                        }
                    }
                }).handle(served.exchange()).subscribe(ignored -> { }, failure -> { });
                assertTrue(running.await(10, TimeUnit.SECONDS));
                long leaves = System.nanoTime() + round * 37 % 400 * 800;
                while (System.nanoTime() < leaves) {
                    Thread.onSpinWait();
                }
                client.dispose();
                awaitFree(streaming);
            }
            assertEquals(0, served.factory.live(), "round " + round + ": of " + served.factory.allocated.size());
            assertEquals(List.of(VesperaReactiveProxyHandler.CLIENT_CLOSED_REQUEST),
                    served.events.stream().map(DispatchEvent::status).toList(), "round " + round);
        }
    }

    private static void await(CountDownLatch latch) throws IOException {
        try {
            assertTrue(latch.await(10, TimeUnit.SECONDS));
        } catch (InterruptedException interrupted) {
            throw new IOException(interrupted);
        }
    }

    private static void awaitFree(VesperaStreamingExecutor streaming) throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
        while (streaming.inUse() != 0 && System.nanoTime() < deadline) {
            TimeUnit.MILLISECONDS.sleep(2);
        }
        assertEquals(0, streaming.inUse(), "the streaming thread is free again");
    }

    /**
     * A response decorator that answers something else and never reads the body
     * ends the exchange; the native stream must not hold its thread for good.
     */
    @Test
    void aResponseThatNeverTakesTheBodyEndsTheStream() throws Exception {
        ReactiveStreamFixture served = explicit();
        served.decorator = response -> new ServerHttpResponseDecorator(response) {
            @Override
            public Mono<Void> writeAndFlushWith(Publisher<? extends Publisher<? extends DataBuffer>> body) {
                return setComplete();
            }
        };
        CountDownLatch refused = new CountDownLatch(1);
        try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(1, 0)) {
            served.handler(streaming, (header, body) -> {
                header.accept(EVENTS);
                body.write('a');
                try {
                    while (true) {
                        body.flush();
                    }
                } catch (IOException ended) {
                    refused.countDown();
                    throw ended;
                }
            }).handle(served.exchange()).block(Duration.ofSeconds(10));
            assertTrue(refused.await(10, TimeUnit.SECONDS));
            awaitFree(streaming);
        }
        assertEquals(List.of(200), served.events.stream().map(DispatchEvent::status).toList());
        assertEquals("", served.response.body());
    }

    /**
     * The client leaves while the pool drops its queued stream (no thread could
     * start): an implicit GET is not dispatched buffered for nobody.
     */
    @Test
    void aRefusedStreamIsNotDispatchedForAClientThatLeft() {
        for (boolean left : new boolean[] {false, true}) {
            ReactiveTestSupport.FakeTransport transport = new ReactiveTestSupport.FakeTransport();
            try (VesperaStreamingExecutor streaming = new VesperaStreamingExecutor(
                    1, 0, TimeUnit.SECONDS.toNanos(30), task -> {
                        throw new OutOfMemoryError("unable to create native thread");
                    })) {
                VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                        new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1024, 1024, null, List.of(), null,
                        streaming);
                // An exchange that runs: its request body never arrives.
                ReactiveProxyCall call = (ReactiveProxyCall) handler.handle(MockServerWebExchange.from(
                        MockServerHttpRequest.post("/items").body(Flux.never())));
                Disposable client = call.subscribe();
                VesperaStreamingExecutor.Reservation slot = streaming.tryReserve();
                slot.execute(() -> {});
                assertTrue(slot.wasRejected());
                ReactiveStreamBody stream = new ReactiveStreamBody(call, slot, new byte[8], true, 1024);
                call.streaming(stream);
                if (left) {
                    client.dispose();
                }
                stream.run();
                assertEquals(left ? 0 : 1, transport.requests.size());
                client.dispose();
            }
        }
    }

    /** The body is one native stream: a decorator that subscribes it again gets an error, not half of it. */
    @Test
    void theBodyIsReadOnce() {
        ReactiveStreamFixture served = explicit();
        AtomicReference<Throwable> second = new AtomicReference<>();
        served.decorator = response -> new ServerHttpResponseDecorator(response) {
            @Override
            public Mono<Void> writeAndFlushWith(Publisher<? extends Publisher<? extends DataBuffer>> body) {
                return super.writeAndFlushWith(body)
                        .then(Flux.from(body).then().onErrorResume(refused -> {
                            second.set(refused);
                            return Mono.empty();
                        }));
            }
        };
        served.serve((header, body) -> {
            header.accept(EVENTS);
            body.write('a');
        });
        assertEquals("a", served.response.body());
        assertTrue(second.get() instanceof IllegalStateException, String.valueOf(second.get()));
    }

    /**
     * A thread whose interrupt flag is set (application code on the pool
     * thread: an observer, a header callback) still waits for the client
     * instead of spinning, loses no data, and gets its flag back.
     */
    @Test
    void aStrayInterruptNeitherSpinsNorEndsTheStream() throws Exception {
        CountDownLatch slowClient = new CountDownLatch(1);
        ReactiveStreamFixture served = explicit();
        served.response = new ReactiveStreamFixture.RecordingResponse(served.factory) {
            @Override
            protected Mono<Void> writeAndFlushWithInternal(
                    Publisher<? extends Publisher<? extends DataBuffer>> body) {
                // Demand for the groups after the first arrives only when the client reads on.
                return super.writeAndFlushWithInternal(Flux.from(body).concatMap(this::readLater, 1));
            }

            private Mono<Publisher<? extends DataBuffer>> readLater(Publisher<? extends DataBuffer> group) {
                return groups.isEmpty() ? Mono.just(group)
                        : Mono.<Publisher<? extends DataBuffer>>fromCallable(() -> {
                            slowClient.await();
                            return group;
                        }).subscribeOn(Schedulers.boundedElastic());
            }
        };
        AtomicReference<Long> cpuNanos = new AtomicReference<>();
        AtomicReference<Boolean> flagKept = new AtomicReference<>();
        Thread reader = new Thread(() -> {
            try {
                TimeUnit.MILLISECONDS.sleep(400);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            slowClient.countDown();
        });
        served.serve((header, body) -> {
            header.accept(EVENTS);
            body.write('0');
            body.flush();
            reader.start();
            Thread.currentThread().interrupt();
            long before = ManagementFactory.getThreadMXBean().getCurrentThreadCpuTime();
            for (int i = 1; i < 6; i++) {
                body.write('0' + i);
            }
            cpuNanos.set(ManagementFactory.getThreadMXBean().getCurrentThreadCpuTime() - before);
            flagKept.set(Thread.interrupted());
        });
        reader.join();
        assertEquals("012345", served.response.body());
        assertTrue(flagKept.get(), "the interrupt is not swallowed");
        assertTrue(cpuNanos.get() < TimeUnit.MILLISECONDS.toNanos(200),
                "waited about 400 ms on " + TimeUnit.NANOSECONDS.toMillis(cpuNanos.get()) + " ms of CPU");
    }
}
