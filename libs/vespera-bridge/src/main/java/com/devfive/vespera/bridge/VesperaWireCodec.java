package com.devfive.vespera.bridge;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.atomic.AtomicBoolean;

import com.devfive.vespera.bridge.VesperaBridge.DecodedResponse;
import com.devfive.vespera.bridge.VesperaBridge.HeaderSink;
import com.devfive.vespera.bridge.VesperaBridge.HeaderSource;

/**
 * Binary wire-format request encoding and response decoding for
 * {@link VesperaBridge}.
 *
 * <p>This is the pure-Java, native-free half of the bridge: it turns
 * Java request parts into the length-prefixed wire bytes the Rust side
 * parses, and decodes wire responses back into a {@link DecodedResponse}.
 * It holds no JNI symbols, so it lives outside {@link VesperaBridge}
 * (whose class name is fixed by the {@code Java_com_devfive_vespera_bridge_VesperaBridge_*}
 * native symbol contract).
 *
 * <p>Wire layout (request and response share it):
 * <pre>
 *   bytes 0..4    : u32 BE = header_json byte length N
 *   bytes 4..4+N  : UTF-8 JSON header
 *   bytes 4+N..   : raw body bytes (no encoding applied)
 * </pre>
 *
 * <p>Package-private: callers go through the {@link VesperaBridge}
 * public delegators (and {@link VesperaDirectBufferPool} for the
 * direct-buffer path).
 */
final class VesperaWireCodec {

    private VesperaWireCodec() {}

    /** Lowercase hex digits for the JSON C0 control-character escapes. */
    private static final byte[] HEX = {
        '0', '1', '2', '3', '4', '5', '6', '7',
        '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'
    };
    private static final int WIRE_VERSION = 1;
    /** Shared empty request body — avoids a {@code new byte[0]} per call. */
    static final byte[] EMPTY_BODY = new byte[0];
    private static final int HEADER_INITIAL_CAPACITY = 256;
    private static final int HEADER_RETAIN_CAPACITY = 32 * 1024;
    /**
     * Hard ceiling on the per-thread header encode buffer (64 MiB). The wire
     * request header only ever carries method/path/query/headers/app and the
     * principal — never the body, which is appended separately in
     * {@link #assembleWire} / {@link #assembleInto}. Servlet containers cap
     * inbound header sizes orders of magnitude below this, and
     * {@link #writePrincipal} keeps the authorities and attributes within
     * {@link #MAX_WIRE_HEADER_BYTES} (the principal name is not budgeted). A
     * header above that Rust limit still encodes (Rust answers it with a
     * {@code 400} wire); this ceiling is pure
     * defense-in-depth: a pathological header that tried to grow the buffer
     * past it fails fast with an exception instead of doubling toward an
     * OutOfMemoryError.
     */
    private static final int MAX_HEADER_BUFFER_BYTES = 64 * 1024 * 1024;
    /**
     * Largest wire request header the Rust side parses (mirrors the private
     * {@code MAX_WIRE_HEADER_BYTES} const in {@code crates/vespera_inprocess/src/wire.rs},
     * 1 MiB; it is not exported, so the value is kept in step by hand); a longer
     * one is answered {@code 400}. {@link #writePrincipal} drops principal
     * authorities and attributes that would push the header past it; the
     * principal name is written whole, so a name that alone exceeds the limit
     * still yields a {@code 400}.
     */
    static final int MAX_WIRE_HEADER_BYTES = 1024 * 1024;

    /**
     * Per-thread reusable byte buffer for {@link #fillHeaderJson}.
     * Reset (size cleared, capacity preserved) per call and filled
     * byte-direct — no per-call encoder object.  If one request grows
     * the backing array past {@link #HEADER_RETAIN_CAPACITY}, the next
     * use on that thread drops it back to {@link #HEADER_INITIAL_CAPACITY}
     * so oversized cookies/headers do not pin a large array for the
     * servlet-thread lifetime.  Virtual-thread caveat as the direct pool:
     * each vthread gets its own ~256 B buffer in Java 21+ and loses pooling
     * until GC.
     */
    private static final ThreadLocal<ExposedByteArrayOutputStream> HEADER_BUF =
            ThreadLocal.withInitial(() -> new ExposedByteArrayOutputStream(HEADER_INITIAL_CAPACITY));

    /**
     * Drop this thread's reusable wire-header encoder buffer. Intended for
     * servlet-container shutdown/redeploy hooks; normal request handling keeps
     * the pool hot and must not call this per request.
     */
    static void clearCurrentThreadBuffers() {
        HEADER_BUF.remove();
    }

    static int currentHeaderBufferCapacityForTest() {
        return HEADER_BUF.get().capacity();
    }

