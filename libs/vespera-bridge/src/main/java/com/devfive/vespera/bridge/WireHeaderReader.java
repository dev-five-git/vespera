package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.util.List;
import java.util.Map;
import java.util.function.BiConsumer;

/**
 * Zero-copy reader for the response wire header, used by the DIRECT
 * dispatch path to apply {@code status} + {@code headers} straight from
 * the pooled direct {@link ByteBuffer} — no intermediate {@code byte[]}
 * copy, no {@code DecodedResponse} object graph (maps / metadata / body
 * views), no per-call allocation beyond the header-value {@link String}s
 * the servlet API itself requires.
 *
 * <p>Reads bytes via absolute {@link ByteBuffer#get(int)} so a
 * direct buffer (no backing array, which a copy-free array-based parser
 * could not consume) is parsed in place.
 *
 * <p>Not a general JSON validator: it assumes the well-formed,
 * fixed-schema header produced by the Rust {@code serde_json} side. Only
 * the quote / backslash / control escapes and raw UTF-8 that
 * {@code serde_json} emits are handled. {@link #apply} reads only
 * {@code status}, {@code headers} and — for a {@code WireHeaderSinks.FlagSink} — the
 * {@code "panicked"} / {@code "handler_ran"} entries of {@code metadata}; every other field
 * ({@code v}, {@code validation_errors}, …) is skipped there. The full
 * decode ({@code metadata} and {@code validation_errors} included) is the
 * {@code DecodedResponse} path below.
 */
final class WireHeaderReader {

    /**
     * Drop this thread's direct-buffer string decode scratch. Intended for
     * servlet-container shutdown/redeploy cleanup; do not call per request.
     */
    static void clearCurrentThreadBuffers() {
        WireHeaderStringSupport.clearCurrentThreadBuffers();
    }

    private final ByteBuffer buf;
    // Not final: a pooled reader ({@link #borrow}) is re-bound per parse.
    // Package-private (as pos / end) for WireStringDecoder and WireHeaderDecoder.
    byte[] array;
    int pos;
    int end;
    /** The string scratch of this parse ({@link #stringScratch}), looked up on its first use. */
    private byte[] scratch;
    /** The thread state this reader is pooled in; {@code null} for an unpooled one. */
    private BridgeThreadState owner;
    /** Set while a pooled reader parses (a re-entrant parse gets a fresh reader). */
    private boolean inUse;
    /** Non-canonical keys a pooled reader has seen ({@link WireHeaderStringSupport#learnedKey}). */
    private String[] learned;

    private WireHeaderReader(ByteBuffer buf, int off, int len) {
        this.buf = buf;
        this.array = null;
        this.pos = off;
        this.end = off + len;
    }

    private WireHeaderReader(byte[] array, int off, int len) {
        this.buf = null;
        this.array = array;
        this.pos = off;
        this.end = off + len;
    }

    /**
     * {@code state}'s pooled reader (one per thread, re-bound per parse), or a
     * new one while that is parsing or without a {@code state}. Pair with
     * {@link #release()}.
     */
    private static WireHeaderReader borrow(BridgeThreadState state, byte[] buf, int off, int len) {
        WireHeaderReader r = state == null ? null : state.reader;
        if (r == null || r.inUse) {
            WireHeaderReader fresh = new WireHeaderReader(buf, off, len);
            if (state == null || r != null) {
                return fresh;
            }
            r = state.reader = fresh;
            r.owner = state;
        } else {
            r.array = buf;
            r.pos = off;
            r.end = off + len;
        }
        r.inUse = true;
        return r;
    }

    private void release() {
        inUse = false;
        array = null;
        scratch = null;
    }

    /**
     * {@link #apply(byte[], int, int, BiConsumer)} with {@code state}'s pooled
     * reader ({@code null}: with a new one).
     */
    static int applyPooled(BridgeThreadState state, byte[] buf, int off, int len,
            BiConsumer<String, String> headerSink) {
        WireHeaderReader r = borrow(state, buf, off, len);
        try {
            return applyInner(r, headerSink);
        } finally {
            r.release();
        }
    }

    /**
     * Whether {@link #array} is this thread's own scratch copy of the header:
     * nobody reads a byte of it again once the cursor is past it.
     */
    boolean ownsArray() {
        return owner != null && array == owner.scratch;
    }

