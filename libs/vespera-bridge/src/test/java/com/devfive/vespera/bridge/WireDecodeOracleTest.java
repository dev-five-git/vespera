package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.TreeMap;
import java.util.concurrent.TimeUnit;
import java.util.function.BiConsumer;
import java.util.stream.Collectors;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;

/**
 * The response-header reader against {@link WireJsonOracle}: random headers in
 * the layout of {@code header_write.rs} and in every other valid spelling, and
 * mutations of both.
 *
 * <ul>
 *   <li>A header that is valid JSON gives exactly what an independent strict
 *       parser says it holds, or is refused where its schema is violated.</li>
 *   <li>Anything else ends in a result (the reader is lenient about commas and
 *       about values it skips) or in an {@link IllegalArgumentException},
 *       never in another failure.</li>
 *   <li>Every entry point, over every kind of memory, agrees to the letter of
 *       the message; bytes around the header change nothing, a caller's array
 *       stays as it was, and nothing of an earlier header on the thread shows.</li>
 * </ul>
 */
@Timeout(value = 20, unit = TimeUnit.MINUTES)
class WireDecodeOracleTest {

    private static final List<String> ROOT_KEYS = List.of("status", "headers", "metadata", "validation_errors");

    // ── What a valid header means ─────────────────────────────────────────

    /** The schema is violated: the reader must refuse the header. */
    private static final class Refused extends Exception {
        private static final long serialVersionUID = 1L;

        Refused() {
            super(null, null, false, false);
        }
    }

    /** What {@code apply} delivers, in order. */
    private static final class Applied
            implements BiConsumer<String, String>, WireHeaderSinks.FlagSink, WireHeaderSinks.ContentLengthSink {
        int status = 500;
        final List<String> delivered = new ArrayList<>();
        boolean panicked;
        boolean handlerRan;

        @Override
        public void accept(String name, String value) {
            // The name is only recognised as a shared String when it has no escapes.
            delivered.add(name.equals("content-length") ? "length=" + contentLength(value) : name + "=" + value);
        }

        @Override
        public void acceptContentLength(long parsed) {
            delivered.add("length=" + parsed);
        }

        @Override
        public void markPanicked() {
            panicked = true;
        }

        @Override
        public void markHandlerRan() {
            handlerRan = true;
        }

        @Override
        public String toString() {
            return status + " " + delivered + " " + panicked + " " + handlerRan;
        }
    }

    private static long contentLength(String value) {
        String digits = value.replaceAll("^[ \t]+|[ \t]+$", "");
        return digits.matches("[0-9]{1,18}") ? Long.parseLong(digits) : -1;
    }

    private static int status(Object value) throws Refused {
        if (!(value instanceof WireJsonOracle.Num number) || !number.text().matches("[1-9][0-9]{2}")) {
            throw new Refused();
        }
        return Integer.parseInt(number.text());
    }

    /** The root members; {@code null} when the reader's leniency for an escaped root key would show. */
    private static List<WireJsonOracle.Member> rootMembers(Object root) throws Refused {
        if (!(root instanceof WireJsonOracle.Obj object)) {
            throw new Refused();
        }
        List<String> seen = new ArrayList<>();
        for (WireJsonOracle.Member m : object.members()) {
            if (ROOT_KEYS.contains(m.name())) {
                if (m.escaped()) {
                    return null;
                }
                if (seen.contains(m.name())) {
                    throw new Refused();
                }
                seen.add(m.name());
            }
        }
        return object.members();
    }

    private static Applied expectedApply(List<WireJsonOracle.Member> root) throws Refused {
        Applied out = new Applied();
        for (WireJsonOracle.Member m : root) {
            if (m.name().equals("status")) {
                out.status = status(m.value());
            } else if (m.name().equals("headers") && m.value() instanceof WireJsonOracle.Obj headers) {
                for (WireJsonOracle.Member header : headers.members()) {
                    List<?> values = header.value() instanceof List<?> list ? list : List.of(header.value());
                    for (Object value : values) {
                        if (!(value instanceof String s)) {
                            throw new Refused();
                        }
                        out.accept(header.name(), s);
                    }
                }
            } else if (m.name().equals("metadata") && m.value() instanceof WireJsonOracle.Obj metadata) {
                for (WireJsonOracle.Member entry : metadata.members()) {
                    if (entry.value() instanceof String flag) {
                        if (entry.name().equals("panicked")) {
                            out.panicked = flag.equals("true");
                        } else if (entry.name().equals("handler_ran")) {
                            out.handlerRan = flag.equals("true");
                        }
                    }
                }
            }
        }
        return out;
    }

