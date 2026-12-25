package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.nio.charset.Charset;
import java.nio.charset.IllegalCharsetNameException;
import java.nio.charset.StandardCharsets;
import java.nio.charset.UnsupportedCharsetException;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import org.jspecify.annotations.NullMarked;
import org.jspecify.annotations.Nullable;

import com.devfive.vespera.bridge.VesperaBridge.DecodedResponse;

/**
 * Response of a {@link VesperaClient} request: status, headers, raw body and
 * the hoisted {@code 422} validation errors.
 *
 * <p>The body is exposed as bytes or text only — the bridge never parses
 * domain JSON (Rust owns the business logic). Hand {@link #bodyBytes()} /
 * {@link #bodyString()} to whatever JSON mapper the application already uses.
 *
 * <p>Header values follow the wire's Latin-1 mapping (one {@code char} per
 * header byte, see {@link WireHeaderStringSupport}); ASCII values read as-is.
 * Instances are immutable and thread-safe.
 */
@NullMarked
public final class VesperaResponse {

    private final int status;
    private final Map<String, Object> headers;
    private final Map<String, String> metadata;
    private final @Nullable List<Map<String, Object>> validationErrors;
    /** Holds the body from {@link #bodyOffset} on. Never exposed: only a read-only view or a copy of the body is. */
    private final byte[] bodyArray;
    private final int bodyOffset;
    private final int bodyLength;

    /**
     * A response whose body bytes are {@code bodyArray[bodyOffset ..
     * bodyOffset + bodyLength)}. The array must belong to this response alone:
     * nothing writes it afterwards and it is never handed out. The maps and
     * the list are immutable.
     */
    VesperaResponse(int status, Map<String, Object> headers, Map<String, String> metadata,
            @Nullable List<Map<String, Object>> validationErrors,
            byte[] bodyArray, int bodyOffset, int bodyLength) {
        Objects.checkFromIndexSize(bodyOffset, bodyLength, bodyArray.length);
        this.status = status;
        this.headers = headers;
        this.metadata = metadata;
        this.validationErrors = validationErrors;
        this.bodyArray = bodyArray;
        this.bodyOffset = bodyOffset;
        this.bodyLength = bodyLength;
    }

    /** This response with another body, the first {@code length} bytes of {@code array}. */
    VesperaResponse withBody(byte[] array, int length) {
        return new VesperaResponse(status, headers, metadata, validationErrors, array, 0, length);
    }

    /** HTTP status code the Rust router answered. */
    public int status() {
        return status;
    }

    /** Whether {@link #status()} is {@code 2xx}. */
    public boolean isSuccessful() {
        return status >= 200 && status < 300;
    }

    /**
     * All response headers, keyed by lower-case name. A value is a
     * {@link String} (single-valued) or a {@code List<String>} (repeated,
     * e.g. {@code set-cookie}). Immutable.
     */
    public Map<String, Object> headers() {
        return headers;
    }

    /**
     * First value of header {@code name} (case-insensitive), or {@code null}
     * when the response does not carry it.
     */
    public @Nullable String header(String name) {
        Object value = rawHeader(name);
        if (value instanceof List<?> list) {
            return list.isEmpty() ? null : (String) list.get(0);
        }
        return (String) value;
    }

    /** Every value of header {@code name} (case-insensitive); empty when absent. */
    public List<String> headerValues(String name) {
        Object value = rawHeader(name);
        if (value == null) {
            return List.of();
        }
        if (value instanceof List<?> list) {
            @SuppressWarnings("unchecked")
            List<String> values = (List<String>) list;
            return values;
        }
        return List.of((String) value);
    }

    private @Nullable Object rawHeader(String name) {
        Objects.requireNonNull(name, "name");
        Object value = headers.get(name);
        return value != null ? value : headers.get(name.toLowerCase(Locale.ROOT));
    }

    /** The {@code content-type} header, or {@code null}. */
    public @Nullable String contentType() {
        return header("content-type");
    }

    /** Read-only, zero-copy view of the body (position 0, limit = length). */
    public ByteBuffer body() {
        return ByteBuffer.wrap(bodyArray, bodyOffset, bodyLength).slice().asReadOnlyBuffer();
    }

    /** The body as an owned {@code byte[]} copy. */
    public byte[] bodyBytes() {
        return Arrays.copyOfRange(bodyArray, bodyOffset, bodyOffset + bodyLength);
    }

    /**
     * The body decoded with the {@code charset} parameter of
     * {@code content-type}, falling back to UTF-8 when it is absent or
     * unknown.
     */
    public String bodyString() {
        return bodyString(charsetOf(contentType()));
    }

    /** The body decoded with {@code charset}. */
    public String bodyString(Charset charset) {
        Objects.requireNonNull(charset, "charset");
        // Decodes in bulk and in place; Charset.decode on the read-only body view
        // (hasArray() == false) went byte by byte into a CharBuffer and then copied
        // it again. Malformed input is replaced the same way.
        return new String(bodyArray, bodyOffset, bodyLength, charset);
    }

