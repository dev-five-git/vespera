package com.devfive.vespera.bridge;

import org.reactivestreams.Subscription;
import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.HttpStatusCode;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.CoreSubscriber;
import reactor.core.publisher.Mono;
import reactor.core.publisher.Operators;
import reactor.util.context.Context;

import java.util.ArrayList;
import java.util.List;

/**
 * The aggregated request body of {@link VesperaReactiveProxyHandler}: the
 * received {@link DataBuffer}s themselves, collected by this subscriber of
 * {@code ServerHttpRequest.getBody()} and copied once straight into the wire
 * array ({@link #writeTo}), or a {@code byte[]} (an empty body, a short body
 * that the consumed-body checks inspect, or a rebuilt form).
 *
 * <p>Collecting them here is {@code DataBufferUtils.join} without its operator
 * chain and without the composite buffer it copies out of; the limit, the
 * {@code 413} and the release rules are the same. Nothing is ever allocated
 * from the declared length: a client that announces a large body and sends
 * nothing costs nothing.
 *
 * <p>The buffers are owned: {@link #release()} (or {@link #cancel()}) frees
 * each of them exactly once, however often it is called and from whichever
 * thread (a cancel may race a received buffer or the encode; all are
 * serialised on this object, and a copy after the release fails instead of
 * reading freed memory).
 */
final class ReactiveRequestBody implements CoreSubscriber<DataBuffer>, Subscription, VesperaWireCodec.BodyWriter {

    static final ReactiveRequestBody EMPTY = new ReactiveRequestBody(VesperaWireCodec.EMPTY_BODY);

    /** Who waits for a body that is being read. */
    interface Reader {
        /** The body ended within its limit; the reader owns it now. */
        void bodyRead(ReactiveRequestBody body);

        /** Reading failed (or the body exceeded its limit: a {@code 413}); every buffer is released. */
        void bodyFailed(Throwable failure);

        Context currentContext();
    }

    /** {@code null} for a bytes-backed body. */
    private final Reader reader;
    private final byte[] bytes;
    /** Most bytes accepted, and the configured cap it comes from (for the {@code 413} text). */
    private final int limit;
    private final long cap;
    // Everything below is guarded by this object's monitor (a bytes-backed body never changes).
    private Subscription upstream;
    /** The owned buffers in order: the first (mostly the only one), then the others. */
    private DataBuffer first;
    private List<DataBuffer> others;
    private int length;
    /** No further signal counts: ended, failed or cancelled. */
    private boolean done;

    private ReactiveRequestBody(byte[] bytes) {
        this.reader = null;
        this.bytes = bytes;
        this.length = bytes.length;
        this.limit = 0;
        this.cap = 0;
    }

    /**
     * Reads the body it is subscribed to, capped by {@code cap}
     * ({@code > 0}, and never above {@code frameBound}), else by the
     * single-array bound: 64 MiB for an unknown length (servlet parity).
     * Exceeding the limit answers {@code 413}.
     *
     * @param frameBound {@link VesperaWireCodec#MAX_FRAME_BODY} (tests pass a small one)
     */
    ReactiveRequestBody(Reader reader, long declared, long cap, long frameBound) {
        this.reader = reader;
        this.bytes = null;
        this.cap = cap;
        this.limit = (int) (cap > 0
                ? Math.min(cap, frameBound)
                : (declared > 0 ? MAX_BUFFERED_BODY : MAX_FIXED_BODY));
    }

    static ReactiveRequestBody of(byte[] bytes) {
        return bytes.length == 0 ? EMPTY : new ReactiveRequestBody(bytes);
    }

    /** Body length in bytes. */
    int length() {
        return length;
    }

    @Override
    public void onSubscribe(Subscription subscription) {
        synchronized (this) {
            if (!done && upstream == null) {
                upstream = subscription;
                subscription = null;
            }
        }
        if (subscription != null) {
            subscription.cancel();
        } else {
            upstream.request(Long.MAX_VALUE);
        }
    }

