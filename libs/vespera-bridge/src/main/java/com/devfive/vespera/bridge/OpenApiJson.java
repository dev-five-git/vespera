package com.devfive.vespera.bridge;

import java.math.BigDecimal;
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
 * {@link String}, a number a {@link BigDecimal} (written back exactly as read),
 * {@code true} / {@code false} a {@link Boolean} and {@code null} Java
 * {@code null}. Equality is {@link Object#equals} (deep for maps and lists).
 *
 * <p>The merger does its tree work here so it never links against a Jackson
 * major version: springdoc 2.x / 3.2.0 bring swagger-core 2.2.x on Jackson 2
 * ({@code com.fasterxml.jackson}), springdoc 3.2.1+ swagger-core 3 on
 * Jackson 3 ({@code tools.jackson}). Only the final text crosses into
 * swagger's own mapper ({@link SwaggerJson31}).
 */
final class OpenApiJson {

    /** Nesting bound (Jackson's default {@code maxNestingDepth}): deeper input is rejected, never a stack overflow. */
    static final int MAX_DEPTH = 1000;

    private OpenApiJson() {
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
            Map<String, Object> copy = new LinkedHashMap<>();
            object.forEach((key, value) -> copy.put(key, deepCopy(value)));
            return copy;
        }
        List<Object> array = asArray(node);
        if (array != null) {
            List<Object> copy = new ArrayList<>(array.size());
            array.forEach(value -> copy.add(deepCopy(value)));
            return copy;
        }
        return node;
    }

    /** Parse UTF-8 JSON text; malformed input throws {@link IllegalArgumentException}. */
    static Object parse(byte[] utf8) {
        return parse(new String(utf8, StandardCharsets.UTF_8));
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

    private static void write(Object node, StringBuilder out) {
        if (node == null) {
            out.append("null");
        } else if (node instanceof String text) {
            writeString(text, out);
        } else if (node instanceof Boolean || node instanceof BigDecimal) {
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

        private BigDecimal number() {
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
            return new BigDecimal(text.substring(start, pos));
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
