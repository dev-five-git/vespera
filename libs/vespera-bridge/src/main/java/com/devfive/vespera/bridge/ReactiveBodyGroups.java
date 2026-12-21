package com.devfive.vespera.bridge;

import java.util.ArrayDeque;
import java.util.concurrent.atomic.AtomicReference;
import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import reactor.core.publisher.Mono;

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
 * {@link #close()} (called when the writer cancels the group stream or the
 * stream fails: the two cases in which it drops its queue) releases the
 * buffers of the groups nobody subscribed, and a group created after that
 * releases its buffer at once. A subscribed group hands its buffer
 * over once, with a discard hook for a subscription that is cancelled before
 * it is requested (as Spring's own {@code EncoderHttpMessageWriter} does), so
 * each buffer is released exactly once on every path.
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

    /** The writer takes no more groups: release every buffer nobody took. Idempotent. */
    void close() {
        Group[] abandoned;
        synchronized (this) {
            closed = true;
            abandoned = waiting.toArray(new Group[0]);
            waiting.clear();
        }
        for (Group group : abandoned) {
            group.discard();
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

    /** Holds its buffer until the single subscription (or {@link #discard()}) takes it. */
    private final class Group extends AtomicReference<DataBuffer> implements Publisher<DataBuffer> {
        private static final long serialVersionUID = 1L;

        Group(DataBuffer buffer) {
            super(buffer);
        }

        void discard() {
            DataBuffer buffer = getAndSet(null);
            if (buffer != null) {
                DataBufferUtils.release(buffer);
            }
        }

        @Override
        public void subscribe(Subscriber<? super DataBuffer> subscriber) {
            taken(this);
            DataBuffer buffer = getAndSet(null);
            if (buffer == null) {
                // Discarded, or a second subscription: nothing left to write.
                Mono.<DataBuffer>empty().subscribe(subscriber);
                return;
            }
            // A lambda, not `DataBufferUtils::release`: Spring Framework 7.1 declares
            // release() on a new superclass (DataBuffers), which is what a method
            // reference names in the class file, and that class does not exist in
            // 6.2. A call through DataBufferUtils links on both.
            Mono.just(buffer).doOnDiscard(DataBuffer.class, unused -> DataBufferUtils.release(unused))
                    .subscribe(subscriber);
        }
    }
}
