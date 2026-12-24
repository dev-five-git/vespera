package com.devfive.vespera.bridge;

import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * The wire header JSON read and written a second way, for the oracle tests
 * ({@link WireEncodeOracleTest}, {@link WireDecodeOracleTest}): a strict
 * RFC 8259 parser and a char-by-char writer that share nothing with the
 * bridge's own code nor with a JSON library, plus the random strings both
 * tests feed. What either side of the wire accepts and emits beyond plain JSON
 * is documented in {@code crates/vespera_inprocess/src/wire}
 * ({@code header_read.rs}, {@code header_write.rs}).
 */
final class WireJsonOracle {
    private WireJsonOracle(String text) {
        this.text = text;
    }

    /**
     * Cases per fuzz test: a fast fixed-seed slice in the suite. Run the test
     * JVM with {@code -Dvespera.oracle.cases=5000000} (and another
     * {@code -Dvespera.oracle.seed}) for a long search.
     */
    static final int CASES = Integer.getInteger("vespera.oracle.cases", 15_000);
    static final long SEED = Long.getLong("vespera.oracle.seed", 0x5EED_0DDB_A11L);

    // ── Reading ───────────────────────────────────────────────────────────

    /** A number, as written. */
    record Num(String text) {}

    /** One member of an object; {@code escaped}: its name was written with an escape. */
    record Member(String name, boolean escaped, Object value) {}

    /** An object: every member in order, repeated names included. */
    record Obj(List<Member> members) {
        /** The value of the only member called {@code name}, {@code null} when there is none. */
        Object only(String name) {
            Object found = null;
            boolean seen = false;
            for (Member m : members) {
                if (m.name.equals(name)) {
                    if (seen) {
                        throw new AssertionError("duplicate member " + name);
                    }
                    seen = true;
                    found = m.value;
                }
            }
            return found;
        }
    }

    /** JSON {@code null}. */
    static final Object NULL = new Object();

    /** Not JSON (or not UTF-8, or a lone surrogate, which no Rust string can hold). */
    static final class NotJson extends Exception {
        private static final long serialVersionUID = 1L;

        NotJson(String what) {
            super(what, null, false, false);
        }
    }

    private static final Pattern NUMBER = Pattern.compile("-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?");

    private final String text;
    private int at;

    static Object parse(byte[] json, int off, int len) throws NotJson {
        String text;
        try {
            text = StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                    .onUnmappableCharacter(CodingErrorAction.REPORT)
                    .decode(ByteBuffer.wrap(json, off, len)).toString();
        } catch (CharacterCodingException notUtf8) {
            throw new NotJson("not UTF-8");
        }
        WireJsonOracle p = new WireJsonOracle(text);
        Object value = p.value();
        p.space();
        if (p.at != text.length()) {
            throw new NotJson("trailing content");
        }
        return value;
    }

    private void space() {
        while (at < text.length() && " \t\n\r".indexOf(text.charAt(at)) >= 0) {
            at++;
        }
    }

    private boolean next(char c) {
        if (at < text.length() && text.charAt(at) == c) {
            at++;
            return true;
        }
        return false;
    }

    private void need(char c) throws NotJson {
        if (!next(c)) {
            throw new NotJson("no " + c + " at " + at);
        }
    }

    private Object value() throws NotJson {
        space();
        if (at == text.length()) {
            throw new NotJson("no value");
        }
        switch (text.charAt(at)) {
            case '{' -> {
                at++;
                List<Member> members = new ArrayList<>();
                space();
                if (next('}')) {
                    return new Obj(members);
                }
                do {
                    space();
                    int from = at;
                    String name = string();
                    boolean escaped = text.substring(from, at).indexOf('\\') >= 0;
                    space();
                    need(':');
                    members.add(new Member(name, escaped, value()));
                    space();
                } while (next(','));
                need('}');
                return new Obj(members);
            }
            case '[' -> {
                at++;
                List<Object> elements = new ArrayList<>();
                space();
                if (next(']')) {
                    return elements;
                }
                do {
                    elements.add(value());
                    space();
                } while (next(','));
                need(']');
                return elements;
            }
            case '"' -> {
                return string();
            }
            default -> {
                for (String literal : new String[] {"true", "false", "null"}) {
                    if (text.startsWith(literal, at)) {
                        at += literal.length();
                        return literal.equals("null") ? NULL : Boolean.valueOf(literal);
                    }
                }
                Matcher number = NUMBER.matcher(text).region(at, text.length());
                if (!number.lookingAt()) {
                    throw new NotJson("no value at " + at);
                }
                at = number.end();
                return new Num(number.group());
            }
        }
    }

    private String string() throws NotJson {
        need('"');
        StringBuilder out = new StringBuilder();
        while (at < text.length()) {
            char c = text.charAt(at++);
            if (c == '"') {
                String s = out.toString();
                if (loneSurrogate(s) >= 0) {
                    throw new NotJson("lone surrogate");
                }
                return s;
            }
            if (c < ' ') {
                throw new NotJson("raw control char");
            }
            if (c != '\\') {
                out.append(c);
                continue;
            }
            if (at == text.length()) {
                break;
            }
            char e = text.charAt(at++);
            int simple = "\"\\/bfnrt".indexOf(e);
            if (simple >= 0) {
                out.append("\"\\/\b\f\n\r\t".charAt(simple));
            } else if (e == 'u' && at + 4 <= text.length()
                    && text.substring(at, at + 4).matches("[0-9a-fA-F]{4}")) {
                out.append((char) Integer.parseInt(text.substring(at, at + 4), 16));
                at += 4;
            } else {
                throw new NotJson("bad escape");
            }
        }
        throw new NotJson("unterminated string");
    }