    /**
     * {@link ByteArrayOutputStream} that exposes its backing array so the
     * serialized header is copied straight into the wire (heap array or
     * direct buffer) without {@link ByteArrayOutputStream#toByteArray()}
     * first materialising a second, exact-sized copy per request.
     *
     * <p>Callers MUST read only {@code [0, size())}: the backing array is
     * usually larger than the content (grow-by-doubling) and is reused
     * across calls on the same thread, so the bytes must be consumed
     * before the next {@link #fillHeaderJson} on that thread.
     */
    static final class ExposedByteArrayOutputStream extends ByteArrayOutputStream {
        /**
         * Set while {@link #fillHeaderJson} writes into this (per-thread)
         * buffer: a user callback ({@link HeaderSource}, {@link Map}) that
         * encodes another request on the same thread then gets a fresh buffer
         * from {@link #reusableHeaderBuffer()} instead of resetting this one.
         */
        boolean filling;

        ExposedByteArrayOutputStream(int size) {
            super(size);
        }

        /** Drop every byte at or past {@code size} (rolls back a partial write). */
        void truncate(int size) {
            count = size;
        }

        /** Backing buffer; valid content is {@code [0, size())} only. */
        byte[] backingArray() {
            return buf;
        }

        int capacity() {
            return buf.length;
        }

        /**
         * Append one byte WITHOUT the inherited {@code synchronized} —
         * {@link #HEADER_BUF} is thread-local, so the monitor is pure
         * overhead on this single-threaded encode hot path.  Grows the
         * backing array by doubling, mirroring {@link ByteArrayOutputStream}.
         */
        void put(int b) {
            if (count == buf.length) {
                buf = java.util.Arrays.copyOf(buf, growCap(buf.length, count + 1));
            }
            buf[count++] = (byte) b;
        }

        /**
         * Append the bytes of an ASCII literal (caller guarantees every
         * char is {@code < 0x80}) — used for the fixed JSON structure
         * (keys, braces, colons).  Non-synchronized, single bulk reserve.
         */
        void putAscii(String lit) {
            int n = lit.length();
            if (count + n > buf.length) {
                buf = java.util.Arrays.copyOf(buf, growCap(buf.length, count + n));
            }
            for (int i = 0; i < n; i++) {
                buf[count++] = (byte) lit.charAt(i);
            }
        }

        /**
         * Bulk-append the ASCII bytes of {@code s[from..to)} — single bound
         * check + tight per-char store loop. Caller MUST guarantee every char
         * in the range is {@code < 0x80} (which the {@link #writeJsonStringBody}
         * fast path does — it batches ONLY the verbatim ASCII run, not escapes
         * or multi-byte UTF-8). No-op for {@code to <= from}.
         *
         * <p>Mirrors the Rust-side {@code wire/header_write.rs::write_json_string}
         * bulk-run amortisation: that side already flushes verbatim ASCII runs
         * via {@code sink.put(&bytes[start..i])}; this method closes the
         * asymmetry so the Java per-request encode hot path pays one bound
         * check per run instead of one per character.
         */
        void putAsciiSlice(String s, int from, int to) {
            int n = to - from;
            if (n <= 0) {
                return;
            }
            if (count + n > buf.length) {
                buf = java.util.Arrays.copyOf(buf, growCap(buf.length, count + n));
            }
            for (int i = from; i < to; i++) {
                buf[count++] = (byte) s.charAt(i);
            }
        }

        /**
         * Smallest power-of-two growth of {@code current} that holds
         * {@code needed} bytes, capped at {@link #MAX_HEADER_BUFFER_BYTES}.
         * The cap is only ever consulted on a (rare) reallocation, so the
         * encode hot path pays nothing. A {@code needed} beyond the ceiling —
         * only reachable by a pathological header far larger than any servlet
         * container admits — fails fast instead of doubling toward an OOM.
         */
        private static int growCap(int current, int needed) {
            if (needed > MAX_HEADER_BUFFER_BYTES) {
                throw new IllegalArgumentException(
                        "wire header exceeds " + MAX_HEADER_BUFFER_BYTES + " bytes");
            }
            int cap = current < 1 ? 1 : current;
            while (cap < needed) {
                // No int-overflow guard is needed: the loop only runs while
                // cap < needed <= MAX_HEADER_BUFFER_BYTES (64 MiB), so the
                // doubled value stays under 128 MiB and never goes negative.
                cap <<= 1;
                if (cap > MAX_HEADER_BUFFER_BYTES) {
                    return MAX_HEADER_BUFFER_BYTES;
                }
            }
            return cap;
        }
    }

    private static final class HeaderJsonSink implements HeaderSink {
        private final ExposedByteArrayOutputStream buf;
        private boolean started;

        HeaderJsonSink(ExposedByteArrayOutputStream buf) {
            this.buf = buf;
        }

        @Override
        public void put(String lowerName, String value) {
            Objects.requireNonNull(lowerName, "header key");
            Objects.requireNonNull(value, "header value");
            if (started) {
                buf.put(',');
            } else {
                buf.putAscii(",\"headers\":{");
                started = true;
            }
            writeJsonString(buf, lowerName);
            buf.put(':');
            writeJsonString(buf, value);
        }
    }

    // ── Encode ───────────────────────────────────────────────────────