    /**
     * Parse the header JSON in {@code buf[off .. off+len]} and apply
     * the headers via {@code headerSink} (invoked once per header value;
     * multiple times for multi-valued headers such as {@code set-cookie}).
     * Returns the parsed status — defaults to {@code 500} when the
     * {@code status} field is absent, matching {@code decodeResponse}.
     */
    static int apply(ByteBuffer buf, int off, int len, BiConsumer<String, String> headerSink) {
        return applyInner(new WireHeaderReader(buf, off, len), headerSink);
    }

    static int apply(byte[] buf, int off, int len, BiConsumer<String, String> headerSink) {
        return applyInner(new WireHeaderReader(buf, off, len), headerSink);
    }

    /**
     * Consume the {@code {"v":1,"status":NNN,"headers":{} every Rust response
     * header begins with and return {@code NNN}; {@code 0}, with nothing
     * consumed, when this one begins differently (or is not in an array).
     */
    int openHeaders() {
        int status = array != null ? WireWords.openedStatus(array, pos, end) : 0;
        if (status != 0) {
            pos += WireWords.OPENING_LENGTH;
        }
        return status;
    }

    /** Shared tokenizer body of both {@code apply} overloads (default status {@code 500}). */
    private static int applyInner(
            WireHeaderReader r,
            BiConsumer<String, String> headerSink) {
        int seen = 0;
        int status = r.openHeaders();
        if (status != 0) {
            seen = SEEN_BY_OPEN_HEADERS;
            r.applyHeaders(headerSink);
            if (WireWords.closesUnflagged(r.array, r.pos, r.end)) {
                return status;
            }
        } else {
            status = 500;
            r.requireObjectStart();
            r.beginObject();
        }
        int key;
        while ((key = r.nextRootKey()) != KEY_END) {
            seen = r.rejectDuplicateRootKey(seen, key);
            switch (key) {
                case KEY_STATUS -> status = r.readStatusCode();
                case KEY_HEADERS -> {
                    if (r.isObjectStart()) {
                        r.beginObject();
                        r.applyHeaders(headerSink);
                    } else {
                        r.skipValue();
                    }
                }
                // Only the `"panicked"` / `"handler_ran"` flags are looked for
                // (other entries are skipped unmaterialised), only when the sink wants them.
                case KEY_METADATA -> {
                    if (headerSink instanceof WireHeaderSinks.FlagSink flagSink) {
                        int flags = r.readMetadataFlags();
                        if ((flags & WireHeaderSinks.FLAG_PANICKED) != 0) {
                            flagSink.markPanicked();
                        }
                        if ((flags & WireHeaderSinks.FLAG_HANDLER_RAN) != 0) {
                            flagSink.markHandlerRan();
                        }
                    } else {
                        r.skipValue();
                    }
                }
                // KEY_OTHER: "v", "validation_errors", … — matched by
                // bytes, value skipped, never materialised.
                default -> r.skipValue();
            }
        }
        r.requireFullyConsumed();
        return status;
    }

    /**
     * Deliver the members of the entered {@code headers} object. Common names
     * are shared Strings ({@link #nextKeyCanonical}), not one per response.
     */
    private void applyHeaders(BiConsumer<String, String> headerSink) {
        String k;
        while ((k = nextKeyCanonical()) != null) {
            boolean contentLength = k == WireHeaderStringSupport.CONTENT_LENGTH
                    && headerSink instanceof WireHeaderSinks.ContentLengthSink;
            if (isArrayStart()) {
                beginArray();
                while (hasNextElement()) {
                    deliver(k, contentLength, headerSink);
                }
            } else {
                deliver(k, contentLength, headerSink);
            }
        }
    }

    /** Hand the next header value of {@code key} to {@code sink}. */
    private void deliver(String key, boolean contentLength, BiConsumer<String, String> sink) {
        if (contentLength) {
            ((WireHeaderSinks.ContentLengthSink) sink).acceptContentLength(readContentLength());
        } else {
            sink.accept(key, readString());
        }
    }

