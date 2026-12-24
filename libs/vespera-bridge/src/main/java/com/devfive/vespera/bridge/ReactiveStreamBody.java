package com.devfive.vespera.bridge;

import org.reactivestreams.Publisher;
import org.reactivestreams.Subscriber;
import org.reactivestreams.Subscription;
import org.slf4j.MDC;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpHeaders;
import reactor.core.publisher.Mono;
import reactor.core.publisher.Operators;

import java.io.IOException;
import java.io.OutputStream;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.atomic.AtomicLongFieldUpdater;
import java.util.concurrent.atomic.AtomicReferenceFieldUpdater;
import java.util.concurrent.locks.LockSupport;
import java.util.function.Consumer;
import java.util.function.Supplier;

/**
 * The response of one {@link ReactiveProxyCall} served by the blocking native
 * streaming symbol: the task that runs it on a {@link VesperaStreamingExecutor}
 * thread, the header callback and the body stream it calls, and the publisher
 * the response writer reads the body from — one object.
 *
 * <p><strong>Holding.</strong> The first body bytes are held back, in the one
 * {@link DataBuffer} they are sent in, until the response turns out to be a
 * stream: the native flush hint (the Rust body is about to wait; never sent
 * for an in-memory body) or more bytes than the hold limit. Until then nothing
 * is committed, so a failure still answers the proxy {@code 500}.
 * <ul>
 *   <li>{@code implicit} (a bodyless GET that did not ask for a stream): up to
 *       {@code min(max-buffered-response-bytes, }{@value VesperaReactiveProxyHandler#IMPLICIT_BUFFER_BYTES}{@code )}
 *       bytes. A body that ends while it is held is an ordinary response:
 *       written like a buffered one, in one write with its
 *       {@code Content-Length}.</li>
 *   <li>An explicit stream, and any response whose {@code Content-Type} is an
 *       event / NDJSON stream: up to {@value VesperaReactiveProxyHandler#STREAM_CHUNK_BYTES}
 *       bytes, and never a {@code Content-Length}.</li>
 * </ul>
 *
 * <p><strong>Streaming.</strong> From then on every native write becomes one
 * flush group of at most {@value VesperaReactiveProxyHandler#STREAM_CHUNK_BYTES}
 * bytes (a larger one is split; copied once, into its buffer), emitted as soon
 * as the writer has demand; without demand the streaming thread waits, which
 * stops Rust from polling its body. A flush hint before the first body byte
 * opens the response too: the client gets the status and the headers of a
 * stream that has nothing to say yet, like from the servlet proxy or axum
 * itself. With reactor-netty's {@code sendGroups} prefetch of 32 groups, a
 * stream whose client stops reading holds at most what was held plus about 33
 * such buffers (~2.1 MiB).
 *
 * <p><strong>Threads.</strong> Everything but {@link #subscribe},
 * {@link #request}, {@link #cancel}, {@link #written} and {@link #ended} runs
 * on the streaming thread; {@link #get} may run on the event loop
 * ({@link ReactiveProxyCall#writeFromStreamingThread}). A cancelled stream (the
 * client went away, the write failed) makes the next native write or flush
 * throw, which ends the Rust body.
 */
