package com.devfive.vespera.bridge;

import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferLimitException;
import org.springframework.core.io.buffer.DataBufferUtils;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.HttpStatusCode;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.web.server.ResponseStatusException;
import org.springframework.web.server.ServerWebExchange;
import reactor.core.publisher.Mono;

/**
 * The aggregated request body of {@link VesperaReactiveProxyHandler}: either the
 * joined {@link DataBuffer} itself, copied once straight into the wire array
 * ({@link #writeTo}) instead of into an intermediate body-sized {@code byte[]}
 * first, or a {@code byte[]} (an empty body, a short body that the consumed-body
 * checks inspect, or a rebuilt form).
 *
 * <p>The buffer is owned: {@link #release()} frees it exactly once, however
 * often it is called and from whichever thread (a cancel may race the encode;
 * both are serialised on this object, and a copy after the release fails
 * instead of reading freed memory).
 */
final class ReactiveRequestBody implements VesperaWireCodec.BodyWriter {

    static final ReactiveRequestBody EMPTY = new ReactiveRequestBody(null, VesperaWireCodec.EMPTY_BODY, 0);

    /** The owned buffer, or {@code null} (bytes-backed, or released). Guarded by {@code this}. */
    private DataBuffer buffer;
    private final byte[] bytes;
    private final int length;

    private ReactiveRequestBody(DataBuffer buffer, byte[] bytes, int length) {
        this.buffer = buffer;
        this.bytes = bytes;
        this.length = length;
    }

    /** Takes ownership of {@code buffer} (released by {@link #release()}). */
    static ReactiveRequestBody of(DataBuffer buffer) {
        return new ReactiveRequestBody(buffer, null, buffer.readableByteCount());
    }

    static ReactiveRequestBody of(byte[] bytes) {
        return bytes.length == 0 ? EMPTY : new ReactiveRequestBody(null, bytes, bytes.length);
    }

    /** Body length in bytes. */
    int length() {
        return length;
    }

    /**
     * The body as a {@code byte[]}: the backing array of a bytes-backed body
     * (no copy), else a copy of the buffer, which is then released.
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

    /** Copies the body into {@code wire} at {@code offset}; the buffer is left to {@link #release()}. */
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
            DataBuffer owned = buffer;
            if (owned == null) {
                throw new IllegalStateException("the request body was released before it was encoded");
            }
            // One copy, buffer → wire (advances the read position: the body is encoded once).
            owned.read(wire, offset, length);
        }
    }

    /** Releases the buffer, once; a bytes-backed body has nothing to release. */
    void release() {
        if (bytes != null) {
            return;
        }
        synchronized (this) {
            DataBuffer owned = buffer;
            if (owned != null) {
                buffer = null;
                DataBufferUtils.release(owned);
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
     * Aggregate the request body without blocking: capped by {@code cap}
     * ({@code > 0}, and never above {@link VesperaWireCodec#MAX_FRAME_BODY}),
     * else by the single-array bound — 64 MiB for an unknown length (servlet
     * parity). Exceeding the limit answers {@code 413}.
     */
    static Mono<byte[]> readBody(ServerHttpRequest request, long declared, long cap) {
        return readBody(request, declared, cap, VesperaWireCodec.MAX_FRAME_BODY);
    }

    /**
     * {@link #readBody(ServerHttpRequest, long, long)} with the frame bound as a
     * parameter (tests pass a small one; production passes
     * {@link VesperaWireCodec#MAX_FRAME_BODY}).
     */
    static Mono<byte[]> readBody(
            ServerHttpRequest request, long declared, long cap, long frameBound) {
        return readRequestBody(request, declared, cap, frameBound).map(ReactiveRequestBody::toBytes);
    }

    /** {@link #readBody(ServerHttpRequest, long, long)}, keeping the joined buffer (owned by the result). */
    static Mono<ReactiveRequestBody> readRequestBody(ServerHttpRequest request, long declared, long cap) {
        return readRequestBody(request, declared, cap, VesperaWireCodec.MAX_FRAME_BODY);
    }

    static Mono<ReactiveRequestBody> readRequestBody(
            ServerHttpRequest request, long declared, long cap, long frameBound) {
        if (declared == 0) {
            return Mono.just(ReactiveRequestBody.EMPTY);
        }
        long limit = cap > 0
                ? Math.min(cap, frameBound)
                : (declared > 0 ? MAX_BUFFERED_BODY : MAX_FIXED_BODY);
        return DataBufferUtils.join(request.getBody(), (int) limit)
                .map(ReactiveRequestBody::of)
                .defaultIfEmpty(ReactiveRequestBody.EMPTY)
                .onErrorMap(DataBufferLimitException.class, tooLarge -> new ResponseStatusException(
                        HttpStatusCode.valueOf(413), bodyTooLargeMessage(cap, limit)));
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
     * (servlet parity, {@code VesperaProxyController.declaredAboveSingleArrayBound}).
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