    private static String expectedDecode(List<WireJsonOracle.Member> root) throws Refused {
        int status = 500;
        Map<String, Object> headers = new LinkedHashMap<>();
        Map<String, String> metadata = new LinkedHashMap<>();
        List<Map<String, Object>> errors = null;
        for (WireJsonOracle.Member m : root) {
            if (m.name().equals("status")) {
                status = status(m.value());
            } else if (m.name().equals("headers") && m.value() instanceof WireJsonOracle.Obj object) {
                for (WireJsonOracle.Member header : object.members()) {
                    List<?> values = header.value() instanceof List<?> list ? list : List.of(header.value());
                    if (!values.stream().allMatch(String.class::isInstance)) {
                        throw new Refused();
                    }
                    headers.put(header.name(), header.value());
                }
            } else if (m.name().equals("metadata") && m.value() instanceof WireJsonOracle.Obj object) {
                for (WireJsonOracle.Member entry : object.members()) {
                    if (!(entry.value() instanceof String s)) {
                        throw new Refused();
                    }
                    metadata.put(entry.name(), s);
                }
            } else if (m.name().equals("validation_errors") && m.value() instanceof List<?> list) {
                errors = new ArrayList<>();
                for (Object element : list) {
                    if (element instanceof WireJsonOracle.Obj object) {
                        Map<String, Object> entry = new LinkedHashMap<>();
                        object.members().forEach(field -> entry.put(field.name(), primitive(field.value())));
                        errors.add(entry);
                    }
                }
            }
        }
        return decoded(status, headers, metadata, errors);
    }

    private static Object primitive(Object value) {
        if (value instanceof WireJsonOracle.Num number) {
            try {
                return Long.parseLong(number.text());
            } catch (NumberFormatException fractionOrTooLarge) {
                return Double.parseDouble(number.text());
            }
        }
        return value instanceof String || value instanceof Boolean ? value : null;
    }

    private static String decoded(int status, Map<String, Object> headers, Map<String, String> metadata,
            List<Map<String, Object>> errors) {
        // One- and no-entry metadata comes as Map.of, whose text is the same.
        return status + " " + (headers == null ? Map.of() : headers) + " " + metadata + " " + (errors == null
                ? "no errors" : errors.stream().map(entry -> entry.entrySet().stream()
                        .map(e -> e.getKey() + "=" + e.getValue()
                                + (e.getValue() == null ? "" : e.getValue().getClass().getSimpleName()))
                        .toList()).toList());
    }

    // ── What the reader makes of it ───────────────────────────────────────

    private interface Parse {
        String run();
    }

    private static String outcome(Parse parse) {
        try {
            return parse.run();
        } catch (IllegalArgumentException refused) {
            return "! " + refused.getMessage();
        }
    }

    private static String applied(java.util.function.ToIntFunction<Applied> apply) {
        Applied sink = new Applied();
        sink.status = apply.applyAsInt(sink);
        return sink.toString();
    }

    private static String decoded(WireHeaderReader.Decoded d) {
        return decoded(d.status, d.headers, d.metadata, d.validationErrors);
    }

    private final ByteBuffer direct = ByteBuffer.allocateDirect(4 << 20);
    private int valid;
    private int refused;

