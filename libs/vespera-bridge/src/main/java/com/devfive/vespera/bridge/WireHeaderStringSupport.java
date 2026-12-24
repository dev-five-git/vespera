package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;

/**
 * Shared string/canonical-key helpers for {@link WireHeaderReader}.
 *
 * <p><strong>Header-value charset contract (Latin-1).</strong> HTTP header
 * values are byte strings; servlet containers expose them as ISO-8859-1
 * {@code String}s (one byte → one char {@code U+0000–U+00FF}) and write
 * response header chars back the same way. The wire header is UTF-8 JSON, so
 * the bytes travel as those chars:
 * <ul>
 *   <li><em>Request:</em> the proxy forwards the container's string unchanged
 *       (JSON-encoded as UTF-8); Rust maps a value whose chars are all
 *       {@code <= U+00FF} back to one byte per char — the raw bytes the
 *       client sent. A value containing any wider char keeps its UTF-8
 *       encoding (non-servlet producers sending UTF-8 text).</li>
 *   <li><em>Response:</em> Rust emits every value byte as the char with the
 *       same code point (bytes {@code >= 0x80} included — they used to be
 *       dropped), so {@code HttpServletResponse.addHeader} restores the exact
 *       bytes, e.g. a UTF-8 {@code Content-Disposition} filename.</li>
 * </ul>
 * ASCII values are unaffected in both directions. Header names are ASCII
 * tokens and never remapped.
 */
final class WireHeaderStringSupport {

    /** Smallest per-thread scratch kept (header JSON copies, direct strings). */
    static final int SCRATCH_FLOOR = 512;
    /** Largest header JSON / string copied through the per-thread scratch. */
    static final int DIRECT_STRING_SCRATCH_MAX = 8 * 1024;

    /**
     * Canonical wire-header names indexed by their byte length; row {@code n} holds only
     * {@code n}-byte names, so the row index reproduces the old {@code switch (len)} gate.
     * Candidates within a row are distinct literals and therefore mutually exclusive, so
     * iteration order cannot change the result. Rows store the interned literals themselves,
     * so a match hands back the identical {@code String} instance on every call.
     */
    private static final String[][] CANONICAL_BY_LEN = new String[33][];

    static {
        CANONICAL_BY_LEN[4] = new String[] {"etag", "date", "vary", "path", "code"};
        CANONICAL_BY_LEN[5] = new String[] {"allow"};
        CANONICAL_BY_LEN[6] = new String[] {"server"};
        CANONICAL_BY_LEN[7] = new String[] {"version", "message", "expires"};
        CANONICAL_BY_LEN[8] = new String[] {"location", "panicked"};
        CANONICAL_BY_LEN[10] = new String[] {"set-cookie", "connection"};
        CANONICAL_BY_LEN[11] = new String[] {"retry-after"};
        CANONICAL_BY_LEN[12] = new String[] {"content-type", "x-request-id"};
        CANONICAL_BY_LEN[13] = new String[] {"cache-control", "last-modified", "accept-ranges"};
        CANONICAL_BY_LEN[14] = new String[] {WireHeaderStringSupport.CONTENT_LENGTH};
        CANONICAL_BY_LEN[15] = new String[] {"x-frame-options", "referrer-policy"};
        CANONICAL_BY_LEN[16] = new String[] {"content-encoding", "content-language", "www-authenticate"};
        CANONICAL_BY_LEN[19] = new String[] {"content-disposition"};
        CANONICAL_BY_LEN[22] = new String[] {"x-content-type-options", "access-control-max-age"};
        CANONICAL_BY_LEN[25] = new String[] {"strict-transport-security"};
        CANONICAL_BY_LEN[27] = new String[] {"access-control-allow-origin"};
        CANONICAL_BY_LEN[28] = new String[] {"access-control-allow-methods", "access-control-allow-headers"};
        CANONICAL_BY_LEN[29] = new String[] {"access-control-expose-headers"};
        CANONICAL_BY_LEN[32] = new String[] {"access-control-allow-credentials"};
    }

