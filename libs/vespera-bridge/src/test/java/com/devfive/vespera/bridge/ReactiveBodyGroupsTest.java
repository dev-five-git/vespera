package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;

import io.netty.buffer.PooledByteBufAllocator;
import java.util.concurrent.BrokenBarrierException;
import java.util.concurrent.CyclicBarrier;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.core.io.buffer.DefaultDataBufferFactory;
import org.springframework.core.io.buffer.NettyDataBuffer;
import org.springframework.core.io.buffer.NettyDataBufferFactory;
import reactor.core.CoreSubscriber;
import reactor.core.publisher.Flux;

/** The one buffer of a flush group: written once, released once, whoever asks for it at the same time. */
class ReactiveBodyGroupsTest {
    private final NettyDataBufferFactory buffers = new NettyDataBufferFactory(PooledByteBufAllocator.DEFAULT);

    /** Counts the signals of a group; releases what it is handed. */
    private static class Writer implements Subscriber<DataBuffer> {
        final AtomicInteger written = new AtomicInteger();
        final AtomicInteger completed = new AtomicInteger();
        /** Whether a signal came while another was being given, or one after the last. */
        volatile boolean broken;
        private final AtomicInteger inside = new AtomicInteger();
        Subscription group;

        @Override
        public void onSubscribe(Subscription subscription) {
            group = subscription;
        }

        @Override
        public void onNext(DataBuffer buffer) {
            enter();
            written.incrementAndGet();
            DataBufferUtils.release(buffer);
            inside.decrementAndGet();
        }

        @Override
        public void onError(Throwable failure) {
            throw new AssertionError(failure);
        }

        @Override
        public void onComplete() {
            enter();
            completed.incrementAndGet();
            inside.decrementAndGet();
        }

        private void enter() {
            if (inside.getAndIncrement() != 0 || completed.get() != 0) {
                broken = true;
            }
        }
    }

    private NettyDataBuffer buffer() {
        NettyDataBuffer buffer = buffers.allocateBuffer(8);
        buffer.write((byte) 1);
        return buffer;
    }

    /**
     * reactor-netty asks for more from the event loop while the streaming thread
     * subscribes the next group and passes the demand there is on to it: both
     * requests may reach the group at once. When both were answered, a stream of
     * events lost one of them or stopped for good, once in a million responses.
     */
    @Test
    void aGroupAnswersOneOfTwoRequestsMadeAtOnce() throws Exception {
        int rounds = 60_000;
        CyclicBarrier start = new CyclicBarrier(2);
        Subscription[] shared = new Subscription[1];
        Thread loop = new Thread(() -> {
            try {
                for (int round = 0; round < rounds; round++) {
                    start.await();
                    shared[0].request(1);
                    start.await();
                }
            } catch (InterruptedException | BrokenBarrierException stopped) {
                Thread.currentThread().interrupt();
            }
        });
        loop.setDaemon(true);
        loop.start();
        try {
            for (int round = 0; round < rounds; round++) {
                Writer writer = new Writer();
                NettyDataBuffer buffer = buffer();
                new ReactiveBodyGroups().group(buffer).subscribe(writer);
                shared[0] = writer.group;
                start.await();
                writer.group.request(1);
                start.await();
                assertEquals("1 1 false 0", writer.written + " " + writer.completed + " " + writer.broken
                        + " " + buffer.getNativeBuffer().refCnt(), "round " + round);
            }
        } finally {
            loop.interrupt();
        }
    }

    /**
     * A subscriber that asks while it takes the subscription is answered when it
     * has returned: until then another thread may still be asking too.
     */
    @Test
    void aRequestMadeWhileTheSubscriptionIsTakenIsAnsweredAfterIt() {
        NettyDataBuffer buffer = buffer();
        Writer writer = new Writer() {
            @Override
            public void onSubscribe(Subscription subscription) {
                super.onSubscribe(subscription);
                subscription.request(1);
                subscription.request(1);
                assertEquals("0 0", written + " " + completed);
            }
        };
        new ReactiveBodyGroups().group(buffer).subscribe(writer);
        assertEquals("1 1 false 0", writer.written + " " + writer.completed + " " + writer.broken
                + " " + buffer.getNativeBuffer().refCnt());

        NettyDataBuffer unwanted = buffer();
        Writer leaving = new Writer() {
            @Override
            public void onSubscribe(Subscription subscription) {
                subscription.request(1);
                subscription.cancel();
            }
        };
        new ReactiveBodyGroups().group(unwanted).subscribe(leaving);
        assertEquals("0 0 0", leaving.written + " " + leaving.completed + " " + unwanted.getNativeBuffer().refCnt());
    }