    static byte[] encodeRequest(
            String appName,
            String method,
            String path,
            String query,
            Map<String, String> headers,
        byte[] body) {
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            return assembleWire(hdr.backingArray(), hdr.size(), body != null ? body : EMPTY_BODY);
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    static byte[] encodeRequest(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
        byte[] body) {
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            return assembleWire(hdr.backingArray(), hdr.size(), body != null ? body : EMPTY_BODY);
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    static int encodeRequestInto(
            String appName,
            String method,
            String path,
            String query,
            Map<String, String> headers,
            byte[] body,
        ByteBuffer target) {
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            return assembleInto(
                    hdr.backingArray(), hdr.size(), body != null ? body : EMPTY_BODY, target);
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    static int encodeRequestInto(
            String appName,
            String method,
            String path,
            String query,
            HeaderSource headers,
            byte[] body,
        ByteBuffer target) {
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            return assembleInto(
                    hdr.backingArray(), hdr.size(), body != null ? body : EMPTY_BODY, target);
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /**
     * Largest wire request a {@code byte[]} can hold: HotSpot refuses arrays
     * longer than {@code Integer.MAX_VALUE - 8} ({@code OutOfMemoryError:
     * Requested array size exceeds VM limit}), so a total in
     * {@code (MAX - 8, MAX]} is rejected like any other oversized request.
     */
    static final int MAX_WIRE_LENGTH = Integer.MAX_VALUE - 8;

    /**
     * Largest declared request body a buffered proxy path accepts up front:
     * its wire frame {@code 4 + headerLen + body} must fit {@link #MAX_WIRE_LENGTH}
     * even with a request header block of {@link #WIRE_HEADER_RESERVE} bytes
     * (the header is only encoded after the body is read, so the bound is
     * checked against the reserve). Container request-header limits are far
     * below the reserve, so a larger declared body could never be encoded and
     * is answered {@code 413} before it is read.
     */
    static final long WIRE_HEADER_RESERVE = 1L << 20;
    static final long MAX_FRAME_BODY = MAX_WIRE_LENGTH - 4L - WIRE_HEADER_RESERVE;

    /**
     * Total wire length {@code 4 + headerLen + bodyLen}, computed in
     * {@code long} and validated against {@link #MAX_WIRE_LENGTH} (the JVM
     * array-length ceiling, {@code Integer.MAX_VALUE - 8}).
     *
     * <p>A body approaching the ~2 GiB Java array limit would otherwise
     * overflow the {@code int} addition into a negative / small value,
     * corrupting capacity checks ({@code target.capacity() < total}) and
     * array sizing ({@code new byte[...]} → {@code NegativeArraySizeException}).
     * A buffered wire request cannot exceed 2 GiB on the JVM regardless, so
     * an overflow is a hard, explanatory {@link IllegalArgumentException}
     * pointing the caller at streaming dispatch — never a silent corruption.
     */
    static int wireTotalLength(int headerLen, int bodyLen) {
        long total = 4L + headerLen + bodyLen;
        if (total > MAX_WIRE_LENGTH) {
            throw new IllegalArgumentException(
                    "wire request exceeds 2 GiB (4 + headerLen=" + headerLen
                            + " + bodyLen=" + bodyLen + " = " + total
                            + " bytes); use streaming dispatch for payloads this large");
        }
        return (int) total;
    }

    /**
     * Decode and validate the u32 BE header-length prefix at bytes {@code 0..4}
     * of a heap wire frame — the <strong>single source of truth</strong> for
     * the frame split shared by {@link #decodeResponse} and the
     * {@link VesperaProxyController} write/build paths, so the bounds contract
     * can never drift between the (previously duplicated) call sites.
     *
     * <p>The prefix is read from absolute bytes (big-endian, order-independent),
     * never {@code ByteBuffer.getInt} which honours the buffer's current byte
     * order.
     *
     * @return the header JSON length {@code N} (so the body is {@code wire[4+N..]})
     * @throws IllegalArgumentException if {@code wire} is shorter than the
     *     4-byte prefix, or the decoded length is negative or overflows the frame
     */
    static int readHeaderLength(byte[] wire) {
        if (wire == null || wire.length < 4) {
            throw new IllegalArgumentException(
                    "wire response too short: "
                            + (wire == null ? "null" : wire.length + " bytes"));
        }
        int headerLen = ((wire[0] & 0xFF) << 24) | ((wire[1] & 0xFF) << 16)
                | ((wire[2] & 0xFF) << 8) | (wire[3] & 0xFF);
        if (headerLen < 0 || 4L + headerLen > wire.length) {
            throw new IllegalArgumentException(
                    "wire header_len " + headerLen
                            + " overflows response (" + wire.length + " bytes)");
        }
        return headerLen;
    }

    /**
     * {@link ByteBuffer} sibling of {@link #readHeaderLength(byte[])} — decodes
     * the u32 BE header-length prefix from absolute bytes {@code 0..4} of
     * {@code wire} (honouring neither the buffer's position nor its byte order),
     * validating against {@code wire.limit()}.
     *
     * @return the header JSON length {@code N}
     * @throws IllegalArgumentException if the buffer is shorter than the 4-byte
     *     prefix, or the decoded length is negative or overflows the limit
     */
    static int readHeaderLength(ByteBuffer wire) {
        int limit = wire.limit();
        if (limit < 4) {
            throw new IllegalArgumentException("wire response too short: " + limit + " bytes");
        }
        int headerLen = ((wire.get(0) & 0xFF) << 24)
                | ((wire.get(1) & 0xFF) << 16)
                | ((wire.get(2) & 0xFF) << 8)
                | (wire.get(3) & 0xFF);
        if (headerLen < 0 || 4L + headerLen > limit) {
            throw new IllegalArgumentException(
                    "wire header_len " + headerLen + " overflows response (" + limit + " bytes)");
        }
        return headerLen;
    }

    /** Internal: write {@code [u32 BE len | headerJson[0..headerLen] | body]} at position 0. */
    static int assembleInto(byte[] headerJson, int headerLen, byte[] body, ByteBuffer target) {
        int total = wireTotalLength(headerLen, body.length);
        if (target.capacity() < total) {
            return -total;
        }
        if (target.isReadOnly()) {
            throw new IllegalArgumentException("encode target buffer is read-only");
        }
        target.clear();
        target.put((byte) (headerLen >>> 24));
        target.put((byte) (headerLen >>> 16));
        target.put((byte) (headerLen >>> 8));
        target.put((byte) headerLen);
        target.put(headerJson, 0, headerLen);
        if (body.length > 0) {
            target.put(body);
        }
        return total;
    }

    /** Internal: assemble a heap wire array from pre-serialised parts. */
    static byte[] assembleWire(byte[] headerJson, int headerLen, byte[] body) {
        byte[] wire = wireWithHeader(headerJson, headerLen, body.length);
        System.arraycopy(body, 0, wire, 4 + headerLen, body.length);
        return wire;
    }

    /** Copies exactly the body's bytes into {@code wire} from {@code offset} on. */
    @FunctionalInterface
    interface BodyWriter {
        void writeTo(byte[] wire, int offset);
    }

    /**
     * {@link #encodeRequest(String, String, String, String, HeaderSource, byte[])}
     * for a body of {@code bodyLength} bytes that {@code body} copies straight
     * into the wire array (e.g. from a pooled buffer), so no body-sized
     * {@code byte[]} is materialised first.
     */
    static byte[] encodeRequest(String appName, String method, String path, String query,
            HeaderSource headers, int bodyLength, BodyWriter body) {
        BridgeInputChecks.requireRequest(method, path);
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            int headerLen = hdr.size();
            byte[] wire = wireWithHeader(hdr.backingArray(), headerLen, bodyLength);
            body.writeTo(wire, 4 + headerLen);
            return wire;
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    /** A wire array of {@code bodyLength} body bytes with its prefix and header already written. */
    private static byte[] wireWithHeader(byte[] headerJson, int headerLen, int bodyLength) {
        byte[] wire = new byte[wireTotalLength(headerLen, bodyLength)];
        // Write the u32 BE length prefix directly — avoids the
        // HeapByteBuffer wrapper object that
        // ByteBuffer.allocate(...).array() allocates per request; the
        // arraycopy intrinsics handle the header + body.  Byte-identical
        // to the prior ByteBuffer path.
        wire[0] = (byte) (headerLen >>> 24);
        wire[1] = (byte) (headerLen >>> 16);
        wire[2] = (byte) (headerLen >>> 8);
        wire[3] = (byte) headerLen;
        System.arraycopy(headerJson, 0, wire, 4, headerLen);
        return wire;
    }

    /**
     * Internal: the shared prologue of both {@link #fillHeaderJson}
     * overloads — the opening brace, the {@code "v"} version digit, and the
     * {@code "method"} / {@code "path"} fields, in that exact order.  The
     * caller supplies the {@code "headers"} block and then calls
     * {@link #finishHeaderJson}.
     */
    private static void beginHeaderJson(ExposedByteArrayOutputStream buf, String method,
            String path, String query) {
        Objects.requireNonNull(method, "method");
        Objects.requireNonNull(path, "path");
        buf.putAscii("{\"v\":");
        // WIRE_VERSION is a single-digit constant; write its ASCII digit
        // directly to avoid the per-request `Integer.toString(1)` allocation
        // the old `writeAsciiInt` made on every encode. Byte-identical output.
        buf.put((byte) ('0' + WIRE_VERSION));
        buf.putAscii(",\"method\":");
        writeJsonString(buf, method);
        buf.putAscii(",\"path\":");
        writeCombinedPath(buf, path, query);
    }

    /**
     * Internal: the shared epilogue of both {@link #fillHeaderJson} overloads
     * — the optional {@code ,"app":} field followed by the object's closing
     * brace.  {@code normalizedAppName} must already have been through
     * {@link #normalizedAppName(String)}.
     */
    private static void finishHeaderJson(ExposedByteArrayOutputStream buf, String normalizedAppName) {
        if (normalizedAppName != null) {
            buf.putAscii(",\"app\":");
            writeJsonString(buf, normalizedAppName);
        }
        buf.put('}');
    }

    /**
     * Internal: serialise the wire request header JSON
     * <strong>byte-direct</strong> into the per-thread {@link #HEADER_BUF}
     * — no intermediate object tree or generator buffer is allocated.
     * Emits {@code v}, {@code method}, {@code path} (with the
     * query string appended as {@code ?query} — no separate {@code query}
     * field is written), then the optional {@code headers} and {@code app}
     * fields (the {@link HeaderSource} overload adds {@code remote_addr},
     * {@code scheme} and {@code principal} before {@code app}).  String
     * values are escaped + UTF-8 encoded by {@link #writeJsonString} using
     * the same escape set as {@code serde_json} (the quote, the backslash,
     * and the C0 controls; {@code /} and non-ASCII pass through), so the
     * bytes stay valid JSON the Rust {@code serde_json} side parses
     * identically (byte parity is pinned by the wire contract tests).
     */
    static ExposedByteArrayOutputStream fillHeaderJson(String appName, String method,
            String path, String query, Map<String, String> headers) {
        String normalizedAppName = normalizedAppName(appName);
        ExposedByteArrayOutputStream buf = reusableHeaderBuffer();
        buf.filling = true;
        try {
            beginHeaderJson(buf, method, path, query);
            if (headers != null && !headers.isEmpty()) {
                buf.putAscii(",\"headers\":{");
                boolean first = true;
                for (Map.Entry<String, String> e : headers.entrySet()) {
                    if (!first) {
                        buf.put(',');
                    }
                    first = false;
                    writeJsonString(buf, Objects.requireNonNull(e.getKey(), "header key"));
                    buf.put(':');
                    writeJsonString(buf, Objects.requireNonNull(e.getValue(), "header value"));
                }
                buf.put('}');
            }
            finishHeaderJson(buf, normalizedAppName);
            return buf;
        } catch (RuntimeException | Error failure) {
            shrinkHeaderBufferIfOversized(buf);
            throw failure;
        } finally {
            buf.filling = false;
        }
    }

    /**
     * Internal: the {@link HeaderSource} overload of {@link #fillHeaderJson}
     * — identical wire bytes, with the {@code "headers"} object streamed
     * through {@link HeaderJsonSink} instead of iterating a {@link Map}.
     */
    static ExposedByteArrayOutputStream fillHeaderJson(String appName, String method,
            String path, String query, HeaderSource headers) {
        String normalizedAppName = normalizedAppName(appName);
        ExposedByteArrayOutputStream buf = reusableHeaderBuffer();
        buf.filling = true;
        try {
            beginHeaderJson(buf, method, path, query);
            if (headers != null) {
                HeaderJsonSink sink = new HeaderJsonSink(buf);
                headers.writeTo(sink);
                if (sink.started) {
                    buf.put('}');
                }
                writeOptionalField(buf, ",\"remote_addr\":", headers.remoteAddr());
                writeOptionalField(buf, ",\"scheme\":", headers.scheme());
                writePrincipal(buf, headers.principal(), principalLimit(normalizedAppName));
            }
            finishHeaderJson(buf, normalizedAppName);
            return buf;
        } catch (RuntimeException | Error failure) {
            shrinkHeaderBufferIfOversized(buf);
            throw failure;
        } finally {
            buf.filling = false;
        }
    }

    private static final System.Logger LOG = System.getLogger(VesperaBridge.class.getName());
    /** One-time guard for the principal-truncation warning (reset by tests). */
    static final AtomicBoolean PRINCIPAL_TRUNCATION_WARNED = new AtomicBoolean();

    /**
     * Bytes {@link #writePrincipal} may fill the header up to: the Rust limit
     * minus the worst case of what follows the last principal entry (the
     * closing brackets, then the escaped {@code ,"app":"..."} field and the
     * final brace).
     */
    static int principalLimit(String normalizedAppName) {
        long app = normalizedAppName == null ? 0 : 10 + 6L * normalizedAppName.length();
        return (int) Math.max(0, MAX_WIRE_HEADER_BYTES - 16 - app);
    }

    /**
     * Emit the trusted {@code ,"principal":{"name":...,"authorities":[...],"attributes":{...}}}
     * field (empty {@code authorities} / {@code attributes} omitted), unless
     * {@code principal} is {@code null}. At most {@link VesperaPrincipal#MAX_ENTRIES}
     * authorities and attributes are written (the Rust parser rejects longer
     * lists with {@code 400}), and the first entry that would grow the buffer
     * past {@code limit} bytes ({@link #principalLimit}: the Rust side answers a
     * header over {@link #MAX_WIRE_HEADER_BYTES} with {@code 400}) ends the
     * principal — authorities are written first, so they take the budget
     * before the attributes. Dropped entries are logged once per process. The
     * name is not budgeted: truncating it would alias two principals onto one
     * identity, and dropping the principal would silently downgrade
     * authentication, so an over-long name stays a loud {@code 400} from Rust.
     */
    static void writePrincipal(ExposedByteArrayOutputStream buf, VesperaPrincipal principal, int limit) {
        if (principal == null) {
            return;
        }
        buf.putAscii(",\"principal\":{\"name\":");
        writeJsonString(buf, principal.name());
        boolean full = false;
        if (!principal.authorities().isEmpty()) {
            int open = buf.size();
            buf.putAscii(",\"authorities\":[");
            int written = 0;
            for (String authority : principal.authorities()) {
                if (written == VesperaPrincipal.MAX_ENTRIES) {
                    break;
                }
                int before = buf.size();
                if (written != 0) {
                    buf.put(',');
                }
                writeJsonString(buf, authority);
                if (full = buf.size() > limit) {
                    buf.truncate(before);
                    break;
                }
                written++;
            }
            closeOrDrop(buf, written, open, ']');
        }
        boolean attributesDropped = full && !principal.attributes().isEmpty();
        if (!full && !principal.attributes().isEmpty()) {
            int open = buf.size();
            buf.putAscii(",\"attributes\":{");
            int written = 0;
            for (Map.Entry<String, String> e : principal.attributes().entrySet()) {
                if (written == VesperaPrincipal.MAX_ENTRIES) {
                    break;
                }
                int before = buf.size();
                if (written != 0) {
                    buf.put(',');
                }
                writeJsonString(buf, e.getKey());
                buf.put(':');
                writeJsonString(buf, e.getValue());
                if (full = buf.size() > limit) {
                    buf.truncate(before);
                    break;
                }
                written++;
            }
            closeOrDrop(buf, written, open, '}');
        }
        buf.put('}');
        warnIfPrincipalTruncated(principal, full || attributesDropped);
    }

    /** Close a principal list, or drop its opening when no entry fit. */
    private static void closeOrDrop(ExposedByteArrayOutputStream buf, int written, int open, char close) {
        if (written == 0) {
            buf.truncate(open);
        } else {
            buf.put(close);
        }
    }

    /**
     * Log once per process when a principal exceeded
     * {@link VesperaPrincipal#MAX_ENTRIES}; returns whether this call logged.
     */
    static boolean warnIfPrincipalTruncated(VesperaPrincipal principal) {
        return warnIfPrincipalTruncated(principal, false);
    }

    /**
     * Log once per process when a principal exceeded
     * {@link VesperaPrincipal#MAX_ENTRIES} or ({@code bytesDropped}) lost
     * entries to the header byte budget; returns whether this call logged.
     */
    static boolean warnIfPrincipalTruncated(VesperaPrincipal principal, boolean bytesDropped) {
        int authorities = principal.authorities().size();
        int attributes = principal.attributes().size();
        if ((bytesDropped || authorities > VesperaPrincipal.MAX_ENTRIES
                        || attributes > VesperaPrincipal.MAX_ENTRIES)
                && PRINCIPAL_TRUNCATION_WARNED.compareAndSet(false, true)) {
            LOG.log(System.Logger.Level.WARNING, "vespera: a principal has " + authorities + " authorities and " + attributes
                    + " attributes; only the first " + VesperaPrincipal.MAX_ENTRIES
                    + " of each (Rust MAX_PRINCIPAL_ENTRIES) that keep the wire header within "
                    + MAX_WIRE_HEADER_BYTES + " bytes are forwarded. Logged once.");
            return true;
        }
        return false;
    }

    /** Emit {@code prefix} + the JSON string {@code value}, unless it is {@code null}. */
    private static void writeOptionalField(
            ExposedByteArrayOutputStream buf, String prefix, String value) {
        if (value != null) {
            buf.putAscii(prefix);
            writeJsonString(buf, value);
        }
    }

    /** The app name as Rust sees it: ASCII-trimmed, {@code null} when nothing is left. */
    static String normalizedAppName(String appName) {
        String trimmed = AppNames.trimAscii(appName);
        return trimmed == null || trimmed.isEmpty() ? null : trimmed;
    }

    static ExposedByteArrayOutputStream reusableHeaderBuffer() {
        ExposedByteArrayOutputStream buf = HEADER_BUF.get();
        if (buf.filling) {
            // Re-entered from a callback of the encode in progress on this
            // thread: leave that buffer alone (this one is not pooled).
            return new ExposedByteArrayOutputStream(HEADER_INITIAL_CAPACITY);
        }
        if (buf.capacity() > HEADER_RETAIN_CAPACITY) {
            buf = new ExposedByteArrayOutputStream(HEADER_INITIAL_CAPACITY);
            HEADER_BUF.set(buf);
        } else {
            buf.reset();
        }
        return buf;
    }

    /**
     * Proactively release a per-thread header buffer that one pathologically
     * large header grew past {@link #HEADER_RETAIN_CAPACITY}. Called right
     * after the header is built and consumed, so the oversized backing array
     * is dropped immediately instead of staying pinned for the servlet
     * thread's lifetime until that thread happens to encode another request.
     *
     * <p>The bytes have already been consumed by the caller
     * ({@code assembleWire} / {@code assembleInto} / {@code dispatchBytes})
     * before this runs, so replacing the buffer here is safe.
     * {@link #reusableHeaderBuffer()} still keeps its lazy shrink as a
     * defense-in-depth fallback for any path that does not call this.
     */
    static void shrinkHeaderBufferIfOversized(ExposedByteArrayOutputStream buf) {
        if (buf.capacity() > HEADER_RETAIN_CAPACITY) {
            HEADER_BUF.set(new ExposedByteArrayOutputStream(HEADER_INITIAL_CAPACITY));
        }
    }

    /**
     * Append {@code s} as a quoted JSON string straight into {@code out}
     * as UTF-8, escaping only the JSON-mandatory characters — the quote,
     * the backslash, and the C0 controls (short {@code \b \t \n \f \r}
     * forms, four-hex escapes otherwise) — exactly the set
     * {@code serde_json} emits on the Rust side (it does not escape
     * {@code /} or non-ASCII).  Single pass, no per-string {@code byte[]}:
     * printable ASCII is written verbatim, the rest UTF-8 encoded inline
     * (surrogate pairs become 4-byte sequences, an unpaired surrogate
     * becomes U+FFFD).
     */
    private static void writeJsonString(ExposedByteArrayOutputStream out, String s) {
        out.put('"');
        writeJsonStringBody(out, s);
        out.put('"');
    }

    /**
     * Write the {@code "path"} field VALUE as the full request target.  When a
     * query is present, emit {@code "path?query"} as ONE JSON string
     * (byte-direct — no intermediate Java {@code String} concat); otherwise the
     * escaped path alone.  Folding the query into {@code path} drops the
     * separate {@code query} wire field so the Rust dispatch side borrows the
     * target for {@code Uri} parsing instead of re-joining {@code path + '?' +
     * query}.  Byte-equivalent to the prior two-field form after URI parsing
     * (axum routes on the path component, the query is preserved verbatim).
     */
    private static void writeCombinedPath(
            ExposedByteArrayOutputStream out, String path, String query) {
        if (query == null || query.isEmpty()) {
            writeJsonString(out, path);
            return;
        }
        out.put('"');
        writeJsonStringBody(out, path);
        out.put('?');
        writeJsonStringBody(out, query);
        out.put('"');
    }

    /**
     * Write the escaped UTF-8 <strong>body</strong> of a JSON string — the same
     * bytes {@link #writeJsonString} emits but WITHOUT the surrounding quotes —
     * so a caller can concatenate several escaped segments inside ONE JSON
     * string.  Used to emit the request target {@code path?query} as a single
     * {@code "path"} field (no separate {@code query} field), so the Rust
     * dispatch side borrows the target directly instead of re-joining
     * {@code path + '?' + query} (~4% per query-GET; see the Rust `query_path`
     * bench and {@code wire_contract.rs}).
     */
    private static void writeJsonStringBody(ExposedByteArrayOutputStream out, String s) {
        // Accumulate runs of verbatim ASCII chars ([0x20, 0x80) minus " and \)
        // and flush each run as ONE bulk write through putAsciiSlice, instead
        // of paying a per-char bound check via put(int). Mirrors the Rust-side
        // wire/header_write.rs::write_json_string bulk-run amortisation. The
        // emitted bytes are byte-identical for every input — only the batching
        // of the verbatim path changes; every escape / UTF-8 branch below is
        // copied verbatim from the prior implementation.
        int n = s.length();
        int runStart = 0;
        for (int i = 0; i < n; i++) {
            char c = s.charAt(i);
            // ASCII verbatim — extend the run.
            if (c >= 0x20 && c < 0x80 && c != '"' && c != '\\') {
                continue;
            }
            // Flush whatever verbatim ASCII prefix accumulated.
            if (i > runStart) {
                out.putAsciiSlice(s, runStart, i);
            }
            if (c < 0x20) {
                switch (c) {
                    case '\b' -> {
                        out.put('\\');
                        out.put('b');
                    }
                    case '\t' -> {
                        out.put('\\');
                        out.put('t');
                    }
                    case '\n' -> {
                        out.put('\\');
                        out.put('n');
                    }
                    case '\f' -> {
                        out.put('\\');
                        out.put('f');
                    }
                    case '\r' -> {
                        out.put('\\');
                        out.put('r');
                    }
                    default -> {
                        out.put('\\');
                        out.put('u');
                        out.put('0');
                        out.put('0');
                        out.put(HEX[(c >> 4) & 0xF]);
                        out.put(HEX[c & 0xF]);
                    }
                }
            } else if (c < 0x80) {
                // ASCII " or \\ — the only verbatim-path exclusions in the
                // [0x20, 0x80) range. Same two bytes the prior implementation
                // emitted (out.put('\\'); out.put(c)).
                out.put('\\');
                out.put(c);
            } else if (c < 0x800) {
                out.put(0xC0 | (c >> 6));
                out.put(0x80 | (c & 0x3F));
            } else if (Character.isHighSurrogate(c)
                    && i + 1 < n
                    && Character.isLowSurrogate(s.charAt(i + 1))) {
                int cp = Character.toCodePoint(c, s.charAt(++i));
                out.put(0xF0 | (cp >> 18));
                out.put(0x80 | ((cp >> 12) & 0x3F));
                out.put(0x80 | ((cp >> 6) & 0x3F));
                out.put(0x80 | (cp & 0x3F));
            } else if (Character.isSurrogate(c)) {
                // Unpaired UTF-16 surrogate (a lone high surrogate not
                // followed by a low surrogate, or a lone low surrogate).
                // It names no Unicode scalar value: the 3-byte sequence the
                // BMP branch below would produce is invalid UTF-8, and a
                // `\uD800` JSON escape is rejected by the Rust wire parser
                // (a Rust String cannot hold it → 400 malformed wire). Emit
                // U+FFFD (EF BF BD) instead — the client's query / body
                // encoding (VesperaClient.utf8) does the same, while
                // String.getBytes(UTF_8) would emit '?' — so the request
                // still reaches the handler.
                out.put(0xEF);
                out.put(0xBF);
                out.put(0xBD);
            } else {
                out.put(0xE0 | (c >> 12));
                out.put(0x80 | ((c >> 6) & 0x3F));
                out.put(0x80 | (c & 0x3F));
            }
            // For the surrogate-pair branch ++i already moved i past the low
            // surrogate inside the branch body, so i+1 is correct here too.
            runStart = i + 1;
        }
        if (n > runStart) {
            out.putAsciiSlice(s, runStart, n);
        }
    }

    // ── Decode ─────────────────────────────────────────────────────────

    /**
     * Decode a wire-format response.
     *
     * @throws IllegalArgumentException if the wire bytes are malformed
     */
    static DecodedResponse decodeResponse(byte[] wire) {
        int headerLen = readHeaderLength(wire);
        // Manual decode via the allocation-lean WireHeaderReader tokenizer
        // (the same parser the DIRECT / streaming header callbacks use),
        // which reads the buffer in place and allocates no per-response
        // parser state.  Output is shape-identical: status (default
        // 500), headers (String | List<String>), metadata (pre-sized),
        // validation_errors, and unknown fields (incl. "v") skipped.
        WireHeaderReader.Decoded d = WireHeaderReader.decode(wire, 4, headerLen);
        ByteBuffer buf = ByteBuffer.wrap(wire);
        buf.position(4 + headerLen).limit(wire.length);
        ByteBuffer body = buf.slice().asReadOnlyBuffer();
        return new DecodedResponse(
                d.status,
                copyDecodedHeaders(d.headers),
                copyDecodedMetadata(d.metadata),
                body,
                copyValidationErrors(d.validationErrors));
    }

    static Map<String, String> copyDecodedMetadata(Map<String, String> metadata) {
        return metadata == null ? Map.of() : Map.copyOf(metadata);
    }

    private static Map<String, Object> copyDecodedHeaders(Map<String, Object> headers) {
        if (headers == null || headers.isEmpty()) {
            return Map.of();
        }
        // Fast path: no multi-value (List) headers -- the common case for HTTP
        // responses (single content-type, content-length, etag, etc.).  The
        // inner String values are already immutable, so Map.copyOf produces the
        // byte-identical destination MapN in one allocation -- no intermediate
        // LinkedHashMap.
        boolean hasMultiValue = false;
        for (Object v : headers.values()) {
            if (v instanceof java.util.List<?>) {
                hasMultiValue = true;
                break;
            }
        }
        if (!hasMultiValue) {
            return Map.copyOf(headers);
        }
        // Slow path (multi-value headers like set-cookie): deep-copy the mutable
        // inner ArrayList<String> instances to immutable List<String>, then
        // Map.copyOf the outer.  Two allocations are required here because
        // the inner Lists must be made immutable (locked by
        // decodeResponse_publicCollectionsAreImmutableCopies in VesperaWireTest).
        java.util.LinkedHashMap<String, Object> copy = new java.util.LinkedHashMap<>(headers.size());
        headers.forEach((key, value) -> copy.put(key,
                value instanceof java.util.List<?> list ? java.util.List.copyOf(list) : value));
        return Map.copyOf(copy);
    }

    private static java.util.List<Map<String, Object>> copyValidationErrors(
            java.util.List<Map<String, Object>> validationErrors) {
        if (validationErrors == null) {
            return null;
        }
        java.util.ArrayList<Map<String, Object>> copy = new java.util.ArrayList<>(validationErrors.size());
        for (Map<String, Object> error : validationErrors) {
            // Not Map.copyOf: an entry may carry a null (JSON null, or a nested
            // value the decoder does not materialise), which Map.copyOf rejects
            // with an NPE that surfaced as "malformed wire".
            copy.add(java.util.Collections.unmodifiableMap(new java.util.LinkedHashMap<>(error)));
        }
        return java.util.List.copyOf(copy);
    }
}