    /** The ASCII bytes of {@link #CANONICAL_BY_LEN}, for {@link WireWords#holds}. */
    private static final byte[][][] CANONICAL_BYTES_BY_LEN = new byte[CANONICAL_BY_LEN.length][][];

    static {
        for (int len = 0; len < CANONICAL_BY_LEN.length; len++) {
            String[] row = CANONICAL_BY_LEN[len];
            if (row != null) {
                byte[][] bytes = new byte[row.length][];
                for (int i = 0; i < row.length; i++) {
                    bytes[i] = row[i].getBytes(StandardCharsets.US_ASCII);
                }
                CANONICAL_BYTES_BY_LEN[len] = bytes;
            }
        }
    }

    /** Every canonical name, for tests (row {@code n} must hold only {@code n}-byte names). */
    static String[][] canonicalNamesByLength() {
        return CANONICAL_BY_LEN;
    }

    private WireHeaderStringSupport() {}

    /** The canonical {@code content-length} key instance (identity-compared by the reader). */
    static final String CONTENT_LENGTH = "content-length";

    /**
     * Common response header values by byte length, handed back as one shared
     * {@code String} instead of a fresh copy per response (row {@code n} holds
     * only {@code n}-byte values, so a miss costs one array load, or a few
     * byte compares that usually fail on the first byte).
     */
    private static final String[][] COMMON_VALUES_BY_LEN = new String[32][];
    /** The ASCII bytes of {@link #COMMON_VALUES_BY_LEN}, for {@link WireWords#holds}. */
    private static final byte[][][] COMMON_VALUE_BYTES_BY_LEN = new byte[32][][];

    static {
        String[] common = {
            "*", "0", "DENY", "gzip", "true", "bytes", "close", "origin", "nosniff",
            "no-cache", "no-store", "text/html", "text/plain", "SAMEORIGIN", "keep-alive",
            "no-referrer", "same-origin", "accept-encoding", "application/json",
            "text/event-stream", "application/x-ndjson", "application/octet-stream",
            "application/problem+json", "text/html; charset=utf-8", "text/plain; charset=utf-8",
            "Origin, Accept-Encoding", "application/json; charset=utf-8",
            "strict-origin-when-cross-origin", "no-cache, no-store", "max-age=0",
        };
        for (String value : common) {
            int len = value.length();
            String[] row = COMMON_VALUES_BY_LEN[len];
            byte[][] bytes = COMMON_VALUE_BYTES_BY_LEN[len];
            int n = row == null ? 0 : row.length;
            row = row == null ? new String[1] : java.util.Arrays.copyOf(row, n + 1);
            bytes = bytes == null ? new byte[1][] : java.util.Arrays.copyOf(bytes, n + 1);
            row[n] = value;
            bytes[n] = value.getBytes(StandardCharsets.US_ASCII);
            COMMON_VALUES_BY_LEN[len] = row;
            COMMON_VALUE_BYTES_BY_LEN[len] = bytes;
        }
    }

    /** Every common value, for tests (row {@code n} must hold only {@code n}-byte values). */
    static String[][] commonValuesByLength() {
        return COMMON_VALUES_BY_LEN;
    }

    /** The shared instance of the common value in {@code buf[start, start+len)}, else {@code null}. */
    static String commonValue(byte[] buf, int start, int len) {
        if (len >= COMMON_VALUE_BYTES_BY_LEN.length) {
            return null;
        }
        byte[][] candidates = COMMON_VALUE_BYTES_BY_LEN[len];
        if (candidates != null) {
            for (int i = 0; i < candidates.length; i++) {
                if (WireWords.holds(buf, start, candidates[i])) {
                    return COMMON_VALUES_BY_LEN[len][i];
                }
            }
        }
        return null;
    }

