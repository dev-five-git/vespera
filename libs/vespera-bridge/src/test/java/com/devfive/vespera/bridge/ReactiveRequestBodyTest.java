package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.netty.buffer.ByteBuf;
import io.netty.buffer.UnpooledByteBufAllocator;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.concurrent.CyclicBarrier;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferLimitException;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import org.springframework.web.server.ResponseStatusException;
import reactor.core.publisher.Flux;
import reactor.util.context.Context;

/**
 * {@link ReactiveRequestBody} as the subscriber of a request body: the bytes
 * and the limit of {@code DataBufferUtils.join} (the previous implementation,
 * used as the oracle), and every reference-counted buffer released exactly
 * once, whichever signal the read is cancelled at.
 */
class ReactiveRequestBodyTest {

    private static final NettyDataBufferFactory FACTORY =
            new NettyDataBufferFactory(UnpooledByteBufAllocator.DEFAULT);

    /** Netty throws when a buffer is released twice, so 0 means exactly once. */
    private static void assertReleased(List<ByteBuf> buffers, String when) {
        for (ByteBuf buffer : buffers) {
            assertEquals(0, buffer.refCnt(), when);
        }
    }

    private static List<ByteBuf> buffers(byte[] body, List<Integer> sizes) {
        List<ByteBuf> buffers = new ArrayList<>();
        int at = 0;
        for (int size : sizes) {
            buffers.add(UnpooledByteBufAllocator.DEFAULT.heapBuffer(Math.max(1, size)).writeBytes(body, at, size));
            at += size;
        }
        return buffers;
    }

    private static Flux<DataBuffer> body(List<ByteBuf> buffers) {
        return Flux.fromIterable(buffers).map(FACTORY::wrap);
    }

    /** Records what the reader is told. */
    private static final class Outcome implements ReactiveRequestBody.Reader {
        ReactiveRequestBody read;
        Throwable failure;
        int signals;

        @Override
        public void bodyRead(ReactiveRequestBody body) {
            read = body;
            signals++;
        }

        @Override
        public void bodyFailed(Throwable failed) {
            failure = failed;
            signals++;
        }

        @Override
        public Context currentContext() {
            return Context.empty();
        }
    }

    private static final class Steps implements Subscription {
        long requested;
        boolean cancelled;

        @Override
        public void request(long n) {
            requested += n;
        }

        @Override
        public void cancel() {
            cancelled = true;
        }
    }

    @Test
    void collectsWhatJoinDoes() {
        Random random = new Random(20261224);
        int refused = 0;
        for (int round = 0; round < 2_000; round++) {
            List<Integer> sizes = new ArrayList<>();
            int total = 0;
            for (int i = random.nextInt(7); i > 0; i--) {
                int size = random.nextInt(4) == 0 ? 0 : random.nextInt(40);
                sizes.add(size);
                total += size;
            }
            byte[] sent = new byte[total];
            random.nextBytes(sent);
            int limit = 1 + random.nextInt(120);

            byte[] joined = null;
            List<ByteBuf> forJoin = buffers(sent, sizes);
            try {
                DataBuffer whole = DataBufferUtils.join(body(forJoin), limit).block();
                joined = new byte[whole == null ? 0 : whole.readableByteCount()];
                if (whole != null) {
                    whole.read(joined);
                    DataBufferUtils.release(whole);
                }
            } catch (DataBufferLimitException tooLarge) {
                refused++;
            }

            // Only what it received is its to release.
            List<ByteBuf> all = buffers(sent, sizes);
            List<ByteBuf> forUs = new ArrayList<>();
            Outcome outcome = new Outcome();
            // A cap above the frame bound is clamped to it: the same limit either way.
            boolean byFrame = random.nextBoolean();
            Flux.range(0, sizes.size()).map(i -> {
                forUs.add(all.get(i));
                return (DataBuffer) FACTORY.wrap(all.get(i));
            }).subscribe(new ReactiveRequestBody(
                    outcome, -1, byFrame ? 1_000 : limit, byFrame ? limit : 1_000));
            assertEquals(1, outcome.signals);
            if (joined == null) {
                ResponseStatusException rejected = (ResponseStatusException) outcome.failure;
                assertEquals(413, rejected.getStatusCode().value());
                assertTrue(rejected.getReason().contains(byFrame
                        ? "built-in " + limit + "-byte bound" : "max-buffered-request-bytes=" + limit),
                        rejected.getReason());
            } else {
                assertNull(outcome.failure);
                assertEquals(joined.length, outcome.read.length());
                byte[] wire = new byte[joined.length + 5];
                outcome.read.writeTo(wire, 3);
                byte[] copied = new byte[joined.length];
                System.arraycopy(wire, 3, copied, 0, copied.length);
                assertArrayEquals(joined, copied, "round " + round);
                outcome.read.release();
            }
            assertReleased(forUs, "round " + round + " of " + sizes + " limit " + limit);
        }
        assertTrue(refused > 100, "the limit was exercised: " + refused);
    }