    @Override
    public void onNext(DataBuffer buffer) {
        int size = buffer.readableByteCount();
        boolean tooLarge = false;
        synchronized (this) {
            if (!done) {
                tooLarge = size > limit - length;
                if (!tooLarge && size > 0) {
                    length += size;
                    if (first == null) {
                        first = buffer;
                    } else {
                        if (others == null) {
                            others = new ArrayList<>();
                        }
                        others.add(buffer);
                    }
                    return;
                }
                done = tooLarge;
            }
        }
        // Not kept: empty, one too many, or signalled after the end.
        DataBufferUtils.release(buffer);
        if (tooLarge) {
            upstream.cancel();
            release();
            reader.bodyFailed(new ResponseStatusException(
                    HttpStatusCode.valueOf(413), bodyTooLargeMessage(cap, limit)));
        }
    }

    @Override
    public void onError(Throwable failure) {
        if (end()) {
            release();
            reader.bodyFailed(failure);
        } else {
            Operators.onErrorDropped(failure, reader.currentContext());
        }
    }

    @Override
    public void onComplete() {
        if (end()) {
            reader.bodyRead(this);
        }
    }

    /** Whether this is the first terminal signal. */
    private synchronized boolean end() {
        boolean ends = !done;
        done = true;
        return ends;
    }

    /** Operators above drop buffers they still hold when they are cancelled: those are released too. */
    @Override
    public Context currentContext() {
        Context outer = reader.currentContext();
        return Operators.enableOnDiscard(outer, dropped -> {
            if (dropped instanceof DataBuffer buffer) {
                DataBufferUtils.release(buffer);
            }
            Operators.onDiscard(dropped, outer);
        });
    }

    /** Unbounded from the start. */
    @Override
    public void request(long n) {}

    /** The request ended without this body: stop reading and release what was read. */
    @Override
    public void cancel() {
        if (bytes != null) {
            return;
        }
        Subscription reading;
        synchronized (this) {
            reading = done ? null : upstream;
            done = true;
        }
        if (reading != null) {
            reading.cancel();
        }
        release();
    }

    /**
     * The body as a {@code byte[]}: the backing array of a bytes-backed body
     * (no copy), else a copy of the buffers, which are then released.
     */
    byte[] toBytes() {
        if (bytes != null) {
            return bytes;
        }
        synchronized (this) {
            byte[] copy = new byte[length];
            writeTo(copy, 0);
            release();
            return copy;
        }
    }

    /** Copies the body into {@code wire} at {@code offset}; the buffers are left to {@link #release()}. */
    @Override
    public void writeTo(byte[] wire, int offset) {
        if (bytes != null) {
            // Immutable and nothing to release: no lock. (EMPTY is one object for
            // every bodyless request on every event loop; locking it here made
            // them all take the same monitor.)
            System.arraycopy(bytes, 0, wire, offset, length);
            return;
        }
        synchronized (this) {
            if (length == 0) {
                return;
            }
            if (first == null) {
                throw new IllegalStateException("the request body was released before it was encoded");
            }
            // One copy, buffer → wire (advances the read position: the body is encoded once).
            int at = offset + copy(first, wire, offset);
            if (others != null) {
                for (DataBuffer buffer : others) {
                    at += copy(buffer, wire, at);
                }
            }
        }
    }

    private static int copy(DataBuffer buffer, byte[] wire, int offset) {
        int size = buffer.readableByteCount();
        buffer.read(wire, offset, size);
        return size;
    }

    /** Releases the buffers, once; a bytes-backed body has nothing to release. */
    void release() {
        if (bytes != null) {
            return;
        }
        synchronized (this) {
            DataBuffer owned = first;
            if (owned == null) {
                return;
            }
            List<DataBuffer> rest = others;
            first = null;
            others = null;
            DataBufferUtils.release(owned);
            if (rest != null) {
                rest.forEach(buffer -> DataBufferUtils.release(buffer));
            }
        }
    }

    // ── Reading and checking the body (VesperaReactiveProxyHandler) ──

    /** Unknown-length body bound when no cap is configured (servlet parity). */
    private static final long MAX_FIXED_BODY = 64L * 1024L * 1024L;
    /** Largest body a single Java array holds. */
    private static final long MAX_BUFFERED_BODY = Integer.MAX_VALUE - 8L;