    /** {@link #commonValue(byte[], int, int)} for a {@link ByteBuffer} (absolute reads). */
    static String commonValue(ByteBuffer buf, int start, int len) {
        if (len >= COMMON_VALUES_BY_LEN.length) {
            return null;
        }
        String[] candidates = COMMON_VALUES_BY_LEN[len];
        if (candidates != null) {
            for (String candidate : candidates) {
                if (regionEquals(buf, start, candidate)) {
                    return candidate;
                }
            }
        }
        return null;
    }

    /**
     * Parse a {@code Content-Length} field value: optional surrounding
     * whitespace (space / tab) around 1–18 ASCII digits (so it cannot overflow
     * a {@code long}). Anything else — signs, lists, empty — returns {@code -1}.
     */
    static long parseContentLength(String value) {
        if (value == null) {
            return -1;
        }
        int start = 0;
        int end = value.length();
        while (start < end && isHttpWhitespace(value.charAt(start))) {
            start++;
        }
        while (end > start && isHttpWhitespace(value.charAt(end - 1))) {
            end--;
        }
        if (start == end || end - start > 18) {
            return -1;
        }
        long result = 0;
        for (int i = start; i < end; i++) {
            char c = value.charAt(i);
            if (c < '0' || c > '9') {
                return -1;
            }
            result = result * 10 + (c - '0');
        }
        return result;
    }

    /**
     * {@link #parseContentLength(String)} over raw ASCII bytes
     * {@code buf[start, start+len)} (a JSON string body without escapes), so
     * the reader parses the value without building a {@code String}.
     */
    static long parseContentLength(byte[] buf, int start, int len) {
        int s = start;
        int end = start + len;
        while (s < end && isHttpWhitespace((char) buf[s])) {
            s++;
        }
        while (end > s && isHttpWhitespace((char) buf[end - 1])) {
            end--;
        }
        if (s == end || end - s > 18) {
            return -1;
        }
        long result = 0;
        for (int i = s; i < end; i++) {
            int c = buf[i];
            if (c < '0' || c > '9') {
                return -1;
            }
            result = result * 10 + (c - '0');
        }
        return result;
    }

    /** {@link #parseContentLength(byte[], int, int)} for a {@link ByteBuffer} (absolute reads). */
    static long parseContentLength(ByteBuffer buf, int start, int len) {
        int s = start;
        int end = start + len;
        while (s < end && isHttpWhitespace((char) buf.get(s))) {
            s++;
        }
        while (end > s && isHttpWhitespace((char) buf.get(end - 1))) {
            end--;
        }
        if (s == end || end - s > 18) {
            return -1;
        }
        long result = 0;
        for (int i = s; i < end; i++) {
            int c = buf.get(i);
            if (c < '0' || c > '9') {
                return -1;
            }
            result = result * 10 + (c - '0');
        }
        return result;
    }

    private static boolean isHttpWhitespace(char c) {
        return c == ' ' || c == '\t';
    }

    static void clearCurrentThreadBuffers() {
        BridgeThreadState state = BridgeThreadState.peek();
        if (state != null) {
            state.scratch = null;
            state.scratchInUse = false;
        }
    }

    // Below: ISO_8859_1, not US_ASCII, for bytes the caller knows are ASCII. The
    // String is the same, and its constructor does not scan for others first.

    static String readAsciiString(ByteBuffer buf, int start, int len) {
        if (buf.hasArray()) {
            return readAsciiString(buf.array(), buf.arrayOffset() + start, len);
        }
        if (len <= DIRECT_STRING_SCRATCH_MAX) {
            return readAsciiString(buf, start, len, directStringScratch(len));
        }
        byte[] tmp = new byte[len];
        buf.get(start, tmp, 0, len);
        return readAsciiString(tmp, 0, len);
    }

    /** A direct-buffer string of at most {@code scratch.length} bytes, copied through {@code scratch}. */
    static String readAsciiString(ByteBuffer buf, int start, int len, byte[] scratch) {
        buf.get(start, scratch, 0, len);
        return readAsciiString(scratch, 0, len);
    }

    static String readAsciiString(byte[] buf, int start, int len) {
        return new String(buf, start, len, StandardCharsets.ISO_8859_1);
    }

