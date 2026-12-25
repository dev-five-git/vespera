package com.devfive.vespera.bridge;

import java.io.ByteArrayOutputStream;
import java.util.Arrays;
import java.util.Objects;
import java.util.function.BiConsumer;

/**
 * The wire-header encode buffer of {@link VesperaWireCodec}: a
 * {@link ByteArrayOutputStream} that exposes its backing array so the
 * serialized header is copied straight into the wire (heap array or direct
 * buffer) without {@link ByteArrayOutputStream#toByteArray()} first
 * materialising a second, exact-sized copy per request.
 *
 * <p>It is also the {@link VesperaBridge.HeaderSink} a {@link VesperaBridge.HeaderSource}
 * or a {@link java.util.Map} writes the {@code "headers"} object into (no
 * per-request sink object), and it carries the name scratch
 * {@link HeaderPolicy#forEachRequestHeader} borrows ({@link #takeNamePairs()}).
 *
 * <p>Every hot-path method skips the inherited {@code synchronized}: the
 * pooled instance is thread-local, so a monitor is pure overhead.
 *
 * <p>Callers MUST read only {@code [0, length())}: the backing array is
 * usually larger than the content (grow-by-doubling) and is reused across
 * calls on the same thread, so the bytes must be consumed before the next
 * {@link VesperaWireCodec#fillHeaderJson} on that thread.
 */
final class ExposedByteArrayOutputStream extends ByteArrayOutputStream
        implements VesperaBridge.HeaderSink, BiConsumer<String, String> {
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
    /** Where a {@link NativeImage} looks at the chars of a string; a JVM needs none. */
    private final char[] chars = NativeImage.RUNNING ? new char[256] : null;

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

    /** Room for {@code extra >= 0} more bytes, or the {@link #growCap} exception (never an {@code int} overflow). */
    void ensure(int extra) {
        if (extra > buf.length - count) {
            buf = Arrays.copyOf(buf, growCap(buf.length, (int) Math.min(Integer.MAX_VALUE, (long) count + extra)));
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

    /**
     * Append {@code s} as the body of a JSON string when all its chars are
     * Latin-1 (every servlet header value is); otherwise append nothing and
     * return {@code false}. The chars are copied in one go and checked where
     * they landed, so a string without anything to escape is not looked at
     * char by char.
     */
    @SuppressWarnings("deprecation") // the low byte getBytes(int, int, ...) keeps IS the Latin-1 char
    boolean putLatin1JsonBody(String s) {
        if (!(NativeImage.RUNNING ? WireWords.isLatin1(s, chars) : WireWords.isLatin1(s))) {
            return false;
        }
        int n = s.length();
        ensure(n);
        int end = count + n;
        s.getBytes(0, n, buf, count);
        int verbatimEnd = WireWords.verbatimEnd(buf, count, end);
        count = end;
        if (verbatimEnd != end) {
            escapeLatin1Tail(verbatimEnd);
        }
        return true;
    }

    /**
     * Append the chars of {@code s} up to the first one a JSON string does not
     * hold verbatim (or that is not ASCII) and return that one's index.
     */
    int putVerbatimStart(CharSequence s) {
        int n = s.length();
        ensure(n);
        byte[] b = buf;
        int at = count;
        int i = 0;
        for (; i < n; i++) {
            char c = s.charAt(i);
            if (c < 0x20 || c >= 0x80 || c == '"' || c == '\\') {
                break;
            }
            b[at + i] = (byte) c;
        }
        count = at + i;
        return i;
    }

    /**
     * How a JSON string holds each Latin-1 char: the low three bits count the
     * bytes it takes beyond one, the rest tells the forms apart.
     */
    private static final byte[] JSON_FORM = new byte[256];
    private static final int BACKSLASH_SELF = 1;
    private static final int BACKSLASH_LETTER = 8 | 1;
    private static final int UTF8_PAIR = 16 | 1;
    private static final int HEX_ESCAPE = 32 | 5;

    static {
        Arrays.fill(JSON_FORM, 0, ' ', (byte) HEX_ESCAPE);
        for (char c : "\b\t\n\f\r".toCharArray()) {
            JSON_FORM[c] = BACKSLASH_LETTER;
        }
        JSON_FORM['"'] = BACKSLASH_SELF;
        JSON_FORM['\\'] = BACKSLASH_SELF;
        Arrays.fill(JSON_FORM, 0x80, 0x100, (byte) UTF8_PAIR);
    }

    /**
     * Rewrite the raw Latin-1 chars in {@code buf[from, count)} as JSON string
     * content (the escapes of {@code serde_json}, UTF-8), {@code from} being the
     * first one that is not verbatim. Back to front, so no char is overwritten
     * before it was read; the verbatim chars before {@code from} stay put.
     */
    private void escapeLatin1Tail(int from) {
        int end = count;
        int growth = 0;
        byte[] b = buf;
        for (int i = from; i < end; i++) {
            growth += JSON_FORM[b[i] & 0xFF] & 7;
        }
        ensure(growth);
        b = buf;
        int w = end + growth;
        count = w;
        for (int i = end - 1; i >= from; i--) {
            byte c = b[i];
            int form = JSON_FORM[c & 0xFF];
            if (form <= BACKSLASH_SELF) {
                // A backslash before every char, which the next char
                // overwrites unless this one needs it (no branch per quote).
                // Its slot is free: `from` still has to grow, so w - 2 >= i.
                b[w - 1] = c;
                b[w - 2] = '\\';
                w -= 1 + form;
            } else if (form == UTF8_PAIR) {
                b[--w] = (byte) (0x80 | (c & 0x3F));
                b[--w] = (byte) (0xC0 | ((c & 0xFF) >> 6));
            } else if (form == BACKSLASH_LETTER) {
                b[--w] = (byte) switch (c) {
                    case '\b' -> 'b';
                    case '\t' -> 't';
                    case '\n' -> 'n';
                    case '\f' -> 'f';
                    default -> 'r';
                };
                b[--w] = '\\';
            } else {
                b[--w] = (byte) Character.forDigit(c & 0xF, 16);
                b[--w] = (byte) ('0' + (c >> 4));
                b[--w] = '0';
                b[--w] = '0';
                b[--w] = 'u';
                b[--w] = '\\';
            }
        }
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

    /** {@link #put(String, String)} for {@link java.util.Map#forEach}: no iterator, no entry views. */
    @Override
    public void accept(String lowerName, String value) {
        put(lowerName, value);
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