final class ReactiveStreamBody extends OutputStream
        implements Runnable, Consumer<byte[]>, Supplier<Mono<Void>>, Publisher<Publisher<DataBuffer>>, Subscription {

    /** Smallest hold buffer of a body of unknown length (room for the writes after a small first one). */
    static final int MIN_HOLD_BYTES = 256;

    private static final AtomicLongFieldUpdater<ReactiveStreamBody> REQUESTED =
            AtomicLongFieldUpdater.newUpdater(ReactiveStreamBody.class, "requested");
    @SuppressWarnings("rawtypes")
    private static final AtomicReferenceFieldUpdater<ReactiveStreamBody, Subscriber> SUBSCRIBER =
            AtomicReferenceFieldUpdater.newUpdater(ReactiveStreamBody.class, Subscriber.class, "subscriber");
    private static final AtomicReferenceFieldUpdater<ReactiveStreamBody, DataBuffer> WHOLE =
            AtomicReferenceFieldUpdater.newUpdater(ReactiveStreamBody.class, DataBuffer.class, "whole");

    private final ReactiveProxyCall call;
    private final VesperaStreamingExecutor.Reservation slot;
    private final boolean implicit;
    /** The wire request until it is dispatched (or handed back by a pool that refused it). */
    private byte[] wire;

    // ── Streaming thread only ──
    private boolean permitsBody = true;
    /** Whether the length of a body that ends while it is held is announced. */
    private boolean announcesLength;
    /** Whether the response writer has the body: nothing is held back any more. */
    private boolean open;
    private int holdLimit;
    /** First size of {@link #held}: the declared length when the hold can take that body. */
    private int holdCapacity = MIN_HOLD_BYTES;
    private DataBuffer held;
    private HeaderPolicy.ResponseHeaderAccumulator header;
    /** Demand taken from {@link #requested} and not used yet. */
    private long demand;
    /**
     * The first {@link Error} a callback died of (Netty's
     * {@code OutOfDirectMemoryError} allocating a body buffer, ...). The native
     * side calls this stream, clears whatever it throws and reports a plain
     * stream abort, so the Error is kept here for {@link #run}.
     */
    private Error fatal;

    // ── Shared with the writer ──
    private volatile Subscriber<? super Publisher<DataBuffer>> subscriber;
    private volatile long requested;
    /** The writer takes no more groups. */
    private volatile boolean cancelled;
    /** The native dispatch ended: no more groups follow. */
    private volatile boolean finished;
    /** The exchange ended: see {@link #dropGroups}. */
    private volatile boolean over;
    /** The streaming thread while it waits for demand. */
    private volatile Thread waiting;
    /** The groups handed to the writer, created when the stream opens. */
    private volatile ReactiveBodyGroups groups;
    /** A body that ended while it was held: whoever takes it writes it ({@link #get}) or releases it. */
    private volatile DataBuffer whole;

    /**
     * @param holdLimit most bytes of an implicit stream held for its {@code Content-Length}
     */
    ReactiveStreamBody(ReactiveProxyCall call, VesperaStreamingExecutor.Reservation slot, byte[] wire,
            boolean implicit, int holdLimit) {
        this.call = call;
        this.slot = slot;
        this.wire = wire;
        this.implicit = implicit;
        this.announcesLength = implicit;
        this.holdLimit = implicit ? holdLimit : VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;
    }

    /** Hand the dispatch to the streaming pool, which may run it at once, later, or refuse it. */
    void submit() {
        try {
            slot.execute(this);
        } catch (RejectedExecutionException closed) {
            refused(closed);
        }
    }

    /** The pool did not take the task (closed, or no thread could start): nothing reached Rust. */
    private void refused(RejectedExecutionException reason) {
        byte[] request = wire;
        wire = null;
        if (cancelled) {
            // The client left meanwhile: an implicit stream is not dispatched buffered for nobody.
            return;
        }
        Mono<Void> response;
        try {
            response = call.handler.saturated(call, request, implicit, reason);
        } catch (RuntimeException | Error thrown) {
            call.fail(thrown);
            return;
        }
        if (response != null) {
            call.write(response);
        }
    }

    /** The blocking native dispatch, on a streaming thread (or run by the pool to say that it dropped it). */
    @Override
    public void run() {
        if (slot.wasRejected()) {
            refused(slot.rejection());
            return;
        }
        if (cancelled) {
            return;
        }
        byte[] request = wire;
        wire = null;
        // Only a task that runs reaches Rust: one cancelled while queued never sets this.
        call.px.reachedRust = true;
        Throwable failure;
        try {
            call.handler.transport.dispatchStreaming(request, this, this);
            finish();
            return;
        } catch (IOException aborted) {
            // A callback died of an Error inside the native call: the native side
            // cleared it and reported a plain abort. It is the failure all the same.
            failure = fatal != null ? fatal : aborted;
        } catch (RuntimeException | Error thrown) {
            failure = thrown;
        } finally {
            DataBuffer unsent = held;
            if (unsent != null) {
                held = null;
                DataBufferUtils.release(unsent);
            }
        }
        failed(failure);
    }

    /**
     * End the exchange: the proxy error while nothing is committed, else an
     * aborted connection. An {@link Error} (Netty's
     * {@code OutOfDirectMemoryError} from a body write, ...) does that too, and
     * is rethrown on this streaming thread once its slot is free.
     */
    private void failed(Throwable failure) {
        Throwable reported = failure;
        if (failure instanceof Error error) {
            slot.rethrowAfterRun(error);
            reported = new VesperaReactiveProxyHandler.StreamFatal(error);
        } else if (failure instanceof IOException aborted) {
            reported = new VesperaReactiveProxyHandler.StreamAbort(aborted);
        }
        if (cancelled) {
            // The client is gone and that is reported; this is how Rust was told.
            return;
        }
        Subscriber<?> writer = subscriber;
        if (open && writer != null) {
            // Normally the failed write ends the exchange, and with it the groups still queued.
            finished = true;
            dropGroups();
            writer.onError(reported);
        } else {
            call.fail(reported);
        }
    }

    /** The Rust header, before the first body byte: applied to the still uncommitted response. */
    @Override
    public void accept(byte[] headerBytes) {
        if (cancelled) {
            return;
        }
        String requestId = call.px.requestId;
        String previousMdcId = null;
        if (requestId != null) {
            previousMdcId = MDC.get(VesperaProxyController.MDC_REQUEST_ID);
            MDC.put(VesperaProxyController.MDC_REQUEST_ID, requestId);
        }
        try {
            HeaderPolicy.ResponseHeaderAccumulator acc =
                    call.out.applyWireHeader(headerBytes, 4, VesperaWireCodec.readHeaderLength(headerBytes));
            header = acc;
            permitsBody = WireResponseWriter.responsePermitsBody(acc.status, call.px.method);
            if (implicit) {
                if (isStream(acc)) {
                    announcesLength = false;
                    holdLimit = VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES;
                } else {
                    long declared = acc.declaredContentLength();
                    if (declared > 0 && declared <= holdLimit) {
                        holdCapacity = (int) declared;
                    }
                }
            }
            call.px.markRustAnswered(acc.status);
        } catch (Error error) {
            throw remember(error);
        } finally {
            if (requestId != null) {
                ProxyExchange.restoreMdc(previousMdcId);
            }
        }
    }

    /** Whether Rust declared an event / NDJSON {@code Content-Type}. */
    private static boolean isStream(HeaderPolicy.ResponseHeaderAccumulator acc) {
        for (int i = 0, n = acc.size(); i < n; i++) {
            if (acc.name(i).equalsIgnoreCase(HttpHeaders.CONTENT_TYPE)
                    && SmartDispatchModeResolver.isStreamingMediaType(acc.value(i))) {
                return true;
            }
        }
        return false;
    }

    @Override
    public void write(int b) throws IOException {
        write(new byte[] {(byte) b}, 0, 1);
    }

    @Override
    public void write(byte[] b, int off, int len) throws IOException {
        throwIfCancelled();
        if (!permitsBody || len <= 0) {
            return;
        }
        try {
            if (!open) {
                int size = held == null ? 0 : held.readableByteCount();
                if (len <= holdLimit - size) {
                    if (held == null) {
                        held = allocate(Math.max(len, holdCapacity));
                    }
                    held.write(b, off, len);
                    return;
                }
                open(false);
            }
            while (len > 0) {
                int size = Math.min(len, VesperaReactiveProxyHandler.STREAM_CHUNK_BYTES);
                // Demand first: a waiting thread holds no buffer.
                awaitDemand();
                DataBuffer chunk = allocate(size);
                chunk.write(b, off, size);
                emit(groups.group(chunk));
                off += size;
                len -= size;
            }
        } catch (Error error) {
            throw remember(error);
        }
    }

    /** The native flush hint: the Rust body is about to wait, so what there is goes out now. */
    @Override
    public void flush() throws IOException {
        throwIfCancelled();
        if (!open) {
            try {
                open(true);
            } catch (Error error) {
                throw remember(error);
            }
        }
        // Once open, every write went out when it was made.
    }

    private Error remember(Error error) {
        if (fatal == null) {
            fatal = error;
        }
        return error;
    }

    private DataBuffer allocate(int capacity) {
        return call.out.response.bufferFactory().allocateBuffer(capacity);
    }

    /**
     * Stop holding: hand this body to the response writer, then what was held.
     *
     * @param commit whether the status and headers go out even when nothing was
     *               held: the writer commits with the first group, here an empty one
     */
    private void open(boolean commit) throws IOException {
        open = true;
        groups = new ReactiveBodyGroups();
        call.writeFromStreamingThread(this);
        // The writer asks for the first group as it subscribes. One that never does
        // ends the exchange without the body: written() / cancel() end this wait.
        awaitDemand();
        DataBuffer first = held;
        held = null;
        if (first != null) {
            emit(groups.group(first));
        } else if (commit) {
            emit(Mono.empty());
        }
    }

    private void emit(Publisher<DataBuffer> group) {
        demand--;
        // Before the writer sees it: from here on the response counts as committed,
        // even while it has not reported that yet.
        call.out.markBodyEmitted();
        subscriber.onNext(group);
    }

    /** The native dispatch returned: the body is complete. */
    private void finish() throws IOException {
        if (cancelled) {
            return;
        }
        if (!open) {
            if (announcesLength && header != null) {
                // Reactor may build the write later, on the event loop: from here on the
                // buffer belongs to whoever takes it, not to this thread.
                whole = held;
                held = null;
                call.writeFromStreamingThread(this);
                if (cancelled) {
                    dropWhole();
                }
                return;
            }
            open(false);
        }
        finished = true;
        subscriber.onComplete();
    }

    /** The response write: this body as a stream once it is open, else the whole held body. */
    @Override
    public Mono<Void> get() {
        ReactiveProxyResponse out = call.out;
        if (open) {
            return out.response.writeAndFlushWith(this);
        }
        // An ordinary response after all, written like a buffered one.
        DataBuffer body = WHOLE.getAndSet(this, null);
        try {
            int size = body == null ? 0 : body.readableByteCount();
            out.setContentLength(WireResponseWriter.bufferedContentLength(
                    header.status, call.px.method, size, header.declaredContentLength()));
            // The writer releases it from here on.
            return body == null ? out.response.setComplete() : out.response.writeWith(Mono.just(body));
        } catch (RuntimeException | Error thrown) {
            DataBufferUtils.release(body);
            throw thrown;
        }
    }

    /** Wait until the writer takes another group; throws once it never will. */
    private void awaitDemand() throws IOException {
        if (demand == 0) {
            demand = REQUESTED.getAndSet(this, 0);
            if (demand == 0) {
                demand = parkForDemand();
            }
        }
        throwIfCancelled();
    }

    private long parkForDemand() {
        boolean interrupted = false;
        waiting = Thread.currentThread();
        long taken;
        while ((taken = REQUESTED.getAndSet(this, 0)) == 0 && !cancelled) {
            LockSupport.park(this);
            // Not a reason to stop, but it would keep park() from waiting.
            interrupted |= Thread.interrupted();
        }
        waiting = null;
        if (interrupted) {
            Thread.currentThread().interrupt();
        }
        return taken;
    }

    private void throwIfCancelled() throws IOException {
        if (cancelled) {
            throw new IOException("the response is not read any more (client disconnected or write failed)");
        }
    }

    // ── The writer's side ─────────────────────────────────────────────────

    /** The response writer takes the body (once). */
    @Override
    public void subscribe(Subscriber<? super Publisher<DataBuffer>> writer) {
        if (!SUBSCRIBER.compareAndSet(this, null, writer)) {
            Operators.error(writer, new IllegalStateException("a streamed response body is read once"));
            return;
        }
        writer.onSubscribe(this);
    }

    @Override
    public void request(long n) {
        if (Operators.validate(n)) {
            Operators.addCap(REQUESTED, this, n);
            wake();
        }
    }

    /**
     * The writer takes no more groups: its client went away, the write failed,
     * or a decorator had enough. Frees the pool slot of a dispatch that has not
     * started (a disconnected client never reaches Rust). Idempotent.
     */
    @Override
    public void cancel() {
        cancelled = true;
        slot.cancel();
        wake();
        dropGroups();
        dropWhole();
    }

    /** The exchange ended otherwise than by this body (a failure, a client that left). Idempotent. */
    void ended() {
        over = true;
        cancel();
    }

    /**
     * Release the buffers of the groups nobody will subscribe any more. Only
     * once the exchange is over: the writer may still hold groups it was given
     * before it cancelled ({@code take(n)} cancels as it passes the last one
     * on, reactor-netty subscribes that one later) or before the body failed.
     */
    private void dropGroups() {
        ReactiveBodyGroups handedOver = groups;
        if (over && handedOver != null) {
            handedOver.close();
        }
    }

    /** Release a held body whose write will not be built any more. */
    private void dropWhole() {
        DataBufferUtils.release(WHOLE.getAndSet(this, null));
    }

    /** Whether the writer stopped taking the body: its client left, or a decorator had enough of it. */
    boolean abandoned() {
        return cancelled;
    }

    /**
     * The response write completed. A writer may complete before it reads the
     * body to its end, but one that never took it (a response decorator that
     * answered something else) will not come back for it.
     */
    void written() {
        over = true;
        if (subscriber == null) {
            cancel();
        } else if (cancelled || finished) {
            dropGroups();
        }
    }

    private void wake() {
        Thread thread = waiting;
        if (thread != null) {
            LockSupport.unpark(thread);
        }
    }
}