    static String canonicalKey(ByteBuffer buf, int start, int len) {
        String[] candidates = canonicalCandidates(len);
        if (candidates == null) return null;
        for (String candidate : candidates) {
            if (regionEquals(buf, start, candidate)) return candidate;
        }
        return null;
    }

    static String canonicalKey(byte[] buf, int start, int len) {
        String[] candidates = canonicalCandidates(len);
        if (candidates == null) return null;
        byte[][] bytes = CANONICAL_BYTES_BY_LEN[len];
        for (int i = 0; i < bytes.length; i++) {
            if (WireWords.holds(buf, start, bytes[i])) return candidates[i];
        }
        return null;
    }

    private static String[] canonicalCandidates(int len) {
        return (len >= 0 && len < CANONICAL_BY_LEN.length) ? CANONICAL_BY_LEN[len] : null;
    }

    static boolean regionEquals(ByteBuffer buf, int start, String literal) {
        for (int i = 0; i < literal.length(); i++) {
            if ((buf.get(start + i) & 0xFF) != literal.charAt(i)) {
                return false;
            }
        }
        return true;
    }

    static boolean regionEquals(byte[] buf, int start, String literal) {
        for (int i = 0; i < literal.length(); i++) {
            if ((buf[start + i] & 0xFF) != literal.charAt(i)) {
                return false;
            }
        }
        return true;
    }

    /** Slots of a pooled reader's learned-key table (a power of two). */
    static final int LEARNED_KEY_SLOTS = 32;
    /** Longest key a reader learns. */
    static final int LEARNED_KEY_MAX = 64;

    /**
     * The String of the plain-ASCII key at {@code buf[start, start + len)}: the
     * one {@code table} holds when it is that very key, else a new String,
     * remembered there. For the keys {@link #canonicalKey} does not know (an
     * application's own response header names), which repeat with every
     * response: a per-thread reader then allocates each name once instead of
     * once per response. Direct-mapped and bounded: a colliding key replaces
     * the older one, and a key longer than {@link #LEARNED_KEY_MAX} is never
     * kept.
     */
    static String learnedKey(String[] table, byte[] buf, int start, int len) {
        if (len == 0 || len > LEARNED_KEY_MAX) {
            return readAsciiString(buf, start, len);
        }
        int hash = len;
        for (int i = 0; i < len; i++) {
            hash = 31 * hash + buf[start + i];
        }
        int slot = (hash ^ hash >>> 16) & (LEARNED_KEY_SLOTS - 1);
        String known = table[slot];
        if (known != null && known.length() == len && regionEquals(buf, start, known)) {
            return known;
        }
        String fresh = readAsciiString(buf, start, len);
        table[slot] = fresh;
        return fresh;
    }

    /**
     * A scratch of at least {@code required} (at most
     * {@link #DIRECT_STRING_SCRATCH_MAX}) bytes for copying one direct-buffer
     * string: this thread's {@link BridgeThreadState} scratch, unless it holds
     * a header being parsed (or this is a virtual thread), then a fresh one.
     * The copy and the {@code String} construction happen back to back, so a
     * nested parse between two strings cannot disturb it.
     */
    static byte[] directStringScratch(int required) {
        return VesperaDirectBufferPool.currentThreadIsVirtual()
                ? new byte[required] : stringScratch(BridgeThreadState.current(), required);
    }

    /** {@link #directStringScratch} for a caller that holds this thread's {@code state}. */
    static byte[] stringScratch(BridgeThreadState state, int required) {
        if (state.scratchInUse) {
            return new byte[required];
        }
        byte[] scratch = state.scratch;
        if (scratch == null || scratch.length < required) {
            scratch = state.scratch = new byte[Math.min(DIRECT_STRING_SCRATCH_MAX,
                    Math.max(state.scratchDecay.shrunkTo(SCRATCH_FLOOR),
                            BridgeThreadState.Decay.powerOfTwoAtLeast(required)))];
        }
        return scratch;
    }
}