    /**
     * Parse a {@code content-length} string value straight from the bytes when
     * it is a plain ASCII run (always, for what Rust emits); an escaped one is
     * decoded first.
     */
    private long readContentLength() {
        skipWs();
        if (cur() != '"') {
            throw err("expected string");
        }
        int simpleLen = simpleAsciiRun(pos + 1);
        if (simpleLen < 0) {
            return WireHeaderStringSupport.parseContentLength(readString());
        }
        int start = pos + 1;
        pos = start + simpleLen + 1;
        return array != null
                ? WireHeaderStringSupport.parseContentLength(array, start, simpleLen)
                : WireHeaderStringSupport.parseContentLength(buf, start, simpleLen);
    }

    /**
     * Scan the metadata value for {@code "panicked":"true"} ({@link WireHeaderSinks#FLAG_PANICKED})
     * and {@code "handler_ran":"true"} ({@link WireHeaderSinks#FLAG_HANDLER_RAN}) without
     * materialising any other entry. Consumes the whole value.
     */
    int readMetadataFlags() {
        if (!isObjectStart()) {
            skipValue();
            return 0;
        }
        beginObject();
        int flags = 0;
        while (true) {
            skipWs();
            int c = cur();
            if (c == ',') {
                pos++;
                skipWs();
                c = cur();
            }
            if (c == '}') {
                pos++;
                return flags;
            }
            int keyAt = pos;
            long key = scanQuotedKey();
            int flag;
            if (key >= 0) {
                int at = (int) (key >>> 32);
                int len = (int) key;
                flag = len == 8 && regionEquals(at, "panicked") ? WireHeaderSinks.FLAG_PANICKED
                        : len == 11 && regionEquals(at, "handler_ran")
                                ? WireHeaderSinks.FLAG_HANDLER_RAN : 0;
            } else {
                // An escaped key (RFC 8259 allows "panicked"): decode it
                // rather than mistake it for an unrelated member.
                pos = keyAt;
                String name = readString();
                flag = "panicked".equals(name) ? WireHeaderSinks.FLAG_PANICKED
                        : "handler_ran".equals(name) ? WireHeaderSinks.FLAG_HANDLER_RAN : 0;
            }
            expect(':');
            if (flag != 0 && peek() == '"') {
                flags = "true".equals(readString()) ? flags | flag : flags & ~flag;
            } else {
                skipValue();
            }
        }
    }

    /** Decoded response-header components (see {@link #decode}). */
    static final class Decoded {
        int status = 500;
        Map<String, Object> headers;
        /** {@code Map.of()}, a one-entry {@code Map.of}, or a LinkedHashMap for 2+ keys (see decode()). */
        Map<String, String> metadata = Map.of();
        List<Map<String, Object>> validationErrors;
    }

    /**
     * Full decode of the response wire header for
     * {@link VesperaBridge#decodeResponse(byte[])} — {@code status},
     * {@code headers} ({@link String} or {@link List}&lt;String&gt; for
     * multi-valued names), {@code metadata}, and {@code validation_errors}.
     *
     * <p>Produces the well-formed, fixed-schema header the Rust {@code serde_json} side
     * emits: status defaults to {@code 500} when absent; {@code headers}
     * stays {@code null} when no header field is present; {@code metadata}
     * is always a (possibly empty) map; {@code validationErrors} is
     * {@code null} unless the {@code validation_errors} field is present;
     * unknown fields (incl. {@code v}) are skipped without materialising.
     */
    static Decoded decode(ByteBuffer buf, int off, int len) {
        return WireHeaderDecoder.decodeRoot(new WireHeaderReader(buf, off, len));
    }

    static Decoded decode(byte[] buf, int off, int len) {
        WireHeaderReader r = borrow(BridgeThreadState.peekPlatform(), buf, off, len);
        try {
            return WireHeaderDecoder.decodeRoot(r);
        } finally {
            r.release();
        }
    }

