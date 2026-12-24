package com.devfive.vespera.bridge;

import java.util.ArrayDeque;
import java.util.concurrent.atomic.AtomicInteger;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import reactor.core.publisher.Operators;

/**
 * The flush groups of one streamed WebFlux response body
 * ({@code ServerHttpResponse.writeAndFlushWith}): one group per body buffer.
 * A plain {@code Mono.just(buffer)} per group loses buffers, and now and then
 * a whole stream.
 *
 * <p><strong>Buffers.</strong> The server writes groups through
 * {@code Flux.from(groups).concatMap(group -> group, 32)} (reactor-netty's
 * {@code sendGroups}), so up to 32 groups wait in that operator's queue behind
 * a client that reads slowly. When the client disconnects, or the Rust body
 * fails once the response is committed, the operator discards its queue: the
 * discard hook is handed the <em>publishers</em>, not the buffers inside them,
 * and each queued buffer (a pooled Netty buffer on a real server, direct
 * memory) is dropped without being released.
 *
 * <p>Here every group stays registered until it is subscribed.
 * {@link #close()} (called when the exchange ended, whether it was written,
 * failed or was cancelled) releases the buffers of the groups nobody
 * subscribed, and a group created after that releases its buffer at once.
 * Not when the writer cancels the group stream: a {@code take(n)} cancels as
 * it passes the last group on, which is then still to be written. A subscribed
 * group hands its buffer over with its one answer, or releases it when it is
 * cancelled before that, so each buffer is released exactly once on every path.
 *
 * <p><strong>Requests.</strong> Two threads ask a group at once: the streaming
 * thread subscribes it and passes on the demand there is, while the event loop,
 * which has just written the group before, asks for more. {@code sendGroups}
 * appends a flush marker to each group with {@code Flux.concat}, and that
 * operator loses the request of the one thread when the other one's request is
 * answered to the end meanwhile (reactor-core 3.7 to 3.9,
 * {@code FluxConcatArray.addCapAndGetSubscription}: it adds to the demand of
 * the marker and asks the group). The marker is then never written, and the
 * stream stops for good: once in some ten million events of a server under
 * load. So a request that arrives while the subscriber takes the subscription
 * is only noted, and answered by the subscribing thread when its subscriber has
 * returned: nothing is answered while two threads ask.
 */
final class ReactiveBodyGroups {
    /** The groups nobody subscribed yet, oldest first, and older ones not cleared away yet. */
    private final ArrayDeque<Group> waiting = new ArrayDeque<>(3);
    private boolean closed;

    /** The flush group of {@code buffer}; takes over its release. */
    Publisher<DataBuffer> group(DataBuffer buffer) {
        Group group = new Group(buffer);
        synchronized (this) {
            if (!closed) {
                // The writer subscribes groups in order: the ones it took are the first.
                Group oldest;
                while ((oldest = waiting.peekFirst()) != null && oldest.get() != Group.WAITING) {
                    waiting.pollFirst();
                }
                waiting.addLast(group);
                return group;
            }
        }
        // The write already ended (a buffer emitted while the cancel was on its way).
        group.discard();
        return group;
    }

    /** Nobody subscribes a group any more: release every buffer nobody took. Idempotent. */
    void close() {
        while (true) {
            Group abandoned;
            synchronized (this) {
                closed = true;
                abandoned = waiting.pollFirst();
            }
            if (abandoned == null) {
                return;
            }
            abandoned.discard();
        }
    }

    /** Groups created and not yet subscribed (tests). */
    int waiting() {
        synchronized (this) {
            return (int) waiting.stream().filter(group -> group.get() == Group.WAITING).count();
        }
    }

    /** One buffer, and its own subscription. The value is its state, which only ever grows. */
    private static final class Group extends AtomicInteger implements Publisher<DataBuffer>, Subscription {
        private static final long serialVersionUID = 1L;

        /** Not subscribed: {@link #close()} releases the buffer. */
        static final int WAITING = 0;
        /** The subscriber is taking the subscription. */
        private static final int SUBSCRIBING = 1;
        /** Asked for meanwhile: the subscribing thread answers. */
        private static final int REQUESTED = 2;
        /** The subscriber has the subscription: whoever asks first answers. */
        private static final int SUBSCRIBED = 3;
        /** Answered, cancelled or discarded. */
        private static final int OVER = 4;

        /** Belongs to whoever set {@link #OVER}. */
        private transient DataBuffer buffer;
        private transient Subscriber<? super DataBuffer> taker;

        Group(DataBuffer buffer) {
            this.buffer = buffer;
        }

        void discard() {
            if (compareAndSet(WAITING, OVER)) {
                release();
            }
        }

        @Override
        public void subscribe(Subscriber<? super DataBuffer> subscriber) {
            if (!compareAndSet(WAITING, SUBSCRIBING)) {
                // Discarded, or a second subscription: nothing left to write.
                Operators.complete(subscriber);
                return;
            }
            taker = subscriber;
            subscriber.onSubscribe(this);
            // The usual case first: the demand was there already.
            if (compareAndSet(REQUESTED, OVER)
                    || !compareAndSet(SUBSCRIBING, SUBSCRIBED) && compareAndSet(REQUESTED, OVER)) {
                answer();
            }
        }

        @Override
        public void request(long n) {
            if (Operators.validate(n) && !compareAndSet(SUBSCRIBING, REQUESTED) && compareAndSet(SUBSCRIBED, OVER)) {
                answer();
            }
        }

        private void answer() {
            Subscriber<? super DataBuffer> subscriber = taker;
            DataBuffer written = buffer;
            // Dead groups wait in the queue for the next one: they keep nothing alive there.
            taker = null;
            buffer = null;
            subscriber.onNext(written);
            subscriber.onComplete();
        }

        @Override
        public void cancel() {
            if (getAndSet(OVER) != OVER) {
                release();
            }
        }

        private void release() {
            DataBuffer unwritten = buffer;
            taker = null;
            buffer = null;
            DataBufferUtils.release(unwritten);
        }
    }
}
