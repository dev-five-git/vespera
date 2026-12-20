package com.devfive.vespera.bridge;

import org.springframework.core.io.buffer.DataBuffer;
import org.springframework.core.io.buffer.DataBufferUtils;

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
    synchronized byte[] toBytes() {
        if (bytes != null) {
            return bytes;
        }
        byte[] copy = new byte[length];
        writeTo(copy, 0);
        release();
        return copy;
    }

    /** Copies the body into {@code wire} at {@code offset}; the buffer is left to {@link #release()}. */
    @Override
    public synchronized void writeTo(byte[] wire, int offset) {
        if (bytes != null) {
            System.arraycopy(bytes, 0, wire, offset, length);
            return;
        }
        DataBuffer owned = buffer;
        if (owned == null) {
            throw new IllegalStateException("the request body was released before it was encoded");
        }
        // One copy, buffer → wire (advances the read position: the body is encoded once).
        owned.read(wire, offset, length);
    }

    /** Releases the buffer, once; a bytes-backed body has nothing to release. */
    synchronized void release() {
        DataBuffer owned = buffer;
        if (owned != null) {
            buffer = null;
            DataBufferUtils.release(owned);
        }
    }
}
