package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.atomic.AtomicBoolean;

import com.devfive.vespera.bridge.VesperaBridge.DecodedResponse;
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
    static final int MAX_HEADER_BUFFER_BYTES = 64 * 1024 * 1024;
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
     * The reusable encode buffer for {@link #fillHeaderJson} lives in this
     * thread's {@link BridgeThreadState} ({@code header}). Reset (size cleared,
     * capacity preserved) per call and filled byte-direct — no per-call
     * encoder object. A buffer one request grew past
     * {@link #HEADER_RETAIN_CAPACITY} is dropped right after use; a grown one
     * decays back once requests stop needing it. A virtual thread never pools
     * (a {@code ThreadLocal} would bind to the virtual thread): it gets one
     * buffer sized from {@link #virtualHeaderHint}, so a typical header never
     * regrows it.
     */
    private static volatile int virtualHeaderHint = HEADER_INITIAL_CAPACITY;

    /**
     * Drop this thread's reusable wire-header encoder buffer. Intended for
     * servlet-container shutdown/redeploy hooks; normal request handling keeps
     * the pool hot and must not call this per request.
     */
    static void clearCurrentThreadBuffers() {
        BridgeThreadState state = BridgeThreadState.peek();
        if (state != null) {
            state.header = null;
        }
    }

    static int currentHeaderBufferCapacityForTest() {
        BridgeThreadState state = BridgeThreadState.current();
        if (state.header == null) {
            headerBuffer(state);
        }
        return state.header.capacity();
    }

    static int virtualHeaderHintForTest() {
        return virtualHeaderHint;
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
            return assembleWire(hdr.backingArray(), hdr.length(), body != null ? body : EMPTY_BODY);
        } finally {
            shrinkHeaderBufferIfOversized(hdr);
        }
    }

    static byte[] encodeRequest(
            String appName,
            String method,
            String path,
            CharSequence query,
            HeaderSource headers,
        byte[] body) {
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            return assembleWire(hdr.backingArray(), hdr.length(), body != null ? body : EMPTY_BODY);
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
                    hdr.backingArray(), hdr.length(), body != null ? body : EMPTY_BODY, target);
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
                    hdr.backingArray(), hdr.length(), body != null ? body : EMPTY_BODY, target);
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
     * {@link #encodeRequest(String, String, String, CharSequence, HeaderSource, byte[])}
     * for a body of {@code bodyLength} bytes that {@code body} copies straight
     * into the wire array (e.g. from a pooled buffer), so no body-sized
     * {@code byte[]} is materialised first.
     */
    static byte[] encodeRequest(String appName, String method, String path, CharSequence query,
            HeaderSource headers, int bodyLength, BodyWriter body) {
        BridgeInputChecks.requireRequest(method, path);
        ExposedByteArrayOutputStream hdr = fillHeaderJson(appName, method, path, query, headers);
        try {
            int headerLen = hdr.length();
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

    // Precomputed ASCII literals of the fixed JSON structure (adjacent
    // constants merged), copied with one System.arraycopy each.
    private static final byte[] PREFIX_GET = prefixWithMethod("GET");
    private static final byte[] PREFIX_POST = prefixWithMethod("POST");
    private static final byte[] PREFIX_PUT = prefixWithMethod("PUT");
    private static final byte[] PREFIX_PATCH = prefixWithMethod("PATCH");
    private static final byte[] PREFIX_DELETE = prefixWithMethod("DELETE");
    private static final byte[] PREFIX_HEAD = prefixWithMethod("HEAD");
    private static final byte[] PREFIX_OPTIONS = prefixWithMethod("OPTIONS");
    private static final byte[] PREFIX = ExposedByteArrayOutputStream.ascii("{\"v\":" + WIRE_VERSION + ",\"method\":");
    private static final byte[] PATH_KEY = ExposedByteArrayOutputStream.ascii(",\"path\":");
    private static final byte[] HEADERS_KEY = ExposedByteArrayOutputStream.ascii(",\"headers\":{");
    private static final byte[] APP_KEY = ExposedByteArrayOutputStream.ascii(",\"app\":\"");
    private static final byte[] REMOTE_ADDR_KEY = ExposedByteArrayOutputStream.ascii(",\"remote_addr\":\"");
    private static final byte[] SCHEME_KEY = ExposedByteArrayOutputStream.ascii(",\"scheme\":\"");
    private static final byte[] SCHEME_HTTP = ExposedByteArrayOutputStream.ascii(",\"scheme\":\"http\"");
    private static final byte[] SCHEME_HTTPS = ExposedByteArrayOutputStream.ascii(",\"scheme\":\"https\"");
    private static final byte[] PRINCIPAL_KEY = ExposedByteArrayOutputStream.ascii(",\"principal\":{\"name\":\"");
    private static final byte[] AUTHORITIES_KEY = ExposedByteArrayOutputStream.ascii(",\"authorities\":[");
    private static final byte[] ATTRIBUTES_KEY = ExposedByteArrayOutputStream.ascii(",\"attributes\":{");

    /** {@code {"v":1,"method":"<METHOD>","path":} for a method that needs no escaping. */
    private static byte[] prefixWithMethod(String method) {
        return ExposedByteArrayOutputStream.ascii(
                "{\"v\":" + WIRE_VERSION + ",\"method\":\"" + method + "\",\"path\":");
    }

    /**
     * Internal: the shared prologue of both {@link #fillHeaderJson}
     * overloads — the opening brace, the {@code "v"} version digit, and the
     * {@code "method"} / {@code "path"} fields, in that exact order.  The
     * caller supplies the {@code "headers"} block and then calls
     * {@link #finishHeaderJson}.  The common methods take one merged literal
     * for everything up to the path value.
     */
    private static void beginHeaderJson(ExposedByteArrayOutputStream buf, String method,
            String path, CharSequence query) {
        Objects.requireNonNull(method, "method");
        Objects.requireNonNull(path, "path");
        byte[] prefix = switch (method) {
            case "GET" -> PREFIX_GET;
            case "POST" -> PREFIX_POST;
            case "PUT" -> PREFIX_PUT;
            case "PATCH" -> PREFIX_PATCH;
            case "DELETE" -> PREFIX_DELETE;
            case "HEAD" -> PREFIX_HEAD;
            case "OPTIONS" -> PREFIX_OPTIONS;
            default -> null;
        };
        if (prefix != null) {
            buf.putBytes(prefix);
        } else {
            buf.putBytes(PREFIX);
            writeJsonString(buf, method);
            buf.putBytes(PATH_KEY);
        }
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
            buf.putBytes(APP_KEY);
            writeJsonStringBody(buf, normalizedAppName);
            buf.put('"');
        }
        buf.put('}');
    }

    /**
     * Internal: serialise the wire request header JSON
     * <strong>byte-direct</strong> into this thread's reusable encode buffer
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
                buf.putBytes(HEADERS_KEY);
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
     * into the buffer itself (it is the {@link VesperaBridge.HeaderSink})
     * instead of iterating a {@link Map}.
     */
    static ExposedByteArrayOutputStream fillHeaderJson(String appName, String method,
            String path, CharSequence query, HeaderSource headers) {
        return fillHeaderJson(null, appName, method, path, query, headers);
    }

    /**
     * {@link #fillHeaderJson(String, String, String, CharSequence, HeaderSource)}
     * into {@code state}'s encode buffer ({@code null}: look it up), for a
     * caller that already holds this thread's {@link BridgeThreadState}.
     */
    static ExposedByteArrayOutputStream fillHeaderJson(BridgeThreadState state, String appName,
            String method, String path, CharSequence query, HeaderSource headers) {
        String normalizedAppName = normalizedAppName(appName);
        ExposedByteArrayOutputStream buf = state != null ? headerBuffer(state) : reusableHeaderBuffer();
        buf.filling = true;
        try {
            beginHeaderJson(buf, method, path, query);
            if (headers != null) {
                buf.headersStarted = false;
                headers.writeTo(buf);
                if (buf.headersStarted) {
                    buf.put('}');
                }
                writeRemoteAddr(buf, headers);
                writeScheme(buf, headers.scheme());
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
        buf.putBytes(PRINCIPAL_KEY);
        writeJsonStringBody(buf, principal.name());
        buf.put('"');
        boolean full = false;
        if (!principal.authorities().isEmpty()) {
            int open = buf.length();
            buf.putBytes(AUTHORITIES_KEY);
            int written = 0;
            for (String authority : principal.authorities()) {
                if (written == VesperaPrincipal.MAX_ENTRIES) {
                    break;
                }
                int before = buf.length();
                if (written != 0) {
                    buf.put(',');
                }
                writeJsonString(buf, authority);
                if (full = buf.length() > limit) {
                    buf.truncate(before);
                    break;
                }
                written++;
            }
            closeOrDrop(buf, written, open, ']');
        }
        boolean attributesDropped = full && !principal.attributes().isEmpty();
        if (!full && !principal.attributes().isEmpty()) {
            int open = buf.length();
            buf.putBytes(ATTRIBUTES_KEY);
            int written = 0;
            for (Map.Entry<String, String> e : principal.attributes().entrySet()) {
                if (written == VesperaPrincipal.MAX_ENTRIES) {
                    break;
                }
                int before = buf.length();
                if (written != 0) {
                    buf.put(',');
                }
                writeJsonString(buf, e.getKey());
                buf.put(':');
                writeJsonString(buf, e.getValue());
                if (full = buf.length() > limit) {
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

    /**
     * The client address the Rust side parses as a socket address:
     * {@code ,"remote_addr":"host:port"}. A {@link SplitRemoteAddr} source
     * hands host and port over separately, so no joined {@code host:port}
     * string is built per request; the bytes are identical.
     */
    private static void writeRemoteAddr(ExposedByteArrayOutputStream buf, HeaderSource headers) {
        if (headers instanceof SplitRemoteAddr split) {
            String host = split.remoteHost();
            if (host != null) {
                buf.putBytes(REMOTE_ADDR_KEY);
                writeJsonStringBody(buf, host);
                buf.put(':');
                buf.putDecimal(split.remotePort());
                buf.put('"');
            }
            return;
        }
        String value = headers.remoteAddr();
        if (value != null) {
            buf.putBytes(REMOTE_ADDR_KEY);
            writeJsonStringBody(buf, value);
            buf.put('"');
        }
    }

    private static void writeScheme(ExposedByteArrayOutputStream buf, String scheme) {
        if (scheme == null) {
            return;
        }
        if ("https".equals(scheme)) {
            buf.putBytes(SCHEME_HTTPS);
        } else if ("http".equals(scheme)) {
            buf.putBytes(SCHEME_HTTP);
        } else {
            buf.putBytes(SCHEME_KEY);
            writeJsonStringBody(buf, scheme);
            buf.put('"');
        }
    }

    /**
     * A {@link HeaderSource} whose client address is a host (IPv6 already
     * bracketed) plus a port ({@code > 0}); {@link #remoteHost()} is
     * {@code null} when there is none.
     */
    interface SplitRemoteAddr {
        String remoteHost();

        int remotePort();
    }

    /** The app name as Rust sees it: ASCII-trimmed, {@code null} when nothing is left. */
    static String normalizedAppName(String appName) {
        String trimmed = AppNames.trimAscii(appName);
        return trimmed == null || trimmed.isEmpty() ? null : trimmed;
    }

    /** This thread's encode buffer (a hint-sized fresh one on a virtual thread). */
    static ExposedByteArrayOutputStream reusableHeaderBuffer() {
        if (VesperaDirectBufferPool.currentThreadIsVirtual()) {
            ExposedByteArrayOutputStream buf = new ExposedByteArrayOutputStream(virtualHeaderHint);
            buf.virtualThread = true;
            return buf;
        }
        return headerBuffer(BridgeThreadState.current());
    }

    /** {@code state}'s encode buffer, cleared; a fresh, unpooled one while it is filling (re-entry). */
    static ExposedByteArrayOutputStream headerBuffer(BridgeThreadState state) {
        ExposedByteArrayOutputStream buf = state.header;
        if (buf != null && buf.filling) {
            // Re-entered from a callback of the encode in progress on this
            // thread: leave that buffer alone (this one is not pooled).
            return new ExposedByteArrayOutputStream(HEADER_INITIAL_CAPACITY);
        }
        if (buf == null || buf.capacity() > HEADER_RETAIN_CAPACITY) {
            buf = new ExposedByteArrayOutputStream(state.headerDecay.shrunkTo(HEADER_INITIAL_CAPACITY));
            buf.owner = state;
            state.header = buf;
        } else {
            buf.clear();
        }
        return buf;
    }

    /**
     * Retention bookkeeping once the header in {@code buf} has been consumed
     * (the caller's {@code assembleWire} / {@code assembleInto} /
     * {@code dispatchBytes} ran, so replacing the buffer is safe): a pooled
     * buffer one pathologically large header grew past
     * {@link #HEADER_RETAIN_CAPACITY} is dropped immediately, and a grown one
     * shrinks after a quiet period ({@link BridgeThreadState.Decay}) whose
     * requests each used at most a quarter of it. A virtual thread's buffer feeds the size
     * hint the next one starts from.
     */
    static void shrinkHeaderBufferIfOversized(ExposedByteArrayOutputStream buf) {
        BridgeThreadState owner = buf.owner;
        if (owner == null) {
            if (buf.virtualThread) {
                adjustVirtualHeaderHint(buf.length());
            }
            return;
        }
        if (owner.header != buf) {
            return;
        }
        int capacity = buf.capacity();
        if (capacity > HEADER_RETAIN_CAPACITY
                || owner.headerDecay.observe(capacity, buf.length(), HEADER_INITIAL_CAPACITY, Integer.MAX_VALUE,
                        owner.clock) != capacity) {
            // The handler may have run already: nothing may fail here any
            // more, so the smaller buffer is allocated by the next encode.
            owner.header = null;
        }
    }

    /**
     * Track the header sizes virtual threads encode: grow the hint to hold the
     * last one (at most {@link #HEADER_RETAIN_CAPACITY}), halve it when a header
     * used no more than a quarter of it. Racy by design (a plain hint).
     */
    private static void adjustVirtualHeaderHint(int used) {
        int hint = virtualHeaderHint;
        if (used > hint) {
            virtualHeaderHint = Math.min(HEADER_RETAIN_CAPACITY, BridgeThreadState.Decay.powerOfTwoAtLeast(used));
        } else if (used <= hint / 4 && hint > HEADER_INITIAL_CAPACITY) {
            virtualHeaderHint = hint / 2;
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
    static void writeJsonString(ExposedByteArrayOutputStream out, String s) {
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
            ExposedByteArrayOutputStream out, String path, CharSequence query) {
        if (query == null || query.length() == 0) {
            writeJsonString(out, path);
            return;
        }
        out.put('"');
        writeJsonStringBody(out, path);
        out.put('?');
        if (query instanceof String q) {
            writeJsonStringBody(out, q);
        } else {
            // A builder (VesperaRequest's query): escaped straight from its
            // chars, no toString() copy per request.
            for (int i = 0, n = query.length(); i < n; i++) {
                char c = query.charAt(i);
                if (c >= 0x20 && c < 0x80 && c != '"' && c != '\\') {
                    out.put(c);
                } else {
                    i = writeEscaped(out, query, i, c);
                }
            }
        }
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
    static void writeJsonStringBody(ExposedByteArrayOutputStream out, String s) {
        // Accumulate runs of verbatim ASCII chars ([0x20, 0x80) minus " and \)
        // and flush each run as ONE bulk write through putAsciiSlice, instead
        // of paying a per-char bound check via put(int). Mirrors the Rust-side
        // wire/header_write.rs::write_json_string bulk-run amortisation. The
        // escape / UTF-8 slow path lives in writeEscaped, so this loop stays
        // small enough for the JIT to inline at every call site.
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
            i = writeEscaped(out, s, i, c);
            runStart = i + 1;
        }
        if (n > runStart) {
            out.putAsciiSlice(s, runStart, n);
        }
    }

    /**
     * The slow path of {@link #writeJsonStringBody}: write the escape / UTF-8
     * bytes of {@code c = s.charAt(i)} and return the index of the last char
     * consumed ({@code i + 1} for a surrogate pair, else {@code i}).
     */
    private static int writeEscaped(ExposedByteArrayOutputStream out, CharSequence s, int i, char c) {
        if (c < 0x20) {
            out.put('\\');
            switch (c) {
                case '\b' -> out.put('b');
                case '\t' -> out.put('t');
                case '\n' -> out.put('n');
                case '\f' -> out.put('f');
                case '\r' -> out.put('r');
                default -> {
                    out.put('u');
                    out.put('0');
                    out.put('0');
                    out.put(HEX[(c >> 4) & 0xF]);
                    out.put(HEX[c & 0xF]);
                }
            }
        } else if (c < 0x80) {
            // ASCII " or \\ — the only verbatim-path exclusions in the
            // [0x20, 0x80) range.
            out.put('\\');
            out.put(c);
        } else if (c < 0x800) {
            out.put(0xC0 | (c >> 6));
            out.put(0x80 | (c & 0x3F));
        } else if (Character.isHighSurrogate(c)
                && i + 1 < s.length()
                && Character.isLowSurrogate(s.charAt(i + 1))) {
            int cp = Character.toCodePoint(c, s.charAt(++i));
            out.put(0xF0 | (cp >> 18));
            out.put(0x80 | ((cp >> 12) & 0x3F));
            out.put(0x80 | ((cp >> 6) & 0x3F));
            out.put(0x80 | (cp & 0x3F));
        } else if (Character.isSurrogate(c)) {
            // Unpaired UTF-16 surrogate (a lone high surrogate not followed by
            // a low surrogate, or a lone low surrogate). It names no Unicode
            // scalar value: the 3-byte sequence the BMP branch below would
            // produce is invalid UTF-8, and a `\uD800` JSON escape is rejected
            // by the Rust wire parser (a Rust String cannot hold it → 400
            // malformed wire). Emit U+FFFD (EF BF BD) instead — the client's
            // query / body encoding (VesperaClient.utf8) does the same, while
            // String.getBytes(UTF_8) would emit '?' — so the request still
            // reaches the handler.
            out.put(0xEF);
            out.put(0xBF);
            out.put(0xBD);
        } else {
            out.put(0xE0 | (c >> 12));
            out.put(0x80 | ((c >> 6) & 0x3F));
            out.put(0x80 | (c & 0x3F));
        }
        return i;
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
        if (metadata == null) {
            return Map.of();
        }
        // readStringMap hands out an immutable Map.of for 0-1 entries and a
        // LinkedHashMap nobody else holds for more: a read-only view suffices.
        return metadata instanceof java.util.LinkedHashMap
                ? java.util.Collections.unmodifiableMap(metadata) : Map.copyOf(metadata);
    }

    /**
     * The decoded headers as a read-only view of the decoder's own map (no
     * copy; nobody else holds it), in wire order; multi-value lists are
     * wrapped read-only in place.
     */
    private static Map<String, Object> copyDecodedHeaders(Map<String, Object> headers) {
        if (headers == null || headers.isEmpty()) {
            return Map.of();
        }
        if (!(headers instanceof java.util.LinkedHashMap)) {
            return Map.copyOf(headers);
        }
        for (Map.Entry<String, Object> e : headers.entrySet()) {
            if (e.getValue() instanceof java.util.List<?> list) {
                e.setValue(java.util.Collections.unmodifiableList(list));
            }
        }
        return java.util.Collections.unmodifiableMap(headers);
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