    /** Index of the first unpaired surrogate of {@code s}, {@code -1} without one. */
    static int loneSurrogate(String s) {
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (Character.isHighSurrogate(c) && i + 1 < s.length() && Character.isLowSurrogate(s.charAt(i + 1))) {
                i++;
            } else if (Character.isSurrogate(c)) {
                return i;
            }
        }
        return -1;
    }

    /** {@code s} as the Rust side can hold it: each unpaired surrogate becomes U+FFFD. */
    static String scalar(String s) {
        StringBuilder out = new StringBuilder(s);
        for (int i; (i = loneSurrogate(out.toString())) >= 0; ) {
            out.setCharAt(i, '\uFFFD');
        }
        return out.toString();
    }

    // ── Writing ───────────────────────────────────────────────────────────

    /** {@code s} as serde_json writes it (an unpaired surrogate as U+FFFD), quotes included. */
    static String quoted(String s) {
        StringBuilder out = new StringBuilder("\"");
        for (char c : scalar(s).toCharArray()) {
            switch (c) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                case '\b' -> out.append("\\b");
                case '\t' -> out.append("\\t");
                case '\n' -> out.append("\\n");
                case '\f' -> out.append("\\f");
                case '\r' -> out.append("\\r");
                default -> {
                    if (c < ' ') {
                        out.append("\\u00").append(c < 0x10 ? "0" : "1").append("0123456789abcdef".charAt(c & 0xF));
                    } else {
                        out.append(c);
                    }
                }
            }
        }
        return out.append('"').toString();
    }

    // ── Random strings ────────────────────────────────────────────────────

    private static final String TOKEN = "abcdefghijklmnopqrstuvwxyz0123456789-_";
    private static final String ESCAPED = "\"\\\"\\/\b\t\n\f\r\u0000\u0001\u001F\u007F #]";

    /** A random length: mostly around the eight-byte steps of the word loops, now and then long. */
    static int length(Random rnd) {
        return switch (rnd.nextInt(20)) {
            case 0 -> 0;
            case 1 -> rnd.nextInt(3000);
            case 2, 3 -> rnd.nextInt(200);
            default -> rnd.nextInt(28);
        };
    }

    /** A lower-case header name; seldom one the bridge keeps as a shared String. */
    static String name(Random rnd) {
        if (rnd.nextInt(3) == 0) {
            return NAMES[rnd.nextInt(NAMES.length)];
        }
        StringBuilder out = new StringBuilder();
        for (int i = 1 + rnd.nextInt(rnd.nextInt(8) == 0 ? 80 : 24); i > 0; i--) {
            out.append(TOKEN.charAt(rnd.nextInt(TOKEN.length())));
        }
        return out.toString();
    }

    private static final String[] NAMES = {
        "content-type", "content-length", "cache-control", "etag", "set-cookie", "vary", "location", "date",
        "last-modified", "connection", "x-request-id", "x-content-type-options", "content-encoding", "version",
        "panicked", "handler_ran", "path", "code", "message", "x-frame-options", "x-frame-optionz",
    };

    /** Printable ASCII without a quote or a backslash. */
    static String plain(Random rnd, int length) {
        StringBuilder out = new StringBuilder(length);
        while (out.length() < length) {
            char c = (char) (' ' + rnd.nextInt(95));
            out.append(c == '"' || c == '\\' ? '.' : c);
        }
        return out.toString();
    }

    /** What a servlet container can hand over: chars up to U+00FF, few of them outside plain ASCII. */
    static String latin1(Random rnd, int length) {
        StringBuilder out = new StringBuilder(plain(rnd, length));
        for (int i = length == 0 ? 0 : rnd.nextInt(5); i > 0; i--) {
            out.setCharAt(rnd.nextInt(length), rnd.nextInt(3) == 0
                    ? (char) (0x80 + rnd.nextInt(0x80)) : ESCAPED.charAt(rnd.nextInt(ESCAPED.length())));
        }
        return out.toString();
    }

    /** Any chars at all: every UTF-8 width, unpaired surrogates, chars whose low byte alone looks like ASCII. */
    static String wide(Random rnd, int length) {
        StringBuilder out = new StringBuilder(latin1(rnd, length));
        for (int i = length == 0 ? 0 : 1 + rnd.nextInt(6); i > 0; i--) {
            int at = rnd.nextInt(out.length());
            switch (rnd.nextInt(5)) {
                case 0 -> out.setCharAt(at, (char) (0x100 * (1 + rnd.nextInt(7)) + rnd.nextInt(0x100)));
                case 1 -> out.setCharAt(at, (char) (0x800 + rnd.nextInt(0xD000)));
                case 2 -> out.insert(at, Character.toChars(0x10000 + rnd.nextInt(0x100000)));
                case 3 -> out.setCharAt(at, (char) (0xD800 + rnd.nextInt(0x800)));
                default -> out.setCharAt(at, (char) (0xE000 + rnd.nextInt(0x2000)));
            }
        }
        return out.toString();
    }

    /** {@link #plain}, {@link #latin1} or (one in four) {@link #wide}. */
    static String any(Random rnd) {
        int length = length(rnd);
        return switch (rnd.nextInt(4)) {
            case 0 -> wide(rnd, length);
            case 1 -> plain(rnd, length);
            default -> latin1(rnd, length);
        };
    }
}
