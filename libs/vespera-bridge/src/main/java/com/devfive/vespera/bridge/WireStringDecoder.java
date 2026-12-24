package com.devfive.vespera.bridge;

import java.nio.charset.StandardCharsets;

/**
 * Decodes the wire header strings that are not one plain ASCII run: an escape
 * (every ETag is a quoted string) or a non-ASCII char. Split from
 * {@link WireHeaderReader}, whose cursor it moves, to keep each file within the
 * size cap.
 *
 * <p>A header value is Latin-1 ({@link WireHeaderStringSupport}), so it is
 * decoded to bytes, one per char: a char takes at least one byte of the JSON,
 * so the decoded bytes fit behind the cursor. Only text with a wider char (a
 * validation message) needs chars.
 */
final class WireStringDecoder {
    private WireStringDecoder() {}

    /** The string whose first content byte is at {@code r.pos}; consumes its closing quote. */
    static String read(WireHeaderReader r) {
        byte[] out;
        int start;
        if (r.ownsArray()) {
            // The bytes it decodes are not looked at again: in place.
            out = r.array;
            start = r.pos;
        } else {
            out = r.stringScratch(rawLength(r));
            start = 0;
        }
        int w = start;
        while (r.pos < r.end) {
            int b = r.byteAt(r.pos++);
            if (b == '"') {
                return new String(out, start, w - start, StandardCharsets.ISO_8859_1);
            }
            int c = b == '\\' ? escaped(r) : b < 0x80 ? b : utf8(r, b);
            if (c > 0xFF) {
                return readWide(r, out, start, w, c);
            }
            out[w++] = (byte) c;
        }
        throw r.err("unterminated string");
    }

    /** {@link #read} from the first char above {@code U+00FF} on: {@code c}, after {@code out[start, w)}. */
    private static String readWide(WireHeaderReader r, byte[] out, int start, int w, int c) {
        // No char takes less than a byte of the JSON, a surrogate pair four.
        char[] chars = new char[w - start + 2 + rawLength(r)];
        int n = 0;
        for (int i = start; i < w; i++) {
            chars[n++] = (char) (out[i] & 0xFF);
        }
        n += Character.toChars(c, chars, n);
        while (r.pos < r.end) {
            int b = r.byteAt(r.pos++);
            if (b == '"') {
                return new String(chars, 0, n);
            }
            n += Character.toChars(b == '\\' ? escaped(r) : b < 0x80 ? b : utf8(r, b), chars, n);
        }
        throw r.err("unterminated string");
    }

    /** Bytes of the JSON from {@code r.pos} to the closing quote (to the end when there is none). */
    private static int rawLength(WireHeaderReader r) {
        int p = r.pos;
        while (p < r.end) {
            int b = r.byteAt(p);
            if (b == '"') {
                return p - r.pos;
            }
            p += b == '\\' ? 2 : 1;
        }
        return r.end - r.pos;
    }

    /** The code point of the escape whose backslash was just consumed. */
    private static int escaped(WireHeaderReader r) {
        if (r.pos >= r.end) {
            throw r.err("dangling escape");
        }
        int e = r.byteAt(r.pos++);
        return switch (e) {
            case '"', '\\', '/' -> e;
            case 'b' -> '\b';
            case 'f' -> '\f';
            case 'n' -> '\n';
            case 'r' -> '\r';
            case 't' -> '\t';
            case 'u' -> unicodeEscape(r);
            default -> throw r.err("bad escape");
        };
    }

    private static int unicodeEscape(WireHeaderReader r) {
        char c = hex4(r);
        if (Character.isHighSurrogate(c)) {
            if (r.pos + 6 > r.end || r.byteAt(r.pos) != '\\' || r.byteAt(r.pos + 1) != 'u') {
                throw r.err("unpaired unicode surrogate");
            }
            r.pos += 2;
            char low = hex4(r);
            if (!Character.isLowSurrogate(low)) {
                throw r.err("unpaired unicode surrogate");
            }
            return Character.toCodePoint(c, low);
        }
        if (Character.isLowSurrogate(c)) {
            throw r.err("unpaired unicode surrogate");
        }
        return c;
    }

    private static char hex4(WireHeaderReader r) {
        if (r.pos + 4 > r.end) {
            throw r.err("truncated unicode escape");
        }
        int v = 0;
        for (int k = 0; k < 4; k++) {
            int d = r.byteAt(r.pos++);
            int h;
            if (d >= '0' && d <= '9') {
                h = d - '0';
            } else if (d >= 'a' && d <= 'f') {
                h = d - 'a' + 10;
            } else if (d >= 'A' && d <= 'F') {
                h = d - 'A' + 10;
            } else {
                throw r.err("bad hex digit");
            }
            v = (v << 4) | h;
        }
        return (char) v;
    }

    /** The code point of the UTF-8 sequence whose first byte {@code b} ({@code >= 0x80}) was just consumed. */
    private static int utf8(WireHeaderReader r, int b) {
        if (b < 0xE0) {
            if (b < 0xC2) {
                throw r.err("bad UTF-8");
            }
            return ((b & 0x1F) << 6) | continuation(r) & 0x3F;
        }
        if (b < 0xF0) {
            int c1 = continuation(r);
            if ((b == 0xE0 && c1 < 0xA0) || (b == 0xED && c1 >= 0xA0)) {
                throw r.err("bad UTF-8");
            }
            return ((b & 0x0F) << 12) | ((c1 & 0x3F) << 6) | continuation(r) & 0x3F;
        }
        if (b < 0xF5) {
            int c1 = continuation(r);
            if ((b == 0xF0 && c1 < 0x90) || (b == 0xF4 && c1 > 0x8F)) {
                throw r.err("bad UTF-8");
            }
            return ((b & 0x07) << 18) | ((c1 & 0x3F) << 12)
                    | ((continuation(r) & 0x3F) << 6) | continuation(r) & 0x3F;
        }
        throw r.err("bad UTF-8");
    }

    private static int continuation(WireHeaderReader r) {
        if (r.pos >= r.end) {
            throw r.err("truncated UTF-8");
        }
        int b = r.byteAt(r.pos++);
        if ((b & 0xC0) != 0x80) {
            throw r.err("bad UTF-8 continuation");
        }
        return b;
    }
}