    private void skipWs() {
        while (pos < end) {
            int c = byteAt(pos);
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                pos++;
            } else {
                break;
            }
        }
    }

    private int cur() {
        return pos < end ? byteAt(pos) : -1;
    }

    int byteAt(int index) {
        return array != null ? array[index] & 0xFF : buf.get(index) & 0xFF;
    }

    void requireFullyConsumed() {
        skipWs();
        if (pos != end) {
            throw err("trailing data after root object");
        }
    }

    int peek() {
        skipWs();
        return cur();
    }

    IllegalArgumentException err(String what) {
        return new IllegalArgumentException("wire header JSON: " + what + " at offset " + pos);
    }

    void requireObjectStart() {
        if (peek() != '{') {
            throw err("expected object");
        }
    }

    int rejectDuplicateRootKey(int seen, int key) {
        if (key < 0) {
            return seen;
        }
        int bit = 1 << key;
        if ((seen & bit) != 0) {
            throw err("duplicate root key");
        }
        return seen | bit;
    }

    private void expect(char c) {
        skipWs();
        if (cur() != c) {
            throw err("expected '" + c + "'");
        }
        pos++;
    }

    void beginObject() {
        expect('{');
    }

    /** Next member key, or {@code null} at object end (stateless across nesting). */
    String nextKey() {
        skipWs();
        int c = cur();
        if (c == ',') {
            pos++;
            skipWs();
            c = cur();
        }
        if (c == '}') {
            pos++;
            return null;
        }
        String key = readString();
        expect(':');
        return key;
    }

    /**
     * Well-known response wire keys, kept as shared (interned string-literal)
     * instances so the per-response header / metadata / validation maps reuse
     * one canonical key String instead of allocating a fresh one each call.
     * Plain ASCII by construction (HTTP field names + the fixed metadata /
     * validation keys).
     *
     * <p>If the upcoming quoted member key is a plain-ASCII run, consume it
     * (key + closing quote) and return the shared canonical instance, or a
     * new String built from that same scan; otherwise (an escape or a byte
     * {@code >= 0x80}) leave {@code pos} untouched and return {@code null}
     * so the caller falls back to {@link #readString()}.
     */
    private String peekSimpleKey() {
        if (cur() != '"') {
            return null;
        }
        int start = pos + 1;
        int len = simpleAsciiRun(start);
        if (len < 0) {
            return null;
        }
        String canon = canonicalKey(start, len);
        pos = start + len + 1;
        if (canon != null || !inUse || array == null) {
            return canon != null ? canon : readAsciiString(start, len);
        }
        // A pooled (per-thread) reader: an application's own header names repeat.
        if (learned == null) {
            learned = new String[WireHeaderStringSupport.LEARNED_KEY_SLOTS];
        }
        return WireHeaderStringSupport.learnedKey(learned, array, start, len);
    }

    /**
     * {@link #nextKey()} that returns a shared canonical key for the common
     * wire keys (allocation-free) and falls back to {@link #readString()} for
     * the rest — used by {@link #decode} for the header / metadata /
     * validation member keys.
     */
    String nextKeyCanonical() {
        skipWs();
        int c = cur();
        if (c == ',') {
            pos++;
            skipWs();
            c = cur();
        }
        if (c == '}') {
            pos++;
            return null;
        }
        String simple = peekSimpleKey();
        String key = simple != null ? simple : readString();
        expect(':');
        return key;
    }

    // Root-member-key codes for the allocation-free root-key matcher used
    // by apply(): the only root keys the reader acts on are "status" and
    // "headers"; every other key ("v", "metadata", "validation_errors", …)
    // is matched by length+bytes and its value skipped — never materialised
    // as a String.
    static final int KEY_END = -2;
    static final int KEY_OTHER = -1;
    static final int KEY_STATUS = 0;
    static final int KEY_HEADERS = 1;
    // Recognised by apply() (applyInner) as well as the full decode() path: apply()
    // looks inside metadata only for the panicked / handler_ran flags, and only when its sink
    // is a WireHeaderSinks.FlagSink; any other sink skips the value. Matched allocation-free
    // by length + bytes like the rest.
    static final int KEY_METADATA = 2;
    static final int KEY_VALIDATION = 3;
    /** {@link #rejectDuplicateRootKey} state after {@link #openHeaders}. */
    static final int SEEN_BY_OPEN_HEADERS = 1 << KEY_STATUS | 1 << KEY_HEADERS;

    /**
     * Advance past the next root member key WITHOUT allocating a String for
     * it, returning a {@code KEY_*} code ({@code KEY_END} at object end).
     * The allocation-free counterpart of {@link #nextKey()} for the fixed
     * root schema; header keys (delivered to the sink) still use
     * {@link #nextKey()}.
     */
    int nextRootKey() {
        skipWs();
        int c = cur();
        if (c == ',') {
            pos++;
            skipWs();
            c = cur();
        }
        if (c == '}') {
            pos++;
            return KEY_END;
        }
        int code = matchRootKey();
        expect(':');
        return code;
    }

    /**
     * Consume a quoted root key, returning {@code KEY_STATUS} /
     * {@code KEY_HEADERS} when its bytes equal those literals, else
     * {@code KEY_OTHER} — all without allocating.  An escaped key (never
     * emitted for the fixed root field names) is consumed and reported as
     * {@code KEY_OTHER}.
     */
    private int matchRootKey() {
        long key = scanQuotedKey();
        if (key < 0) {
            return KEY_OTHER;
        }
        int start = (int) (key >>> 32);
        int contentLen = (int) key;
        if (contentLen == 6 && regionEquals(start, "status")) {
            return KEY_STATUS;
        }
        if (contentLen == 7 && regionEquals(start, "headers")) {
            return KEY_HEADERS;
        }
        if (contentLen == 8 && regionEquals(start, "metadata")) {
            return KEY_METADATA;
        }
        if (contentLen == 17 && regionEquals(start, "validation_errors")) {
            return KEY_VALIDATION;
        }
        return KEY_OTHER;
    }

    /**
     * Consume a quoted member key without allocating, returning
     * {@code (start << 32) | length} of its raw bytes, or {@code -1} for an
     * escaped key (never emitted for the fixed field names).
     */
    private long scanQuotedKey() {
        skipWs();
        if (cur() != '"') {
            throw err("expected string");
        }
        pos++;
        int start = pos;
        boolean simple = true;
        while (pos < end) {
            int b = byteAt(pos);
            if (b == '"') {
                break;
            }
            if (b == '\\') {
                simple = false;
                pos++;
                if (pos < end) {
                    pos++;
                }
                continue;
            }
            pos++;
        }
        if (pos >= end) {
            throw err("unterminated string");
        }
        int contentLen = pos - start;
        pos++; // consume closing quote
        return simple ? ((long) start << 32) | contentLen : -1L;
    }

    private boolean regionEquals(int s, String lit) {
        return array != null
                ? WireHeaderStringSupport.regionEquals(array, s, lit)
                : WireHeaderStringSupport.regionEquals(buf, s, lit);
    }

    private String canonicalKey(int start, int len) {
        return array != null
                ? WireHeaderStringSupport.canonicalKey(array, start, len)
                : WireHeaderStringSupport.canonicalKey(buf, start, len);
    }

    void beginArray() {
        expect('[');
    }

    boolean hasNextElement() {
        skipWs();
        int c = cur();
        if (c == ',') {
            pos++;
            skipWs();
            c = cur();
        }
        if (c == ']') {
            pos++;
            return false;
        }
        return true;
    }

    boolean isObjectStart() {
        return peek() == '{';
    }

    boolean isArrayStart() {
        return peek() == '[';
    }

    String readString() {
        skipWs();
        if (cur() != '"') {
            throw err("expected string");
        }
        pos++;
        // Fast path: a plain run of ASCII bytes (no escape, no byte
        // >= 0x80) — the overwhelmingly common shape for header names /
        // values — is one shared common value or one bulk String
        // construction, skipping the escape / UTF-8 decoder (kept out of
        // this method so it stays small enough to inline).
        int simpleLen = simpleAsciiRun(pos);
        if (simpleLen < 0) {
            return WireStringDecoder.read(this);
        }
        String common = array != null
                ? WireHeaderStringSupport.commonValue(array, pos, simpleLen)
                : WireHeaderStringSupport.commonValue(buf, pos, simpleLen);
        String s = common != null ? common : readAsciiString(pos, simpleLen);
        pos += simpleLen + 1; // consume the run + the closing quote
        return s;
    }

    /**
     * Read the primitive JSON values allowed inside validation error maps.
     * Strings keep the established shape; numbers, booleans, and null are
     * accepted so future Rust-side hoisted fields do not make Java decoding
     * fail. Containers are still outside this fixed schema and are skipped.
     */
    Object readPrimitiveValue() {
        int c = peek();
        return switch (c) {
            case '"' -> readString();
            case 't' -> {
                consumeLiteral("true");
                yield Boolean.TRUE;
            }
            case 'f' -> {
                consumeLiteral("false");
                yield Boolean.FALSE;
            }
            case 'n' -> {
                consumeLiteral("null");
                yield null;
            }
            case '{', '[' -> {
                skipContainerRaw();
                yield null;
            }
            default -> {
                if (c == '-' || (c >= '0' && c <= '9')) {
                    yield readNumberValue();
                }
                throw err("unexpected primitive value");
            }
        };
    }

    private Object readNumberValue() {
        skipWs();
        int start = pos;
        if (cur() == '-') {
            pos++;
        }
        boolean anyDigit = readDigits();
        boolean floating = false;
        if (cur() == '.') {
            floating = true;
            pos++;
            if (!readDigits()) {
                throw err("expected digit after decimal point");
            }
        }
        int c = cur();
        if (c == 'e' || c == 'E') {
            floating = true;
            pos++;
            c = cur();
            if (c == '+' || c == '-') {
                pos++;
            }
            if (!readDigits()) {
                throw err("expected digit in exponent");
            }
        }
        if (!anyDigit) {
            pos = start;
            throw err("expected number");
        }
        String token = readAsciiString(start, pos - start);
        try {
            if (floating) {
                return Double.valueOf(token);
            }
            return Long.valueOf(token);
        } catch (NumberFormatException overflowOrNan) {
            return Double.valueOf(token);
        }
    }

    private boolean readDigits() {
        boolean any = false;
        while (pos < end) {
            int d = byteAt(pos);
            if (d < '0' || d > '9') {
                break;
            }
            pos++;
            any = true;
        }
        return any;
    }

    private String readAsciiString(int start, int len) {
        if (array != null) {
            return WireHeaderStringSupport.readAsciiString(array, start, len);
        }
        if (buf.hasArray() || len > WireHeaderStringSupport.DIRECT_STRING_SCRATCH_MAX) {
            return WireHeaderStringSupport.readAsciiString(buf, start, len);
        }
        return WireHeaderStringSupport.readAsciiString(buf, start, len, stringScratch(len));
    }

    /**
     * At least {@code required} bytes to copy or decode one string through:
     * the thread's string scratch (an unpooled reader over an array does not
     * look for one), fetched once per parse and again only to grow it.
     */
    byte[] stringScratch(int required) {
        byte[] s = scratch;
        if (s == null || s.length < required) {
            s = scratch = required > WireHeaderStringSupport.DIRECT_STRING_SCRATCH_MAX || array != null && owner == null
                    ? new byte[required]
                    : owner != null ? WireHeaderStringSupport.stringScratch(owner, required)
                            : WireHeaderStringSupport.directStringScratch(required);
        }
        return s;
    }

    /**
     * If the string starting at {@code pos} (just past the opening quote)
     * is a plain run of ASCII bytes — no backslash escape, no byte
     * {@code >= 0x80} — terminated by a closing quote within bounds,
     * return its byte length; otherwise {@code -1}, so the caller falls
     * back to the full escape / UTF-8 decoder.  Does not move {@code pos}.
     */
    private int simpleAsciiRun(int from) {
        byte[] a = array;
        if (a != null) {
            int p = WireWords.plainEnd(a, from, end);
            return p < end && a[p] == '"' ? p - from : -1;
        }
        int p = from;
        while (p <= end - 8 && WireWords.isPlain(buf.getLong(p))) {
            p += 8;
        }
        for (; p < end; p++) {
            int b = buf.get(p) & 0xFF;
            if (b == '"') {
                return p - from;
            }
            if (b == '\\' || b >= 0x80) {
                return -1;
            }
        }
        return -1;
    }

    int readStatusCode() {
        skipWs();
        int start = pos;
        boolean neg = cur() == '-';
        if (neg) {
            pos++;
        }
        boolean any = false;
        long v = 0;
        long limit = neg ? 2147483648L : Integer.MAX_VALUE;
        while (pos < end) {
            int d = byteAt(pos);
            if (d < '0' || d > '9') {
                break;
            }
            v = v * 10 + (d - '0');
            if (v > limit) {
                throw err("integer overflow");
            }
            pos++;
            any = true;
        }
        if (pos < end) {
            int c = cur();
            if (c == '.' || c == 'e' || c == 'E') {
                // `status` is a protocol INTEGER field; a fraction/exponent
                // (e.g. `200.9`, `2e2`) is malformed native output, NOT a
                // value to silently truncate to its integer part.  Unknown
                // numeric fields stay permissive via `skipNumberRaw`.
                throw err("status must be an integer (no fraction or exponent)");
            }
        }
        if (!any) {
            pos = start;
            throw err("expected number");
        }
        int status = (int) (neg ? -v : v);
        if (status < 100 || status > 999) {
            throw err("status out of range");
        }
        return status;
    }

    private void skipNumberTail() {
        while (pos < end) {
            int d = byteAt(pos);
            if ((d >= '0' && d <= '9') || d == '.' || d == 'e' || d == 'E' || d == '+' || d == '-') {
                pos++;
            } else {
                break;
            }
        }
    }

    /**
     * Consume a JSON number token (sign, integer digits, optional fraction
     * and exponent) WITHOUT parsing it to an {@code int}.  The skip path
     * discards unknown-field values, so an unknown numeric that is large
     * (beyond {@code int} range) or a decimal must NOT fail decode the way
     * {@link #readStatusCode} — used for the known, overflow-checked {@code status}
     * field — would.  Forward-compatibility for newer / custom wire headers.
     */
    private void skipNumberRaw() {
        skipWs();
        if (cur() == '-') {
            pos++;
        }
        int digitsStart = pos;
        skipNumberTail();
        if (pos == digitsStart) {
            throw err("expected number");
        }
    }

    void skipValue() {
        int c = peek();
        switch (c) {
            case '"' -> skipStringRaw();
            case '{', '[' -> skipContainerRaw();
            case 't', 'f', 'n' -> skipLiteral();
            default -> {
                if (c == '-' || (c >= '0' && c <= '9')) {
                    skipNumberRaw();
                } else {
                    throw err("unexpected value");
                }
            }
        }
    }

    /**
     * Consume a JSON string token (pos at the opening quote) without
     * allocating — the skip path never needs the decoded text, so unlike
     * {@link #readString()} it builds no {@code String}.
     */
    private void skipStringRaw() {
        pos++; // opening quote (peek() guarantees cur() == '"')
        while (pos < end) {
            int b = byteAt(pos++);
            if (b == '"') {
                return;
            }
            if (b == '\\' && pos < end) {
                pos++; // skip the escaped char (so \" is not seen as the close)
            }
        }
        throw err("unterminated string");
    }

    /**
     * Consume a balanced {@code {...}} / {@code [...]} (pos at the opening
     * bracket), string-literal aware, without allocating — replaces the
     * prior recursive skip that materialised every nested key and value of
     * skipped fields ({@code metadata}, {@code validation_errors}, …).
     */
    private void skipContainerRaw() {
        int depth = 0;
        while (pos < end) {
            int b = byteAt(pos++);
            switch (b) {
                case '"' -> {
                    // Skip a nested string so its braces/brackets don't count;
                    // an unterminated one is reported as such, not as a container.
                    pos--;
                    skipStringRaw();
                }
                case '{', '[' -> depth++;
                case '}', ']' -> {
                    depth--;
                    if (depth == 0) {
                        return;
                    }
                }
                default -> {
                    // ordinary byte inside the container — skip
                }
            }
        }
        throw err("unterminated container");
    }

    private void skipLiteral() {
        int c = cur();
        if (c == 't') {
            consumeLiteral("true");
        } else if (c == 'f') {
            consumeLiteral("false");
        } else if (c == 'n') {
            consumeLiteral("null");
        } else {
            throw err("expected literal");
        }
    }

    private void consumeLiteral(String literal) {
        for (int i = 0; i < literal.length(); i++) {
            if (pos + i >= end || byteAt(pos + i) != literal.charAt(i)) {
                throw err("expected " + literal);
            }
        }
        pos += literal.length();
    }
}