    /** Whichever signal the cancel comes after, and whatever still arrives after it. */
    @Test
    void aReadCancelledAtAnySignalReleasesEveryBufferOnce() {
        // 0: before onSubscribe, 1: after it, then after each of the 3 buffers, then after the end.
        for (int cancelAt = 0; cancelAt <= 5; cancelAt++) {
            for (Throwable ending : new Throwable[] {null, new IOException("reset")}) {
                List<ByteBuf> buffers = buffers(new byte[30], List.of(10, 10, 10));
                Outcome outcome = new Outcome();
                ReactiveRequestBody reading = new ReactiveRequestBody(outcome, 30, 1_000, 1_000);
                Steps upstream = new Steps();
                if (cancelAt == 0) {
                    reading.cancel();
                }
                reading.onSubscribe(upstream);
                assertEquals(cancelAt == 0 ? 0 : Long.MAX_VALUE, upstream.requested);
                if (cancelAt == 1) {
                    reading.cancel();
                }
                for (int i = 0; i < 3; i++) {
                    reading.onNext(FACTORY.wrap(buffers.get(i)));
                    if (cancelAt == 2 + i) {
                        reading.cancel();
                    }
                }
                if (ending == null) {
                    reading.onComplete();
                } else {
                    reading.onError(ending);
                }
                String when = "cancelled after signal " + cancelAt + ", then " + ending;
                if (cancelAt == 5) {
                    assertEquals(1, outcome.signals, when);
                    assertSame(ending, outcome.failure, when);
                    assertFalse(upstream.cancelled, "it ended on its own");
                    reading.cancel();
                } else {
                    assertEquals(0, outcome.signals, when);
                    assertTrue(upstream.cancelled, when);
                }
                assertReleased(buffers, when);
                reading.cancel();
                reading.release();
            }
        }
    }

    /** The client goes away on one thread while the body arrives on another. */
    @Test
    void aCancelRacingTheReadLeaksNothing() throws Exception {
        // A thread per round: on a busy machine the time runs out first.
        long until = System.nanoTime() + TimeUnit.SECONDS.toNanos(3);
        for (int round = 0; round < 200 || round < 3_000 && System.nanoTime() < until; round++) {
            List<ByteBuf> buffers = buffers(new byte[8], List.of(2, 2, 2, 2));
            Outcome outcome = new Outcome();
            ReactiveRequestBody reading = new ReactiveRequestBody(outcome, 8, 1_000, 1_000);
            reading.onSubscribe(new Steps());
            CyclicBarrier start = new CyclicBarrier(2);
            Thread client = new Thread(() -> {
                try {
                    start.await();
                } catch (Exception broken) {
                    throw new IllegalStateException(broken);
                }
                reading.cancel();
            });
            client.start();
            start.await();
            buffers.forEach(buffer -> reading.onNext(FACTORY.wrap(buffer)));
            reading.onComplete();
            if (outcome.read != null) {
                try {
                    outcome.read.writeTo(new byte[8], 0);
                } catch (IllegalStateException released) {
                    assertEquals("the request body was released before it was encoded", released.getMessage());
                } finally {
                    outcome.read.release();
                }
            }
            client.join();
            assertReleased(buffers, "round " + round);
        }
    }

    /** An operator between the server and the proxy that drops buffers on a cancel hands them to the discard hook. */
    @Test
    void buffersAnOperatorStillHoldsAreReleasedWithTheCancel() {
        List<ByteBuf> buffers = buffers(new byte[8], List.of(2, 2, 2, 2));
        Outcome outcome = new Outcome();
        ReactiveRequestBody reading = new ReactiveRequestBody(outcome, 8, 1_000, 1_000);
        // Two buffers collected, two still queued in the operator when the client leaves.
        reactor.core.publisher.Sinks.Many<DataBuffer> client =
                reactor.core.publisher.Sinks.many().unicast().onBackpressureBuffer();
        client.asFlux().bufferUntil(buffer -> buffer.readableByteCount() == 0).flatMapIterable(all -> all)
                .subscribe(reading);
        buffers.forEach(buffer -> client.tryEmitNext(FACTORY.wrap(buffer)));
        assertEquals(0, reading.length(), "held by the operator");
        reading.cancel();
        assertReleased(buffers, "discarded by bufferUntil");
        assertEquals(0, outcome.signals);
    }

    @Test
    void anEmptyBodyIsReadWithoutABuffer() {
        List<ByteBuf> buffers = buffers(new byte[0], List.of(0, 0));
        Outcome outcome = new Outcome();
        body(buffers).subscribe(new ReactiveRequestBody(outcome, -1, 0, 1_000));
        assertNotNull(outcome.read);
        assertEquals(0, outcome.read.length());
        outcome.read.writeTo(new byte[0], 0);
        assertEquals(0, outcome.read.toBytes().length);
        assertReleased(buffers, "empty buffers are not kept");
    }
}
