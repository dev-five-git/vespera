package com.devfive.vespera.bridge;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;

/**
 * Scans and compares of the wire header JSON that look at eight bytes at a
 * time, shared by the encoder ({@link ExposedByteArrayOutputStream}) and the
 * decoder ({@link WireHeaderReader}).
 *
 * <p>A word is read little-endian on every platform, so array byte {@code i} is
 * bits {@code 8i..8i+7} and the lowest set bit of a hit mask belongs to the
 * first hit. The masks subtract per byte: a byte's high bit gets set when the
 * byte is below the subtrahend. A borrow can only leave such a hit upwards, so
 * bits above the lowest one may be stray while the lowest one is exact.
 */
final class WireWords {
    private WireWords() {}

    private static final VarHandle WORD =
            MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.LITTLE_ENDIAN);
    private static final long ONES = 0x0101010101010101L;
    private static final long HIGH_BITS = 0x8080808080808080L;
    private static final long QUOTES = ONES * '"';
    private static final long BACKSLASHES = ONES * '\\';

    /** The word at {@code b[at, at + 8)}. */
    static long word(byte[] b, int at) {
        return (long) WORD.get(b, at);
    }

    /** What {@link #word(byte[], int)} reads for these eight ASCII chars. */
    private static long word(String eightChars) {
        return word(eightChars.getBytes(StandardCharsets.US_ASCII), 0);
    }

    /**
     * Whether every char of {@code s} is at most {@code U+00FF}. For a compact
     * (Latin-1) string the JIT finds no char can be larger and drops the loop,
     * so this costs the same for any length. That holds for {@code codePointAt}
     * in every JVM; with {@code charAt} (JDK 17) only once some code of the JVM
     * has read a UTF-16 string.
     */
    static boolean isLatin1(String s) {
        for (int i = 0, n = s.length(); i < n; i++) {
            if (s.codePointAt(i) > 0xFF) {
                return false;
            }
        }
        return true;
    }

    /**
     * {@link #isLatin1(String)} for a {@link NativeImage}, where the loop above asks the string for every
     * char: a copy of the chars, made in one go into {@code scratch}, is looked at in a third of the time.
     */
    static boolean isLatin1(String s, char[] scratch) {
        for (int from = 0, n = s.length(); from < n; ) {
            int part = Math.min(n - from, scratch.length);
            s.getChars(from, from + part, scratch, 0);
            int bits = 0;
            for (int i = 0; i < part; i++) {
                bits |= scratch[i];
            }
            if (bits > 0xFF) {
                return false;
            }
            from += part;
        }
        return true;
    }

    /**
     * Index of the first byte in {@code b[from, to)} a JSON string does not hold
     * verbatim (a control, the quote, the backslash, {@code >= 0x80}), or
     * {@code to}.
     */
    static int verbatimEnd(byte[] b, int from, int to) {
        int i = from;
        int last = to - 8;
        for (; i < last; i += 8) {
            long hit = escapes(word(b, i));
            if (hit != 0) {
                return i + (Long.numberOfTrailingZeros(hit) >>> 3);
            }
        }
        if (last >= 0) {
            // The last 1..8 bytes, in the word that ends at `to`. The shift drops
            // the hits of the bytes before `i`; a stray bit one of them leaves
            // behind only costs the exact loop. A branch, not a computed index:
            // the caller's next store address must not wait for this load.
            if (escapes(word(b, last)) >>> ((i - last) << 3) == 0) {
                return to;
            }
        }
        for (; i < to; i++) {
            byte c = b[i];
            if (c < ' ' || c == '"' || c == '\\') {
                return i;
            }
        }
        return to;
    }

    private static long escapes(long w) {
        // x ^ 2 maps the quote (0x22) to 0x20 and keeps the controls below
        // 0x20, so one subtraction finds both. A byte >= 0x80 keeps its high
        // bit in one of the two terms (here and in ends()).
        return (((w ^ ONES * 2) - ONES * 0x21) | ((w ^ BACKSLASHES) - ONES)) & HIGH_BITS;
    }

    /** The bytes of {@code w} that end a plain ASCII run, see {@link #plainEnd}. */
    private static long ends(long w) {
        return (((w ^ QUOTES) - ONES) | ((w ^ BACKSLASHES) - ONES)) & HIGH_BITS;
    }

    /** Whether no byte of {@code w}, read in either order, ends a plain ASCII run. */
    static boolean isPlain(long w) {
        return ends(w) == 0;
    }

    /**
     * Index of the first byte in {@code b[from, end)} that ends a plain ASCII
     * run of a JSON string (the quote, the backslash, {@code >= 0x80}), or
     * {@code end}. A word may reach past {@code end}, never past the array;
     * nothing found there is reported.
     */
    static int plainEnd(byte[] b, int from, int end) {
        int i = from;
        int wordsEnd = Math.min(end, b.length - 7);
        for (; i < wordsEnd; i += 8) {
            long hit = ends(word(b, i));
            if (hit != 0) {
                return Math.min(end, i + (Long.numberOfTrailingZeros(hit) >>> 3));
            }
        }
        for (; i < end; i++) {
            byte c = b[i];
            if (c == '"' || c == '\\' || c < 0) {
                return i;
            }
        }
        return end;
    }

    /** Whether {@code b} holds {@code literal} from {@code at} on ({@code at + literal.length <= b.length}). */
    static boolean holds(byte[] b, int at, byte[] literal) {
        int last = literal.length - 8;
        if (last < 0) {
            for (int i = 0; i < literal.length; i++) {
                if (b[at + i] != literal[i]) {
                    return false;
                }
            }
            return true;
        }
        for (int i = 0; i < last; i += 8) {
            if (word(b, at + i) != word(literal, i)) {
                return false;
            }
        }
        return word(b, at + last) == word(literal, last);
    }

    // The bytes every response header the Rust side writes begins with (around
    // its three status digits) and, unless it carries a flag or validation
    // errors, ends with (around the version). See wire/header_write.rs.
    private static final long OPEN_0 = word("{\"v\":1,\"");
    private static final long OPEN_8 = word("status\":");
    private static final long OPEN_19 = word(",\"header");
    private static final long OPEN_23 = word("aders\":{");
    private static final long CLOSE_0 = word(",\"metada");
    private static final long CLOSE_8 = word("ta\":{\"ve");
    private static final long CLOSE_16 = word("rsion\":\"");

    /** Bytes {@link #openedStatus} vouches for. */
    static final int OPENING_LENGTH = 31;

    /**
     * {@code NNN} when {@code b[at, end)} begins with
     * {@code {"v":1,"status":NNN,"headers":{}, a status in 100..999; else {@code 0}.
     */
    static int openedStatus(byte[] b, int at, int end) {
        if (end - at < OPENING_LENGTH || word(b, at) != OPEN_0 || word(b, at + 8) != OPEN_8
                || word(b, at + 19) != OPEN_19 || word(b, at + 23) != OPEN_23) {
            return 0;
        }
        int hundreds = b[at + 16] - '0';
        int tens = b[at + 17] - '0';
        int ones = b[at + 18] - '0';
        return hundreds < 1 || hundreds > 9 || tens < 0 || tens > 9 || ones < 0 || ones > 9
                ? 0 : hundreds * 100 + tens * 10 + ones;
    }

    /** Whether {@code b[at, end)} is exactly {@code ,"metadata":{"version":"..."}}}, the version without escapes. */
    static boolean closesUnflagged(byte[] b, int at, int end) {
        if (end - at < 27 || word(b, at) != CLOSE_0 || word(b, at + 8) != CLOSE_8
                || word(b, at + 16) != CLOSE_16) {
            return false;
        }
        int q = plainEnd(b, at + 24, end);
        return q == end - 3 && b[q] == '"' && b[q + 1] == '}' && b[q + 2] == '}';
    }
}