    /**
     * What reactor-netty does with a group: a flush marker is appended, and the
     * event loop asks while the streaming thread subscribes. With
     * {@code Mono.just(buffer)} as the group, {@code Flux.concat} loses the
     * request of one of them about once in 4000 rounds of this test: the marker
     * is never written and the stream stands still.
     */
    @Test
    void theMarkerBehindAGroupIsWrittenWhenTwoThreadsAskAtOnce() throws Exception {
        int rounds = 200_000;
        AtomicReference<Subscription> handed = new AtomicReference<>();
        AtomicInteger asked = new AtomicInteger();
        Thread loop = new Thread(() -> {
            while (!Thread.currentThread().isInterrupted()) {
                Subscription subscription = handed.getAndSet(null);
                if (subscription == null) {
                    Thread.onSpinWait();
                    continue;
                }
                subscription.request(1);
                asked.incrementAndGet();
            }
        });
        loop.setDaemon(true);
        loop.start();
        try {
            for (int round = 1; round <= rounds; round++) {
                int delay = round % 32;
                StringBuffer written = new StringBuffer();
                Publisher<DataBuffer> group = new ReactiveBodyGroups()
                        .group(DefaultDataBufferFactory.sharedInstance.wrap(new byte[1]));
                Flux.<Object>concat(group, Flux.just("marker")).subscribe(new CoreSubscriber<>() {
                    @Override
                    public void onSubscribe(Subscription subscription) {
                        handed.set(subscription);
                        for (int i = 0; i < delay; i++) {
                            Thread.onSpinWait();
                        }
                        subscription.request(5);
                    }

                    @Override
                    public void onNext(Object message) {
                        written.append(message instanceof DataBuffer ? "buffer " : message + " ");
                    }

                    @Override
                    public void onError(Throwable failure) {
                        written.append(failure);
                    }

                    @Override
                    public void onComplete() {
                        written.append("end");
                    }
                });
                while (asked.get() != round) {
                    Thread.onSpinWait();
                }
                assertEquals("buffer marker end", written.toString(), "round " + round);
            }
        } finally {
            loop.interrupt();
        }
    }

    /** A group cancelled or closed while it is asked for is written or released, never both and never neither. */
    @Test
    void aBufferIsReleasedOnceWhenTheExchangeEndsDuringTheRequest() throws Exception {
        int rounds = 30_000;
        CyclicBarrier start = new CyclicBarrier(2);
        Runnable[] end = new Runnable[1];
        Thread loop = new Thread(() -> {
            try {
                while (true) {
                    start.await();
                    end[0].run();
                    start.await();
                }
            } catch (InterruptedException | BrokenBarrierException stopped) {
                Thread.currentThread().interrupt();
            }
        });
        loop.setDaemon(true);
        loop.start();
        try {
            for (int round = 0; round < rounds; round++) {
                Writer writer = new Writer();
                NettyDataBuffer buffer = buffer();
                ReactiveBodyGroups groups = new ReactiveBodyGroups();
                Publisher<DataBuffer> group = groups.group(buffer);
                boolean cancels = round % 2 == 0;
                if (cancels) {
                    group.subscribe(writer);
                    end[0] = writer.group::cancel;
                    start.await();
                } else {
                    end[0] = groups::close;
                    start.await();
                    group.subscribe(writer);
                }
                if (writer.group != null) {
                    writer.group.request(1);
                }
                start.await();
                assertFalse(writer.broken, "round " + round);
                assertEquals(0, buffer.getNativeBuffer().refCnt(), "round " + round);
                if (!cancels && writer.group != null) {
                    // Nobody cancelled: a group that was subscribed completes, with its buffer or without.
                    assertEquals(1, writer.completed.get(), "round " + round);
                }
            }
        } finally {
            loop.interrupt();
        }
    }

    /** A request made from inside the answer to the first, and any later one, asks for nothing. */
    @Test
    void laterRequestsOfAGroupAreNotAnswered() {
        Writer writer = new Writer() {
            @Override
            public void onNext(DataBuffer buffer) {
                super.onNext(buffer);
                group.request(1);
            }
        };
        new ReactiveBodyGroups().group(buffer()).subscribe(writer);
        writer.group.request(5);
        writer.group.request(1);
        writer.group.cancel();
        assertEquals("1 1 false", writer.written + " " + writer.completed + " " + writer.broken);
    }
}
