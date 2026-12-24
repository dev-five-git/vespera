package com.devfive.vespera.bridge;

import java.util.ArrayDeque;
import java.util.concurrent.atomic.AtomicReference;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import reactor.core.publisher.Operators;

/**
 * The flush groups of one streamed WebFlux response body
 * ({@code ServerHttpResponse.writeAndFlushWith}): one group per body buffer,
 * each of which releases its buffer if nobody ever takes it.
 *
 * <p>A plain {@code Mono.just(buffer)} per group loses buffers. The server
 * writes groups through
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
 * it passes the last group on, which is then still to be written.
 *
 * <p>A subscribed group is its own subscription: it hands its buffer over with
 * the first request, or releases it when it is cancelled before that, so each
 * buffer is released exactly once on every path. Two requests may arrive at
 * once: the streaming thread passes the demand there is on to the group it
 * subscribes, while the event loop, which has just written the one before, asks
 * for more. Exactly one of them is answered (a second answer cost a stream one
 * of its events, or stopped it for good).
 */
final class ReactiveBodyGroups {
    /** Groups not subscribed yet, oldest first (the writer subscribes them in order). */
    private final ArrayDeque<Group> waiting = new ArrayDeque<>();
    private boolean closed;

    /** The flush group of {@code buffer}; takes over its release. */
    Publisher<DataBuffer> group(DataBuffer buffer) {
        Group group = new Group(buffer);
        synchronized (this) {
            if (!closed) {
                waiting.add(group);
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
            return waiting.size();
        }
    }

    private void taken(Group group) {
        synchronized (this) {
            if (waiting.peekFirst() == group) {
                waiting.pollFirst();
            } else {
                waiting.remove(group);
            }
        }
    }

    /** What a {@link Group} holds once it was answered or cancelled. */
    private static final Object OVER = new Object();

    /**
     * Holds its buffer until the single subscription (or {@link #discard()})
     * takes it, then nothing, and {@link #OVER} from its one answer on.
     */
    private final class Group extends AtomicReference<Object> implements Publisher<DataBuffer>, Subscription {
        private static final long serialVersionUID = 1L;

        private transient Subscriber<? super DataBuffer> taker;

        Group(DataBuffer buffer) {
            super(buffer);
        }

        void discard() {
            Object held = get();
            if (held instanceof DataBuffer buffer && compareAndSet(held, null)) {
                DataBufferUtils.release(buffer);
            }
        }

        @Override
        public void subscribe(Subscriber<? super DataBuffer> subscriber) {
            taken(this);
            if (taker != null || !(get() instanceof DataBuffer)) {
                // Discarded, or a second subscription: nothing left to write.
                Operators.complete(subscriber);
                return;
            }
            taker = subscriber;
            subscriber.onSubscribe(this);
        }

        @Override
        public void request(long n) {
            if (!Operators.validate(n)) {
                return;
            }
            Object held = getAndSet(OVER);
            if (held == OVER) {
                return;
            }
            Subscriber<? super DataBuffer> subscriber = taker;
            if (held != null) {
                subscriber.onNext((DataBuffer) held);
            }
            subscriber.onComplete();
        }

        @Override
        public void cancel() {
            if (getAndSet(OVER) instanceof DataBuffer buffer) {
                DataBufferUtils.release(buffer);
            }
        }
    }
}
