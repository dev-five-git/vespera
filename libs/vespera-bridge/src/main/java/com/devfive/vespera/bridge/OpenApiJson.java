package com.devfive.vespera.bridge;

import java.math.BigDecimal;
import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * A minimal, Jackson-independent JSON tree for {@link VesperaOpenApiMerger}.
 *
 * <p>Values are plain Java objects: an object is a {@link LinkedHashMap}
 * ({@code String} keys, document order, a repeated key keeps its first position
 * and its last value), an array an {@link ArrayList}, a string a
 * {@link String}, a number a {@link JsonNumber} (its source text, written back
 * exactly as read: {@code 1e10}, {@code 0.0000001} and {@code -0} stay as they
 * are; compared numerically, so {@code 1} equals {@code 1.0}; a number no
 * {@link BigDecimal} can hold, {@code 1e2147483648}, is still read, and
 * compared by its text),
 * {@code true} / {@code false} a {@link Boolean} and {@code null} Java
 * {@code null}. Equality is {@link Object#equals} (deep for maps and lists).
 *
 * <p>The merger does its tree work here so it never links against a Jackson
 * major version: springdoc 2.x and 3.0 - 3.2.0 bring swagger-core 2.2.x on
 * Jackson 2 ({@code com.fasterxml.jackson}), springdoc 3.2.1+ swagger-core 3 on
 * Jackson 3 ({@code tools.jackson}). Only JSON crosses into swagger's own
 * mapper ({@link SwaggerJson31}): the merged document as UTF-8 bytes, and
 * springdoc's own components back as text.
 *
 * <p>Nesting is bounded by {@link #MAX_DEPTH} at {@link #parse}, which is the
 * only way the merger obtains a tree, so every recursive pass over one is
 * bounded too.
 */
final class OpenApiJson {

    /**
     * Nesting bound: deeper input is rejected by {@link #parse} with an
     * {@link IllegalArgumentException}, never a {@link StackOverflowError}. Every later pass
     * over a parsed tree is recursive too (the copy, the writers, {@link Object#equals}, the
     * merger's {@code $ref} walks, and swagger's own mapper reading the result), on whatever
     * thread asked for the api-docs, so the bound is far below Jackson's 1000 and equals
     * {@code serde_json}'s recursion limit. Measured on a cold JVM (interpreted frames, the
     * worst case): at this depth every pass here fits a 96 KiB stack and swagger's mapper
     * (Jackson 2 and 3) a 160 KiB one; at 256 the mapper needed more than 256 KiB. No real
     * OpenAPI document comes near it: an inline object schema nested 60 deep is 120 levels,
     * and named Rust types are {@code $ref}s. The merger adds at most three levels to an
     * operation (its app-header parameter), which sits near the root.
     */
    static final int MAX_DEPTH = 128;

    private OpenApiJson() {
    }

    /**
     * A JSON number: its source text (what {@link #write} emits, so the number
     * reaches swagger's mapper exactly as Rust wrote it — {@link BigDecimal#toString}
     * would turn {@code 1e10} into {@code 1E+10} and {@code 0.0000001} into
     * {@code 1E-7}, and {@code -0} into {@code 0}) and its value. Two numbers are
     * equal when their values are ({@link BigDecimal#compareTo}): {@code 1},
     * {@code 1.0} and {@code 1e0} are one number, so a component that differs from
     * springdoc's only in how a number is spelled is shared, not renamed.
     */
    static final class JsonNumber {
        private final String text;
        /**
         * The value, made on the first comparison (most numbers are only written back):
         * a {@link BigDecimal}, or {@link #text} itself when no {@code BigDecimal} can hold
         * it (an exponent beyond its {@code int} scale, {@code 1e2147483648}).
         */
        private Object value;

        /** {@code text} must be an RFC 8259 number (the parser checked it). */
        JsonNumber(String text) {
            this.text = text;
        }

        /** The value, or {@code null} for a number beyond {@link BigDecimal}. */
        BigDecimal value() {
            Object v = value;
            if (v == null) {
                try {
                    v = new BigDecimal(text);
                } catch (ArithmeticException | NumberFormatException beyond) {
                    v = text;
                }
                value = v;
            }
            return v instanceof BigDecimal decimal ? decimal : null;
        }

        /**
         * The same text, or the same value. A number beyond {@link BigDecimal} equals only
         * its own text: such a component is then renamed instead of shared, never a failure.
         */
        @Override
        public boolean equals(Object other) {
            if (other == this) {
                return true;
            }
            if (!(other instanceof JsonNumber number)) {
                return false;
            }
            if (text.equals(number.text)) {
                return true;
            }
            BigDecimal mine = value();
            BigDecimal theirs = mine == null ? null : number.value();
            return theirs != null && mine.compareTo(theirs) == 0;
        }

        @Override
        public int hashCode() {
            BigDecimal decimal = value();
            if (decimal == null) {
                return text.hashCode();
            }
            if (decimal.signum() == 0) {
                return 0;
            }
            try {
                // Consistent with compareTo: equal values strip to the same unscaled value and scale.
                return decimal.stripTrailingZeros().hashCode();
            } catch (ArithmeticException scaleOverflow) { // 10e2147483647: every equal value lands here
                return 1;
            }
        }

        /** The source text. */
        @Override
        public String toString() {
            return text;
        }
    }

    /** The object {@code node} is, or {@code null} when it is not a JSON object. */
    @SuppressWarnings("unchecked")
    static Map<String, Object> asObject(Object node) {
        return node instanceof Map<?, ?> ? (Map<String, Object>) node : null;
    }

    /** The array {@code node} is, or {@code null} when it is not a JSON array. */
    @SuppressWarnings("unchecked")
    static List<Object> asArray(Object node) {
        return node instanceof List<?> ? (List<Object>) node : null;
    }

    /** A deep copy: maps and lists are copied, scalars (immutable) shared. */
    static Object deepCopy(Object node) {
        Map<String, Object> object = asObject(node);
        if (object != null) {
            // Plain loops, not forEach lambdas: one stack frame per level instead of three.
            Map<String, Object> copy = new LinkedHashMap<>();
            for (Map.Entry<String, Object> entry : object.entrySet()) {
                copy.put(entry.getKey(), deepCopy(entry.getValue()));
            }
            return copy;
        }
        List<Object> array = asArray(node);
        if (array != null) {
            List<Object> copy = new ArrayList<>(array.size());
            for (Object value : array) {
                copy.add(deepCopy(value));
            }
            return copy;
        }
        return node;
    }

    /**
     * Parse UTF-8 JSON text; malformed input throws {@link IllegalArgumentException},
     * and so does malformed UTF-8 (RFC 8259 section 8.1), which {@code new String(bytes, UTF_8)}
     * would silently turn into U+FFFD.
     */
    static Object parse(byte[] utf8) {
        return parse(decodeUtf8(utf8));
    }

    /** Strict UTF-8 decoding: a malformed or unmappable sequence throws {@link IllegalArgumentException}. */
    static String decodeUtf8(byte[] utf8) {
        try {
            return StandardCharsets.UTF_8.newDecoder()
                    .onMalformedInput(CodingErrorAction.REPORT)
                    .onUnmappableCharacter(CodingErrorAction.REPORT)
                    .decode(ByteBuffer.wrap(utf8))
                    .toString();
        } catch (CharacterCodingException malformed) {
            throw new IllegalArgumentException("invalid JSON: not UTF-8 (" + malformed + ")", malformed);
        }
    }

    /** Parse JSON text; malformed input throws {@link IllegalArgumentException}. */
    static Object parse(String text) {
        Parser parser = new Parser(text);
        if (parser.pos < text.length() && text.charAt(parser.pos) == '\uFEFF') {
            parser.pos++;
        }
        Object value = parser.value(0);
        parser.skipWhitespace();
        if (parser.pos != text.length()) {
            throw parser.error("trailing content");
        }
        return value;
    }

    /** Serialize a tree built from the types {@link OpenApiJson} documents. */
    static String write(Object node) {
        StringBuilder out = new StringBuilder();
        write(node, out);
        return out.toString();
    }

    /**
     * {@link #write(Object)} as UTF-8 bytes, encoded while writing (no intermediate
     * {@code String}): what swagger's mapper reads fastest.
     */
    static byte[] writeUtf8(Object node) {
        Utf8Sink out = new Utf8Sink();
        writeUtf8(node, out);
        return out.toByteArray();
    }

    private static void writeUtf8(Object node, Utf8Sink out) {
        if (node == null) {
            out.ascii("null");
        } else if (node instanceof String text) {
            out.string(text);
        } else if (node instanceof Boolean || node instanceof JsonNumber) {
            out.ascii(node.toString());
        } else if (node instanceof Map<?, ?> object) {
            out.put('{');
            boolean first = true;
            for (Map.Entry<?, ?> entry : object.entrySet()) {
                if (!first) {
                    out.put(',');
                }
                first = false;
                out.string((String) entry.getKey());
                out.put(':');
                writeUtf8(entry.getValue(), out);
            }
            out.put('}');
        } else if (node instanceof List<?> array) {
            out.put('[');
            for (int i = 0; i < array.size(); i++) {
                if (i > 0) {
                    out.put(',');
                }
                writeUtf8(array.get(i), out);
            }
            out.put(']');
        } else {
            throw new IllegalArgumentException("not a JSON value: " + node.getClass().getName());
        }
    }

    /** A growable UTF-8 byte buffer with {@link #writeString}'s escaping. */
    private static final class Utf8Sink {
        private byte[] bytes = new byte[8192];
        private int size;
        /** Chars of a string value whose worst-case bytes are reserved at once. */
        private static final int STRING_BLOCK = 1024;

        private void ensure(int more) {
            if (size + more > bytes.length) {
                bytes = java.util.Arrays.copyOf(bytes, Math.max(bytes.length * 2, size + more));
            }
        }

        void put(char ascii) {
            ensure(1);
            bytes[size++] = (byte) ascii;
        }

        void ascii(String text) {
            int length = text.length();
            ensure(length);
            for (int i = 0; i < length; i++) {
                bytes[size++] = (byte) text.charAt(i);
            }
        }

        /** {@code text} as a JSON string, escaped exactly like {@link #writeString}. */
        void string(String text) {
            int length = text.length();
            // Worst case per char: a 6-byte \\uXXXX escape. Reserved for a
            // block of chars at a time, not for the whole string: one large
            // value (an embedded example of a few megabytes) would otherwise
            // make the buffer six times its length.
            ensure(2 + 6 * Math.min(length, STRING_BLOCK));
            byte[] b = bytes;
            int n = size;
            b[n++] = '"';
            for (int i = 0; i < length; i++) {
                if (i != 0 && i % STRING_BLOCK == 0) {
                    size = n;
                    ensure(1 + 6 * Math.min(length - i, STRING_BLOCK));
                    b = bytes;
                }
                char c = text.charAt(i);
                if (c >= 0x20 && c < 0x80 && c != '"' && c != '\\') {
                    b[n++] = (byte) c;
                    continue;
                }
                switch (c) {
                    case '"' -> { b[n++] = '\\'; b[n++] = '"'; }
                    case '\\' -> { b[n++] = '\\'; b[n++] = '\\'; }
                    case '\n' -> { b[n++] = '\\'; b[n++] = 'n'; }
                    case '\r' -> { b[n++] = '\\'; b[n++] = 'r'; }
                    case '\t' -> { b[n++] = '\\'; b[n++] = 't'; }
                    case '\b' -> { b[n++] = '\\'; b[n++] = 'b'; }
                    case '\f' -> { b[n++] = '\\'; b[n++] = 'f'; }
                    default -> {
                        if (c < 0x20 || Character.isSurrogate(c)) {
                            b[n++] = '\\';
                            b[n++] = 'u';
                            b[n++] = (byte) HEX.charAt(c >> 12);
                            b[n++] = (byte) HEX.charAt(c >> 8 & 0xF);
                            b[n++] = (byte) HEX.charAt(c >> 4 & 0xF);
                            b[n++] = (byte) HEX.charAt(c & 0xF);
                        } else if (c < 0x800) {
                            b[n++] = (byte) (0xC0 | c >> 6);
                            b[n++] = (byte) (0x80 | c & 0x3F);
                        } else {
                            b[n++] = (byte) (0xE0 | c >> 12);
                            b[n++] = (byte) (0x80 | c >> 6 & 0x3F);
                            b[n++] = (byte) (0x80 | c & 0x3F);
                        }
                    }
                }
            }
            b[n++] = '"';
            size = n;
        }

        byte[] toByteArray() {
            return java.util.Arrays.copyOf(bytes, size);
        }
    }

    private static void write(Object node, StringBuilder out) {
        if (node == null) {
            out.append("null");
        } else if (node instanceof String text) {
            writeString(text, out);
        } else if (node instanceof Boolean || node instanceof JsonNumber) {
            out.append(node);
        } else if (node instanceof Map<?, ?> object) {
            out.append('{');
            boolean first = true;
            for (Map.Entry<?, ?> entry : object.entrySet()) {
                if (!first) {
                    out.append(',');
                }
                first = false;
                writeString((String) entry.getKey(), out);
                out.append(':');
                write(entry.getValue(), out);
            }
            out.append('}');
        } else if (node instanceof List<?> array) {
            out.append('[');
            for (int i = 0; i < array.size(); i++) {
                if (i > 0) {
                    out.append(',');
                }
                write(array.get(i), out);
            }
            out.append(']');
        } else {
            throw new IllegalArgumentException("not a JSON value: " + node.getClass().getName());
        }
    }

    private static final String HEX = "0123456789abcdef";

    private static void writeString(String text, StringBuilder out) {
        out.append('"');
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            switch (c) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                case '\n' -> out.append("\\n");
                case '\r' -> out.append("\\r");
                case '\t' -> out.append("\\t");
                case '\b' -> out.append("\\b");
                case '\f' -> out.append("\\f");
                default -> {
                    if (c < 0x20 || Character.isSurrogate(c)) {
                        // Control characters must be escaped; surrogates are escaped so a
                        // lone one (from a "\\uD800" escape) survives the round trip.
                        out.append("\\u").append(HEX.charAt(c >> 12)).append(HEX.charAt(c >> 8 & 0xF))
                                .append(HEX.charAt(c >> 4 & 0xF)).append(HEX.charAt(c & 0xF));
                    } else {
                        out.append(c);
                    }
                }
            }
        }
        out.append('"');
    }

    /** Recursive-descent RFC 8259 parser. */
    private static final class Parser {
        private final String text;
        private int pos;

        Parser(String text) {
            this.text = text;
        }

        IllegalArgumentException error(String message) {
            return new IllegalArgumentException("invalid JSON at offset " + pos + ": " + message);
        }

        void skipWhitespace() {
            while (pos < text.length()) {
                char c = text.charAt(pos);
                if (c != ' ' && c != '\t' && c != '\n' && c != '\r') {
                    return;
                }
                pos++;
            }
        }

        Object value(int depth) {
            skipWhitespace();
            if (pos >= text.length()) {
                throw error("unexpected end of input");
            }
            char c = text.charAt(pos);
            return switch (c) {
                case '{' -> object(depth + 1);
                case '[' -> array(depth + 1);
                case '"' -> string();
                case 't' -> literal("true", Boolean.TRUE);
                case 'f' -> literal("false", Boolean.FALSE);
                case 'n' -> literal("null", null);
                default -> {
                    if (c == '-' || (c >= '0' && c <= '9')) {
                        yield number();
                    }
                    throw error("unexpected character '" + c + "'");
                }
            };
        }

        private void checkDepth(int depth) {
            if (depth > MAX_DEPTH) {
                throw error("nesting deeper than " + MAX_DEPTH);
            }
        }

        private Map<String, Object> object(int depth) {
            checkDepth(depth);
            pos++; // {
            Map<String, Object> object = new LinkedHashMap<>();
            skipWhitespace();
            if (consume('}')) {
                return object;
            }
            while (true) {
                skipWhitespace();
                if (pos >= text.length() || text.charAt(pos) != '"') {
                    throw error("expected a string key");
                }
                String key = string();
                skipWhitespace();
                expect(':');
                object.put(key, value(depth));
                skipWhitespace();
                if (consume('}')) {
                    return object;
                }
                expect(',');
            }
        }

        private List<Object> array(int depth) {
            checkDepth(depth);
            pos++; // [
            List<Object> array = new ArrayList<>();
            skipWhitespace();
            if (consume(']')) {
                return array;
            }
            while (true) {
                array.add(value(depth));
                skipWhitespace();
                if (consume(']')) {
                    return array;
                }
                expect(',');
            }
        }

        private boolean consume(char c) {
            if (pos < text.length() && text.charAt(pos) == c) {
                pos++;
                return true;
            }
            return false;
        }

        private void expect(char c) {
            if (!consume(c)) {
                throw error("expected '" + c + "'");
            }
        }

        private Object literal(String word, Object value) {
            if (!text.startsWith(word, pos)) {
                throw error("expected " + word);
            }
            pos += word.length();
            return value;
        }

        private String string() {
            pos++; // opening quote
            StringBuilder out = null;
            int start = pos;
            while (true) {
                if (pos >= text.length()) {
                    throw error("unterminated string");
                }
                char c = text.charAt(pos);
                if (c == '"') {
                    String tail = text.substring(start, pos++);
                    return out == null ? tail : out.append(tail).toString();
                }
                if (c < 0x20) {
                    throw error("unescaped control character in a string");
                }
                if (c != '\\') {
                    pos++;
                    continue;
                }
                if (out == null) {
                    out = new StringBuilder();
                }
                out.append(text, start, pos);
                pos++; // backslash
                if (pos >= text.length()) {
                    throw error("unterminated escape");
                }
                char escape = text.charAt(pos++);
                switch (escape) {
                    case '"', '\\', '/' -> out.append(escape);
                    case 'b' -> out.append('\b');
                    case 'f' -> out.append('\f');
                    case 'n' -> out.append('\n');
                    case 'r' -> out.append('\r');
                    case 't' -> out.append('\t');
                    case 'u' -> out.append(unicodeEscape());
                    default -> throw error("invalid escape '\\" + escape + "'");
                }
                start = pos;
            }
        }

        private char unicodeEscape() {
            if (pos + 4 > text.length()) {
                throw error("truncated \\u escape");
            }
            int value = 0;
            for (int i = 0; i < 4; i++) {
                // ASCII hex only (RFC 8259 HEXDIG): Character.digit would also take
                // fullwidth, Arabic-Indic, Devanagari, ... digits.
                int digit = hexDigit(text.charAt(pos++));
                if (digit < 0) {
                    throw error("invalid \\u escape");
                }
                value = value << 4 | digit;
            }
            return (char) value;
        }

        /** The value of an ASCII hex digit, or {@code -1}. */
        private static int hexDigit(char c) {
            if (c >= '0' && c <= '9') {
                return c - '0';
            }
            if (c >= 'a' && c <= 'f') {
                return c - 'a' + 10;
            }
            return c >= 'A' && c <= 'F' ? c - 'A' + 10 : -1;
        }

        private JsonNumber number() {
            int start = pos;
            consume('-');
            if (consume('0')) {
                // a leading zero stands alone
            } else if (!digits()) {
                throw error("invalid number");
            }
            if (consume('.') && !digits()) {
                throw error("invalid number");
            }
            if (consume('e') || consume('E')) {
                if (!consume('+')) {
                    consume('-');
                }
                if (!digits()) {
                    throw error("invalid number");
                }
            }
            // Kept as text: no value is computed here, so no exponent is out of range.
            return new JsonNumber(text.substring(start, pos));
        }

        /** Consume {@code [0-9]+}; false when there was none. */
        private boolean digits() {
            int start = pos;
            while (pos < text.length() && text.charAt(pos) >= '0' && text.charAt(pos) <= '9') {
                pos++;
            }
            return pos > start;
        }
    }
}