    /** Run {@code json} through every entry point; see the class comment. */
    private void check(byte[] json, Random rnd) {
        int off = rnd.nextInt(12);
        int len = json.length;
        byte[] quotes = new byte[off + len + rnd.nextInt(20)];
        Arrays.fill(quotes, (byte) '"');
        System.arraycopy(json, 0, quotes, off, len);
        byte[] braces = new byte[off + len + rnd.nextInt(20)];
        Arrays.fill(braces, (byte) '}');
        System.arraycopy(json, 0, braces, off, len);
        byte[] untouched = quotes.clone();
        if (rnd.nextInt(50) == 0) {
            BridgeThreadState.clear();
        }

        String apply = outcome(() -> applied(sink -> WireHeaderReader.apply(quotes, off, len, sink)));
        assertEquals(apply, outcome(() -> applied(sink -> WireHeaderReader.apply(braces, off, len, sink))),
                "bytes around the header");
        BridgeThreadState state = BridgeThreadState.current();
        assertEquals(apply, outcome(() -> applied(sink -> WireHeaderReader.applyPooled(state, quotes, off, len, sink))),
                "pooled reader");
        assertEquals(apply, outcome(() -> applied(sink -> {
            // As WireResponseWriter does it: decoded in place in this thread's own copy.
            byte[] scratch = state.acquireScratch(off + len, WireHeaderStringSupport.SCRATCH_FLOOR);
            try {
                System.arraycopy(quotes, off, scratch, off, len);
                return WireHeaderReader.applyPooled(state, scratch, off, len, sink);
            } finally {
                state.releaseScratch(scratch, off + len, WireHeaderStringSupport.SCRATCH_FLOOR);
            }
        })), "in place");
        direct.put(0, quotes);
        assertEquals(apply, outcome(() -> applied(sink -> WireHeaderReader.apply(direct, off, len, sink))), "direct");
        ByteBuffer heap = ByteBuffer.wrap(quotes);
        assertEquals(apply, outcome(() -> applied(sink -> WireHeaderReader.apply(heap, off, len, sink))), "heap");

        String decode = outcome(() -> decoded(WireHeaderReader.decode(quotes, off, len)));
        assertEquals(decode, outcome(() -> decoded(WireHeaderReader.decode(braces, off, len))),
                "bytes around the header");
        assertEquals(decode, outcome(() -> decoded(WireHeaderReader.decode(direct, off, len))), "direct");
        assertArrayEquals(untouched, quotes, "a caller's array is only read");

        List<WireJsonOracle.Member> root;
        try {
            root = rootMembers(WireJsonOracle.parse(json, 0, len));
        } catch (WireJsonOracle.NotJson notJson) {
            return; // a result or the defined exception: outcome() lets nothing else pass
        } catch (Refused notAHeader) {
            root = List.of();
            assertTrue(apply.startsWith("! ") && decode.startsWith("! "), () -> apply + " / " + decode);
            refused++;
            return;
        }
        if (root == null) {
            return;
        }
        valid++;
        try {
            assertEquals(expectedApply(root).toString(), apply);
        } catch (Refused schema) {
            refused++;
            assertTrue(apply.startsWith("! "), apply);
        }
        try {
            assertEquals(expectedDecode(root), decode);
        } catch (Refused schema) {
            refused++;
            assertTrue(decode.startsWith("! "), decode);
        }
    }

    @Test
    void everyValidHeaderMeansWhatTheOracleReads() {
        Random rnd = new Random(WireJsonOracle.SEED);
        for (int i = 0; i < WireJsonOracle.CASES; i++) {
            String header = rnd.nextBoolean() ? rustHeader(rnd) : new Spelling(rnd).header();
            try {
                check(header.getBytes(StandardCharsets.UTF_8), rnd);
            } catch (Throwable failure) {
                throw new AssertionError("case " + i + ": " + header, failure);
            }
        }
        assertTrue(valid == WireJsonOracle.CASES, "only valid ones are generated: " + valid);
        assertTrue(refused > 0 && refused < valid / 2, "refused for their schema: " + refused);
        BridgeThreadState.clear();
    }

    @Test
    void aMutatedHeaderNeverEndsInAnythingUndefined() {
        Random rnd = new Random(~WireJsonOracle.SEED);
        for (int i = 0; i < WireJsonOracle.CASES; i++) {
            byte[] json = mutated((rnd.nextBoolean() ? rustHeader(rnd) : new Spelling(rnd).header())
                    .getBytes(StandardCharsets.UTF_8), rnd);
            try {
                check(json, rnd);
            } catch (Throwable failure) {
                throw new AssertionError("case " + i + ": " + java.util.HexFormat.of().formatHex(json), failure);
            }
        }
        assertTrue(valid > WireJsonOracle.CASES / 50, "still valid after the mutation: " + valid);
        BridgeThreadState.clear();
    }