    /**
     * The consumed-body checks (form recovery, multipart rejection, the short-body
     * guard) on {@code read}. They only act on a short body (shorter than the
     * declared length, or empty when the length is not declared as {@code 0}), so a
     * complete body passes through untouched, still buffer-backed; a short one is
     * materialised (its buffer released) and checked exactly as before.
     */
    static Mono<ReactiveRequestBody> checkConsumedBody(
            ServerWebExchange exchange, ReactiveRequestBody read, long declared) {
        if (!consumedBodyCheckNeeded(exchange, read.length(), declared)) {
            return Mono.just(read);
        }
        byte[] bytes = read.toBytes();
        return ReactiveFormBodySupport.recoverConsumedBody(exchange, bytes, declared)
                .map(recovered -> ReactiveFormBodySupport.rejectConsumedMultipart(exchange, recovered, declared))
                .flatMap(checked -> shortBodyGuard(bytes, checked, declared))
                .map(ReactiveRequestBody::of);
    }

    /** A body shorter than declared, or empty when the length is not declared as {@code 0}. */
    static boolean shortBody(int length, long declared) {
        return declared != 0 && (length == 0 || (declared > 0 && length < declared));
    }

    /**
     * Whether the consumed-body checks can act on a body of {@code length} bytes:
     * a {@link #shortBody short} one, unless it is an empty body of undeclared
     * length on a request without {@code Content-Type}. That one is the common
     * bodyless request the proxy still had to read (an HTTP/2 {@code GET}
     * without a length, a {@code DELETE} without a body): no check applies (form
     * recovery needs a form {@code Content-Type}, the multipart rejection and the
     * short-body guard a declared length), so it is forwarded as read, without
     * building the recovery chain.
     */
    static boolean consumedBodyCheckNeeded(ServerWebExchange exchange, int length, long declared) {
        if (!shortBody(length, declared)) {
            return false;
        }
        // declared < 0 here means the body is empty.
        return declared > 0 || exchange.getRequest().getHeaders().getFirst(HttpHeaders.CONTENT_TYPE) != null;
    }

    /**
     * Servlet parity: a body of known length that ended early (the container
     * completed the request body short) is refused with {@code 400}, because
     * the wire would rewrite {@code Content-Length} to the short size and Rust
     * would see a complete-looking request. A rebuilt form body (a different
     * array, see {@link ReactiveFormBodySupport#recoverConsumedBody}) is the
     * legitimate short case and passes through.
     */
    static Mono<byte[]> shortBodyGuard(byte[] read, byte[] checked, long declared) {
        if (checked == read && declared > 0 && read.length < declared) {
            return Mono.error(new ResponseStatusException(HttpStatus.BAD_REQUEST,
                    "request body ended after " + read.length + " of the declared " + declared + " bytes"));
        }
        return Mono.just(checked);
    }

    /**
     * The {@code 413} reason: the configured cap, or — with
     * {@code max-buffered-request-bytes=0} (unlimited) or a cap above the
     * single-array bound — the built-in bound that applied instead (servlet
     * parity), never a value the user did not set.
     */
    static String bodyTooLargeMessage(long cap, long limit) {
        return cap > 0 && cap <= limit
                ? "buffered request body exceeds vespera.bridge.max-buffered-request-bytes=" + cap
                : "buffered request body exceeds the built-in " + limit
                        + "-byte bound (vespera.bridge.max-buffered-request-bytes=" + cap + ")";
    }

    /**
     * The {@code 413} for a declared length above the built-in single-array
     * bound: names that bound and the cap as configured ({@code 0} or above
     * the bound), never the bound as if it were the property's value
     * (servlet parity, {@code ProxyRequestBody.declaredAboveSingleArrayBound}).
     */
    static ResponseStatusException declaredAboveSingleArrayBound(long actualBytes, long cap) {
        return new ResponseStatusException(
                HttpStatusCode.valueOf(413),
                "buffered request body reaches the built-in " + VesperaWireCodec.MAX_FRAME_BODY
                        + "-byte single-array bound (vespera.bridge.max-buffered-request-bytes="
                        + cap + "; actual " + actualBytes + " bytes)");
    }

    static ResponseStatusException payloadTooLarge(long actualBytes, long capBytes) {
        // 413 as a raw code: CONTENT_TOO_LARGE / PAYLOAD_TOO_LARGE differ between Spring 6 and 7.
        return new ResponseStatusException(
                HttpStatusCode.valueOf(413),
                "buffered request body exceeds vespera.bridge.max-buffered-request-bytes="
                        + capBytes + " (actual " + actualBytes + " bytes)");
    }

}
