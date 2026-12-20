package com.devfive.vespera.bridge;

import java.io.ByteArrayOutputStream;
import java.util.Arrays;
import java.util.Objects;

/**
 * The wire-header encode buffer of {@link VesperaWireCodec}: a
 * {@link ByteArrayOutputStream} that exposes its backing array so the
 * serialized header is copied straight into the wire (heap array or direct
 * buffer) without {@link ByteArrayOutputStream#toByteArray()} first
 * materialising a second, exact-sized copy per request.
 *
 * <p>It is also the {@link VesperaBridge.HeaderSink} a {@link VesperaBridge.HeaderSource}
 * writes the {@code "headers"} object into (no per-request sink object), and
 * it carries the name scratch {@link HeaderPolicy#forEachRequestHeader}
 * borrows ({@link #takeNamePairs()}).
 *
 * <p>Every hot-path method skips the inherited {@code synchronized}: the
 * pooled instance is thread-local, so a monitor is pure overhead.
 *
 * <p>Callers MUST read only {@code [0, length())}: the backing array is
 * usually larger than the content (grow-by-doubling) and is reused across
 * calls on the same thread, so the bytes must be consumed before the next
 * {@link VesperaWireCodec#fillHeaderJson} on that thread.
 */
final class ExposedByteArrayOutputStream extends ByteArrayOutputStream implements VesperaBridge.HeaderSink {
    /** {@code ,"headers":{} — opens the headers object on the first {@link #put(String, String)}. */
    private static final byte[] HEADERS_OPEN = ascii(",\"headers\":{");
    /** Largest name scratch handed back to the buffer (entries, not bytes). */
    private static final int NAME_PAIRS_RETAIN = 128;

    /**
     * Set while {@link VesperaWireCodec#fillHeaderJson} writes into this
     * (per-thread) buffer: a user callback ({@link VesperaBridge.HeaderSource},
     * {@link java.util.Map}) that encodes another request on the same thread
     * then gets a fresh buffer instead of resetting this one.
     */
    boolean filling;
    /** Whether {@link #put(String, String)} already opened the {@code "headers"} object. */
    boolean headersStarted;
    /** The thread state this buffer is pooled in; {@code null} for an unpooled one. */
    BridgeThreadState owner;
    /** An unpooled buffer of a virtual thread (its size feeds the codec's hint). */
    boolean virtualThread;
    /** Name scratch lent to {@link HeaderPolicy#forEachRequestHeader}; {@code null} while lent. */
    private String[] namePairs;

    ExposedByteArrayOutputStream(int size) {
        super(size);
    }

    static byte[] ascii(String literal) {
        byte[] bytes = new byte[literal.length()];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) literal.charAt(i);
        }
        return bytes;
    }

    /** Bytes written so far ({@link #size()} without its monitor). */
    int length() {
        return count;
    }

    /** Drop the content, keep the capacity ({@link #reset()} without its monitor). */
    void clear() {
        count = 0;
        headersStarted = false;
    }

    /** Drop every byte at or past {@code size} (rolls back a partial write). */
    void truncate(int size) {
        count = size;
    }

    /** Backing buffer; valid content is {@code [0, length())} only. */
    byte[] backingArray() {
        return buf;
    }

    int capacity() {
        return buf.length;
    }

    private void ensure(int extra) {
        if (count + extra > buf.length) {
            buf = Arrays.copyOf(buf, growCap(buf.length, count + extra));
        }
    }

    /** Append one byte; grows the backing array by doubling. */
    void put(int b) {
        if (count == buf.length) {
            buf = Arrays.copyOf(buf, growCap(buf.length, count + 1));
        }
        buf[count++] = (byte) b;
    }

    /** Append a precomputed ASCII literal (one bound check + one array copy). */
    void putBytes(byte[] literal) {
        int n = literal.length;
        ensure(n);
        System.arraycopy(literal, 0, buf, count, n);
        count += n;
    }

    /**
     * Bulk-append the bytes of {@code s[from..to)}. Caller MUST guarantee every
     * char in the range is {@code < 0x80} (the {@link VesperaWireCodec}
     * string writer batches ONLY verbatim ASCII runs). For a Latin-1 (compact)
     * string, {@code String.getBytes(int, int, byte[], int)} is one array copy;
     * it maps each char to its low byte, which is the char itself for ASCII.
     * No-op for {@code to <= from}.
     */
    @SuppressWarnings("deprecation")
    void putAsciiSlice(String s, int from, int to) {
        int n = to - from;
        if (n <= 0) {
            return;
        }
        ensure(n);
        s.getBytes(from, to, buf, count);
        count += n;
    }

    /** Append the decimal digits of {@code value} ({@code >= 0}). */
    void putDecimal(int value) {
        int digits = 1;
        for (int v = value; v >= 10; v /= 10) {
            digits++;
        }
        ensure(digits);
        int end = count + digits;
        int v = value;
        for (int i = end - 1; i >= count; i--) {
            buf[i] = (byte) ('0' + v % 10);
            v /= 10;
        }
        count = end;
    }

    /**
     * The {@link VesperaBridge.HeaderSink} role: append {@code "name":"value"}
     * to the {@code "headers"} object, opening it on the first header.
     */
    @Override
    public void put(String lowerName, String value) {
        Objects.requireNonNull(lowerName, "header key");
        Objects.requireNonNull(value, "header value");
        if (headersStarted) {
            put(',');
        } else {
            putBytes(HEADERS_OPEN);
            headersStarted = true;
        }
        VesperaWireCodec.writeJsonString(this, lowerName);
        put(':');
        VesperaWireCodec.writeJsonString(this, value);
    }

    /** Borrow the name scratch (a fresh one when it is already lent, e.g. on re-entry). */
    String[] takeNamePairs() {
        String[] pairs = namePairs;
        namePairs = null;
        return pairs != null ? pairs : new String[32];
    }

    /** Return the name scratch; the caller has nulled every entry it wrote. */
    void giveBackNamePairs(String[] pairs) {
        if (pairs != null && pairs.length <= NAME_PAIRS_RETAIN) {
            namePairs = pairs;
        }
    }

    /**
     * Smallest power-of-two growth of {@code current} that holds
     * {@code needed} bytes, capped at {@link VesperaWireCodec#MAX_HEADER_BUFFER_BYTES}.
     * A {@code needed} beyond the ceiling — only reachable by a pathological
     * header far larger than any servlet container admits — fails fast
     * instead of doubling toward an OOM.
     */
    private static int growCap(int current, int needed) {
        int max = VesperaWireCodec.MAX_HEADER_BUFFER_BYTES;
        if (needed > max) {
            throw new IllegalArgumentException("wire header exceeds " + max + " bytes");
        }
        int cap = current < 1 ? 1 : current;
        while (cap < needed) {
            // cap < needed <= 64 MiB, so the doubled value never overflows.
            cap <<= 1;
            if (cap > max) {
                return max;
            }
        }
        return cap;
    }
}