    /**
     * Every first byte with the boundary values behind it: what the JDK's
     * strict decoder refuses (overlong forms, surrogates, beyond U+10FFFF, cut
     * off, stray bytes) is refused, never delivered as some other text.
     */
    @Test
    void onlyWellFormedUtf8IsDecoded() {
        Random rnd = new Random(WireJsonOracle.SEED);
        int[] second = {-1, 0x00, 0x7F, 0x80, 0x8F, 0x90, 0x9F, 0xA0, 0xBF, 0xC0, 0xFF};
        int[] later = {-1, 0x7F, 0x80, 0xBF, 0xC0};
        for (int b0 = 0x80; b0 < 0x100; b0++) {
            for (int b1 : second) {
                for (int b2 : later) {
                    for (int b3 : later) {
                        if (b1 < 0 && b2 >= 0 || b2 < 0 && b3 >= 0) {
                            continue; // the same bytes as without them
                        }
                        byte[] sequence = sequence(b0, b1, b2, b3);
                        byte[] json = splice("{\"v\":1,\"status\":200,\"headers\":{\"x\":\"a\"}}".getBytes(
                                StandardCharsets.US_ASCII), 36, 36, sequence);
                        String expected;
                        try {
                            expected = "200 {x=" + StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(sequence))
                                    + "a} {} no errors";
                        } catch (java.nio.charset.CharacterCodingException malformed) {
                            expected = "! ";
                        }
                        String decode = outcome(() -> decoded(WireHeaderReader.decode(json, 0, json.length)));
                        assertEquals(expected, expected.equals("! ") ? decode.substring(0, 2) : decode,
                                () -> java.util.HexFormat.of().formatHex(sequence));
                        if (rnd.nextInt(8) == 0) {
                            check(json, rnd);
                        }
                    }
                }
            }
        }
        BridgeThreadState.clear();
    }

    /** The bytes up to the first {@code -1}. */
    private static byte[] sequence(int... bytes) {
        int n = 0;
        while (n < bytes.length && bytes[n] >= 0) {
            n++;
        }
        byte[] out = new byte[n];
        for (int i = 0; i < n; i++) {
            out[i] = (byte) bytes[i];
        }
        return out;
    }

    /**
     * A sink that reads another response while its own is still being read (a
     * response wrapper that asks the engine): the inner parse gets its own
     * reader and string scratch, whatever the two read from.
     */
    @Test
    void aParseInsideAnotherDisturbsNeither() {
        byte[] outer = ("{\"v\":1,\"status\":201,\"headers\":{\"x-a\":\"\\\"one\\\"\",\"x-b\":[\"\\\"two\\\"\",\"2\\n\"],"
                + "\"x-c\":\"\u00E9\\\"three\\\"\"},\"metadata\":{\"version\":\"1\"}}").getBytes(StandardCharsets.UTF_8);
        byte[] inner = ("{\"v\":1,\"status\":404,\"headers\":{\"x-long\":\"\\\"" + "\\\\inner".repeat(40)
                + "\\\"\",\"x-a\":\"\u00FF\\t\"},\"metadata\":{\"version\":\"2\",\"panicked\":\"true\"}}")
                .getBytes(StandardCharsets.UTF_8);
        String outerApplied = "201 [x-a=\"one\", x-b=\"two\", x-b=2\n, x-c=\u00E9\"three\"] false false";
        String innerApplied = "404 [x-long=\"" + "\\inner".repeat(40) + "\", x-a=\u00FF\t] true false";
        ByteBuffer outerDirect = ByteBuffer.allocateDirect(outer.length).put(0, outer);
        ByteBuffer innerDirect = ByteBuffer.allocateDirect(inner.length).put(0, inner);
        BridgeThreadState.clear();
        BridgeThreadState state = BridgeThreadState.current();
        List<java.util.function.ToIntFunction<BiConsumer<String, String>>> entryPoints = List.of(
                sink -> WireHeaderReader.applyPooled(state, outer, 0, outer.length, sink),
                sink -> WireHeaderReader.apply(outerDirect, 0, outer.length, sink),
                sink -> {
                    byte[] scratch = state.acquireScratch(outer.length, WireHeaderStringSupport.SCRATCH_FLOOR);
                    try {
                        System.arraycopy(outer, 0, scratch, 0, outer.length);
                        return WireHeaderReader.applyPooled(state, scratch, 0, outer.length, sink);
                    } finally {
                        state.releaseScratch(scratch, outer.length, WireHeaderStringSupport.SCRATCH_FLOOR);
                    }
                });
        for (int round = 0; round < 3; round++) { // the first one finds nothing pooled yet
            for (java.util.function.ToIntFunction<BiConsumer<String, String>> entryPoint : entryPoints) {
                Applied seen = new Applied();
                seen.status = entryPoint.applyAsInt((name, value) -> {
                    assertEquals(innerApplied,
                            applied(sink -> WireHeaderReader.applyPooled(state, inner, 0, inner.length, sink)));
                    assertEquals(innerApplied,
                            applied(sink -> WireHeaderReader.apply(innerDirect, 0, inner.length, sink)));
                    assertEquals(404, WireHeaderReader.decode(inner, 0, inner.length).status);
                    seen.accept(name, value);
                });
                assertEquals(outerApplied, seen.toString());
            }
        }
        BridgeThreadState.clear();
    }

    // ── Generators ────────────────────────────────────────────────────────

    /** A header exactly as {@code header_write.rs} lays it out. */
    static String rustHeader(Random rnd) {
        Map<String, List<String>> headers = new TreeMap<>();
        for (int i = rnd.nextInt(12); i > 0; i--) {
            String name = WireJsonOracle.name(rnd);
            String value = switch (rnd.nextInt(6)) {
                case 0 -> COMMON[rnd.nextInt(COMMON.length)];
                case 1 -> "\"" + WireJsonOracle.plain(rnd, rnd.nextInt(40)) + "\"";
                case 2 -> Integer.toString(rnd.nextInt(1 << rnd.nextInt(31)));
                default -> WireJsonOracle.latin1(rnd, WireJsonOracle.length(rnd));
            };
            headers.computeIfAbsent(name, n -> new ArrayList<>()).add(value);
        }
        StringBuilder out = new StringBuilder("{\"v\":1,\"status\":").append(100 + rnd.nextInt(900))
                .append(",\"headers\":{").append(headers.entrySet().stream()
                        .map(e -> "\"" + e.getKey() + "\":" + (e.getValue().size() == 1
                                ? WireJsonOracle.quoted(e.getValue().get(0))
                                : e.getValue().stream().map(WireJsonOracle::quoted)
                                        .collect(Collectors.joining(",", "[", "]"))))
                        .collect(Collectors.joining(",")))
                .append("},\"metadata\":{\"version\":\"").append(VERSIONS[rnd.nextInt(VERSIONS.length)]).append('"')
                .append(new String[] {"", "", "", "", ",\"panicked\":\"true\"", ",\"handler_ran\":\"true\""}
                        [rnd.nextInt(6)])
                .append('}');
        if (rnd.nextInt(5) == 0) {
            List<String> errors = new ArrayList<>();
            for (int i = rnd.nextInt(4); i > 0; i--) {
                errors.add("{\"path\":" + WireJsonOracle.quoted("items[" + i + "].name")
                        + (rnd.nextBoolean() ? ",\"code\":\"length\"" : "")
                        + (rnd.nextBoolean() ? ",\"message\":" + WireJsonOracle.quoted(WireJsonOracle.any(rnd)) : "")
                        + "}");
            }
            out.append(",\"validation_errors\":[").append(String.join(",", errors)).append(']');
        }
        return out.append('}').toString();
    }

    private static final String[] COMMON = {
        "application/json", "text/html; charset=utf-8", "no-store", "nosniff", "gzip", "chunked", "true", "origin"};
    private static final String[] VERSIONS = {"0.10.1", "0.10.1", "0.10.2", "1", "", "0.10.1-rc.1+build.5"};

    /** Any other valid spelling: member order, white space, escapes, unknown members, odd types. */
    private record Spelling(Random rnd) {
        String header() {
            List<String> members = new ArrayList<>();
            if (rnd.nextInt(10) != 0) {
                members.add(member("status", rnd.nextInt(30) == 0 ? value(0) : "" + (100 + rnd.nextInt(900))));
            }
            if (rnd.nextInt(10) != 0) {
                members.add(member("headers", rnd.nextInt(30) == 0 ? value(0)
                        : object(rnd.nextInt(rnd.nextInt(8) == 0 ? 30 : 8), true)));
            }
            if (rnd.nextInt(5) != 0) {
                members.add(member("metadata", rnd.nextInt(30) == 0 ? value(0) : object(rnd.nextInt(4), true)));
            }
            if (rnd.nextInt(3) == 0) {
                List<String> errors = new ArrayList<>();
                for (int i = rnd.nextInt(3); i > 0; i--) {
                    errors.add(rnd.nextInt(10) == 0 ? value(0) : object(rnd.nextInt(5), false));
                }
                members.add(member("validation_errors", list(errors, '[', ']')));
            }
            for (int i = rnd.nextInt(3); i > 0; i--) {
                members.add(member("x" + WireJsonOracle.name(rnd), value(0)));
            }
            members.add(member("v", "1"));
            Collections.shuffle(members, rnd);
            return space() + list(members, '{', '}') + space();
        }

        private String member(String name, String value) {
            return "\"" + name + "\"" + space() + ":" + space() + value;
        }

        private String object(int size, boolean strings) {
            List<String> members = new ArrayList<>();
            for (; size > 0; size--) {
                String value = !strings || rnd.nextInt(60) == 0 ? value(1)
                        : rnd.nextInt(5) == 0 ? list(List.of(string(), string()), '[', ']') : string();
                members.add((rnd.nextInt(4) == 0 ? string() : "\"" + WireJsonOracle.name(rnd) + "\"")
                        + space() + ":" + space() + value);
            }
            return list(members, '{', '}');
        }

        private String list(List<String> elements, char open, char close) {
            return open + space() + String.join(space() + "," + space(), elements) + space() + close;
        }

        private String value(int depth) {
            return switch (rnd.nextInt(depth > 3 ? 6 : 8)) {
                case 0 -> "null";
                case 1 -> rnd.nextBoolean() ? "true" : "false";
                case 2 -> Long.toString(rnd.nextLong() >> rnd.nextInt(64));
                case 3 -> NUMBERS[rnd.nextInt(NUMBERS.length)];
                case 4, 5 -> string();
                case 6 -> object(rnd.nextInt(3), false);
                default -> list(List.of(value(depth + 1), value(depth + 1)), '[', ']');
            };
        }

        private static final String[] NUMBERS = {
            "0", "-0", "-1", "1.5", "-2.5e3", "1e400", "1E-7", "9223372036854775807", "9223372036854775808",
            "-9223372036854775809", "123456789012345678901234567890"};

        private String space() {
            return rnd.nextInt(5) != 0 ? "" : new String[] {" ", "\n", "\t", "\r\n  "}[rnd.nextInt(4)];
        }

        /** A string with any of its chars spelled as one of its escapes. */
        private String string() {
            String s = WireJsonOracle.scalar(WireJsonOracle.any(rnd));
            StringBuilder out = new StringBuilder("\"");
            int share = rnd.nextInt(3) == 0 ? 3 : 1000;
            for (char c : s.toCharArray()) {
                if (c == '/' && rnd.nextBoolean()) {
                    out.append("\\/");
                } else if (rnd.nextInt(share) == 0) {
                    // Both halves of a pair must be spelled the same way.
                    out.append(Character.isSurrogate(c) ? "" + c
                            : String.format(rnd.nextBoolean() ? "\\u%04x" : "\\u%04X", (int) c));
                } else {
                    String quoted = Character.isSurrogate(c) ? "\"" + c + "\"" : WireJsonOracle.quoted("" + c);
                    out.append(quoted, 1, quoted.length() - 1);
                }
            }
            if (rnd.nextInt(8) == 0) {
                out.append("\\ud83d\\uDE00");
            }
            return out.append('"').toString();
        }
    }

    private static final String[] TOKENS = {
        "\"", "\\", "{", "}", "[", "]", ",", ":", "\\u", "\\u00", "\\ud800", "\\udc00", "\\x", "null", "tru", "-", "1e",
        "\"status\":", "\"headers\":{", "\"metadata\":{", "\"validation_errors\":[", "}}", "0", " ", "\u0000", "\u00E9",
        "\"content-length\":\" 12\"", "\"panicked\":\"true\"", "\"handler_ran\":\"true\""};

    private static byte[] mutated(byte[] json, Random rnd) {
        byte[] out = json;
        for (int i = 1 + rnd.nextInt(3); i > 0 && out.length > 0; i--) {
            int at = rnd.nextInt(out.length);
            int span = Math.min(out.length - at, rnd.nextInt(3) == 0 ? rnd.nextInt(40) : 1);
            out = switch (rnd.nextInt(6)) {
                case 0 -> splice(out, at, at, TOKENS[rnd.nextInt(TOKENS.length)].getBytes(StandardCharsets.UTF_8));
                case 1 -> splice(out, at, at + span, new byte[0]);
                case 2 -> splice(out, at, at, Arrays.copyOfRange(out, at, at + span));
                case 3 -> splice(out, at, at + 1, new byte[] {(byte) rnd.nextInt(256)});
                case 4 -> splice(out, at, at + 1, new byte[] {(byte) (out[at] ^ 1 << rnd.nextInt(8))});
                default -> rnd.nextInt(3) == 0 ? Arrays.copyOf(out, at) : out;
            };
        }
        return out;
    }

    private static byte[] splice(byte[] from, int start, int end, byte[] by) {
        ByteBuffer out = ByteBuffer.allocate(from.length - (end - start) + by.length);
        return out.put(from, 0, start).put(by).put(from, end, from.length - end).array();
    }

    // ── The frame around it ───────────────────────────────────────────────

    /** Whatever the four length bytes say: the frame splits where they say, or is refused before anything is read. */
    @Test
    void aFrameSplitsWhereItsLengthSaysOrIsRefused() {
        Random rnd = new Random(WireJsonOracle.SEED);
        byte[] header = "{\"v\":1,\"status\":204,\"headers\":{},\"metadata\":{\"version\":\"1\"}}"
                .getBytes(StandardCharsets.UTF_8);
        for (int i = 0; i < 2_000; i++) {
            byte[] frame = new byte[rnd.nextInt(3) == 0 ? rnd.nextInt(8) : 4 + header.length + rnd.nextInt(9)];
            int claimed = switch (rnd.nextInt(4)) {
                case 0 -> rnd.nextInt();
                case 1 -> frame.length - 4 + rnd.nextInt(3) - 1;
                default -> header.length;
            };
            ByteBuffer.wrap(frame.length >= 4 ? frame : new byte[4]).putInt(claimed);
            System.arraycopy(header, 0, frame, Math.min(4, frame.length),
                    Math.max(0, Math.min(header.length, frame.length - 4)));
            // The length is big-endian whatever order the caller left the buffer in.
            direct.order(rnd.nextBoolean() ? ByteOrder.LITTLE_ENDIAN : ByteOrder.BIG_ENDIAN);
            direct.clear().put(0, frame).limit(frame.length);
            boolean fits = frame.length >= 4 && claimed >= 0 && claimed <= frame.length - 4;
            if (!fits) {
                assertThrows(IllegalArgumentException.class, () -> VesperaWireCodec.readHeaderLength(frame));
                assertThrows(IllegalArgumentException.class, () -> VesperaWireCodec.readHeaderLength(direct));
                assertThrows(IllegalArgumentException.class, () -> VesperaBridge.decodeResponse(frame));
                continue;
            }
            assertEquals(claimed, VesperaWireCodec.readHeaderLength(frame));
            assertEquals(claimed, VesperaWireCodec.readHeaderLength(direct));
            if (claimed == header.length) {
                VesperaBridge.DecodedResponse response = VesperaBridge.decodeResponse(frame);
                assertEquals(204, response.status());
                assertEquals(frame.length - 4 - claimed, response.body().remaining());
            }
        }
        direct.order(ByteOrder.BIG_ENDIAN);
    }
}