    /**
     * Validation failures hoisted from a {@code 422} response
     * ({@code Validated<T>} on the Rust side) — each entry typically carries
     * {@code path} and {@code message}. Empty for any other response.
     */
    public List<Map<String, Object>> validationErrors() {
        List<Map<String, Object>> errors = validationErrors;
        return errors == null ? List.of() : errors;
    }

    /** Whether the response carries hoisted validation errors. */
    public boolean hasValidationErrors() {
        List<Map<String, Object>> errors = validationErrors;
        return errors != null && !errors.isEmpty();
    }

    /** Vespera response metadata (e.g. {@code version}); immutable. */
    public Map<String, String> metadata() {
        return metadata;
    }

    /** Whether the Rust handler panicked (a {@code 500} with {@code panicked=true} metadata). */
    public boolean panicked() {
        return "true".equals(metadata.get("panicked"));
    }

    /**
     * Whether the handler <em>ran</em> but its response could not be delivered
     * (a {@code 500} with {@code handler_ran=true} metadata, e.g. the DIRECT
     * overflow stash refused the finished response). The request's side
     * effects happened: do not retry it blindly.
     *
     * @since 0.10.0
     */
    public boolean handlerRan() {
        return "true".equals(metadata.get("handler_ran"));
    }

    /** This response as a low-level {@link DecodedResponse}, which reads the same body. */
    public DecodedResponse decoded() {
        return new DecodedResponse(status, headers, metadata, body(), validationErrors);
    }

    @Override
    public String toString() {
        // Header NAMES only: values can carry session cookies and other secrets, and a
        // response is routinely logged whole.
        return "VesperaResponse{status=" + status
                + ", headerNames=" + headers.keySet()
                + ", bodyBytes=" + bodyLength + '}';
    }

    /**
     * The {@code charset} parameter of a media type, or UTF-8. A name the JVM
     * does not know falls back to UTF-8 (decoding a response); a request body
     * must not use that fallback, see {@link VesperaRequest#body(String, String)}.
     */
    static Charset charsetOf(@Nullable String contentType) {
        long range = charsetRange(contentType);
        if (range < 0) {
            return StandardCharsets.UTF_8;
        }
        int start = (int) (range >>> 32);
        int end = (int) range;
        if (end - start == 5 && contentType.regionMatches(true, start, "utf-8", 0, 5)) {
            return StandardCharsets.UTF_8; // the common case: no substring, no lookup
        }
        try {
            return Charset.forName(contentType.substring(start, end));
        } catch (IllegalCharsetNameException | UnsupportedCharsetException e) {
            return StandardCharsets.UTF_8;
        }
    }

    /**
     * Whether {@code contentType} names no charset at all, or exactly {@code utf-8} (any
     * case): the two cases a UTF-8 body needs no charset lookup for (and no substring).
     */
    static boolean declaresUtf8OrNoCharset(@Nullable String contentType) {
        long range = charsetRange(contentType);
        if (range < 0) {
            return true;
        }
        int start = (int) (range >>> 32);
        return (int) range - start == 5 && contentType.regionMatches(true, start, "utf-8", 0, 5);
    }

    /** The raw (unquoted) {@code charset=} parameter of a media type, or {@code null} when absent. */
    @Nullable
    static String charsetParameter(@Nullable String contentType) {
        long range = charsetRange(contentType);
        return range < 0 ? null : contentType.substring((int) (range >>> 32), (int) range);
    }

    /**
     * Where the {@code charset=} value sits in {@code contentType}, as
     * {@code start << 32 | end}, or {@code -1} when absent — an index scan
     * with the exact semantics of the former
     * {@code split(";")} / {@code trim()} / {@code substring} parse: the first
     * {@code ;}-separated segment (the media type included) that starts, after
     * trimming chars {@code <= ' '}, with {@code charset=} (any case); its value
     * trimmed, one pair of surrounding double quotes removed.
     */
    private static long charsetRange(@Nullable String contentType) {
        if (contentType == null) {
            return -1;
        }
        int length = contentType.length();
        int segment = 0;
        while (segment <= length) {
            int semi = contentType.indexOf(';', segment);
            int segmentEnd = semi < 0 ? length : semi;
            int s = segment;
            int e = segmentEnd;
            while (s < e && contentType.charAt(s) <= ' ') {
                s++;
            }
            while (e > s && contentType.charAt(e - 1) <= ' ') {
                e--;
            }
            if (e - s >= 8 && contentType.regionMatches(true, s, "charset=", 0, 8)) {
                int v = s + 8;
                while (v < e && contentType.charAt(v) <= ' ') {
                    v++;
                }
                if (e - v >= 2 && contentType.charAt(v) == '"' && contentType.charAt(e - 1) == '"') {
                    v++;
                    e--;
                }
                return ((long) v << 32) | e;
            }
            if (semi < 0) {
                break;
            }
            segment = semi + 1;
        }
        return -1;
    }
}
