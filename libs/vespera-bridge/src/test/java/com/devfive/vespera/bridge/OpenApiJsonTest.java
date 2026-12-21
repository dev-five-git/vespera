package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;

/** {@link OpenApiJson}: the merger's Jackson-independent JSON tree. */
class OpenApiJsonTest {

    @Test
    void parsesEveryValueKindInDocumentOrder() {
        Object tree = OpenApiJson.parse("\uFEFF { \"b\": [1, -2.50, 3e2, true, false, null], \"a\": {\"x\": \"y\"} } ");
        Map<String, Object> object = OpenApiJson.asObject(tree);
        assertEquals(List.of("b", "a"), List.copyOf(object.keySet()));
        List<Object> array = OpenApiJson.asArray(object.get("b"));
        assertEquals(new OpenApiJson.JsonNumber("1"), array.get(0));
        assertEquals(new OpenApiJson.JsonNumber("-2.50"), array.get(1));
        assertEquals(new OpenApiJson.JsonNumber("3e2"), array.get(2));
        assertEquals(Boolean.TRUE, array.get(3));
        assertEquals(Boolean.FALSE, array.get(4));
        assertNull(array.get(5));
        assertEquals(Map.of("x", "y"), object.get("a"));
        assertNull(OpenApiJson.asObject(array));
        assertNull(OpenApiJson.asArray(object));
    }

    @Test
    void stringsDecodeAndReencodeEscapes() {
        String json = "\"q\\\" b\\\\ s\\/ \\b\\f\\n\\r\\t \\u00e9 \\ud83d\\ude00 \\u0001 caf\u00e9\"";
        String text = (String) OpenApiJson.parse(json);
        assertEquals("q\" b\\ s/ \b\f\n\r\t \u00e9 \uD83D\uDE00 \u0001 caf\u00e9", text);
        // Written back: control characters and surrogates escaped, other text as is.
        String written = OpenApiJson.write(text);
        assertEquals("\"q\\\" b\\\\ s/ \\b\\f\\n\\r\\t \u00e9 \\ud83d\\ude00 \\u0001 caf\u00e9\"", written);
        assertEquals(text, OpenApiJson.parse(written));
        // A lone surrogate survives the round trip.
        assertEquals("\uD800", OpenApiJson.parse(OpenApiJson.write("\uD800")));
        assertEquals("caf\u00e9", OpenApiJson.parse("\"caf\u00e9\"".getBytes(StandardCharsets.UTF_8)));
    }

    @Test
    void writeIsCompactAndRoundTrips() {
        String json = "{\"a\":[1,2.0,-3E+2,\"s\",true,null,{}],\"b\":{\"c\":[]}}";
        Object tree = OpenApiJson.parse(json);
        assertEquals(json, OpenApiJson.write(tree));
        assertEquals(tree, OpenApiJson.parse(OpenApiJson.write(tree)));
    }

    @Test
    void writeUtf8IsTheUtf8OfWrite() {
        java.util.Random random = new java.util.Random(7);
        char[] alphabet = {'a', '"', '\\', '/', '\n', '\r', '\t', '\b', '\f', '\u0000', '\u001f', ' ', '\u007f',
            '\u0080', '\u00e9', '\u07ff', '\u0800', '\u20ac', '\uffff', '\uD83D', '\uDE00', '\uD800'};
        for (int i = 0; i < 2_000; i++) {
            StringBuilder text = new StringBuilder();
            int length = random.nextInt(12);
            for (int c = 0; c < length; c++) {
                text.append(alphabet[random.nextInt(alphabet.length)]);
            }
            Map<String, Object> tree = new LinkedHashMap<>();
            tree.put(text.toString(), new ArrayList<>(List.of(text.toString(), new OpenApiJson.JsonNumber("-1.5e3"))));
            tree.put("n", null);
            tree.put("b", Boolean.FALSE);
            String expected = OpenApiJson.write(tree);
            assertEquals(expected, new String(OpenApiJson.writeUtf8(tree), StandardCharsets.UTF_8));
            // Lone surrogates are escaped, so the bytes are always valid UTF-8 and parse back.
            assertEquals(tree, OpenApiJson.parse(OpenApiJson.writeUtf8(tree)));
        }
        // Past the initial buffer.
        String big = "\u00e9x".repeat(50_000);
        assertEquals(OpenApiJson.write(big), new String(OpenApiJson.writeUtf8(big), StandardCharsets.UTF_8));
        assertThrows(IllegalArgumentException.class, () -> OpenApiJson.writeUtf8(new Object()));
    }

    /**
     * One large string value (an embedded example) must not make the writer
     * reserve its worst case of six bytes per char: the buffer grows with what
     * is written.
     */
    @Test
    void aLargeStringValueDoesNotReserveSixTimesItsLength() {
        String big = "x".repeat(6_000_000);
        com.sun.management.ThreadMXBean threads =
                (com.sun.management.ThreadMXBean) java.lang.management.ManagementFactory.getThreadMXBean();
        long id = Thread.currentThread().getId();
        OpenApiJson.writeUtf8(big);
        long before = threads.getThreadAllocatedBytes(id);
        byte[] out = OpenApiJson.writeUtf8(big);
        long allocated = threads.getThreadAllocatedBytes(id) - before;
        assertEquals(big.length() + 2, out.length);
        // Doubling to 8 MiB (about 16.7 MB in all) plus the exact copy: under 4x.
        // Reserving 6 bytes per char took a 36 MB buffer: 7x.
        org.junit.jupiter.api.Assertions.assertTrue(allocated < 5L * big.length(), "allocated " + allocated + " bytes for " + big.length());
    }

    @Test
    void malformedUtf8IsRejectedNotReplaced() {
        assertEquals("caf\u00e9 \uD83D\uDE00", OpenApiJson.parse(
                "\"caf\u00e9 \uD83D\uDE00\"".getBytes(StandardCharsets.UTF_8)));
        List<byte[]> bad = List.of(
                new byte[] {'"', (byte) 0xC3, '"'},                          // truncated sequence
                new byte[] {'"', (byte) 0xFF, '"'},                          // never valid in UTF-8
                new byte[] {'"', (byte) 0xC0, (byte) 0xAF, '"'},             // overlong '/'
                new byte[] {'"', (byte) 0xED, (byte) 0xA0, (byte) 0x80, '"'}, // encoded surrogate
                new byte[] {'"', (byte) 0x80, '"'});                         // lone continuation byte
        for (byte[] json : bad) {
            assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(json));
        }
    }

    @Test
    void numbersKeepTheirTextAndCompareByValue() {
        // BigDecimal#toString would write 1E+10, 1E-7 and 0.
        String json = "[1e10,0.0000001,-0,1E-2,-0.0,12345678901234567890123]";
        assertEquals(json, OpenApiJson.write(OpenApiJson.parse(json)));
        // Equal by value whatever the spelling (and hash-consistent).
        List<String> one = List.of("1", "1.0", "1e0", "10E-1", "0.1e1", "1.000");
        for (String a : one) {
            for (String b : one) {
                OpenApiJson.JsonNumber x = new OpenApiJson.JsonNumber(a);
                OpenApiJson.JsonNumber y = new OpenApiJson.JsonNumber(b);
                assertEquals(x, y, a + " vs " + b);
                assertEquals(x.hashCode(), y.hashCode(), a + " vs " + b);
            }
        }
        assertEquals(new OpenApiJson.JsonNumber("0"), new OpenApiJson.JsonNumber("-0.00"));
        assertEquals(new OpenApiJson.JsonNumber("0").hashCode(), new OpenApiJson.JsonNumber("-0e5").hashCode());
        assertEquals(OpenApiJson.parse("{\"a\":[1,2.50]}"), OpenApiJson.parse("{\"a\":[1.0,2.5]}"));
        org.junit.jupiter.api.Assertions.assertNotEquals(new OpenApiJson.JsonNumber("1"),
                new OpenApiJson.JsonNumber("1.0000000001"));
        org.junit.jupiter.api.Assertions.assertNotEquals(new OpenApiJson.JsonNumber("1"), "1");
    }

    /**
     * An exponent beyond {@code BigDecimal}'s {@code int} scale is still a JSON number: it
     * is read, written back as its text and compared by that text (never a failure).
     */
    @Test
    void numbersBeyondBigDecimalAreKeptAsText() {
        String json = "[1e2147483648,-1E-2147483649,1e99999999999,0e2147483648,10e2147483647,1e2147483647]";
        Object tree = OpenApiJson.parse(json);
        assertEquals(json, OpenApiJson.write(tree));
        assertEquals(json, new String(OpenApiJson.writeUtf8(tree), StandardCharsets.UTF_8));
        assertEquals(tree, OpenApiJson.parse(json));
        assertEquals(tree.hashCode(), OpenApiJson.parse(json).hashCode());
        assertEquals(tree, OpenApiJson.deepCopy(tree));

        OpenApiJson.JsonNumber beyond = new OpenApiJson.JsonNumber("1e2147483648");
        assertNull(beyond.value());
        assertEquals(beyond, new OpenApiJson.JsonNumber("1e2147483648"));
        assertEquals(beyond.hashCode(), new OpenApiJson.JsonNumber("1e2147483648").hashCode());
        // Another spelling of the same value is a different text: not equal, in either direction.
        org.junit.jupiter.api.Assertions.assertNotEquals(beyond, new OpenApiJson.JsonNumber("10e2147483647"));
        org.junit.jupiter.api.Assertions.assertNotEquals(new OpenApiJson.JsonNumber("10e2147483647"), beyond);
        org.junit.jupiter.api.Assertions.assertNotEquals(beyond, new OpenApiJson.JsonNumber("1"));
        org.junit.jupiter.api.Assertions.assertNotEquals(new OpenApiJson.JsonNumber("1"), beyond);

        // The largest scales BigDecimal does hold still compare by value, and hash alike
        // (stripTrailingZeros overflows the scale for the first one).
        OpenApiJson.JsonNumber edge = new OpenApiJson.JsonNumber("10e2147483647");
        OpenApiJson.JsonNumber same = new OpenApiJson.JsonNumber("100e2147483646");
        assertEquals(edge, same);
        assertEquals(edge.hashCode(), same.hashCode());
        assertEquals(new OpenApiJson.JsonNumber("1e2147483647"), new OpenApiJson.JsonNumber("10e2147483646"));
        assertEquals(new OpenApiJson.JsonNumber("1e2147483647").hashCode(),
                new OpenApiJson.JsonNumber("10e2147483646").hashCode());
        // The value is made on demand only: writing a number back never builds it.
        assertEquals("[1e400]", OpenApiJson.write(OpenApiJson.parse("[1e400]")));
    }

    @Test
    void aRepeatedKeyKeepsItsFirstPositionAndLastValue() {
        Map<String, Object> object = OpenApiJson.asObject(OpenApiJson.parse("{\"a\":1,\"b\":2,\"a\":3}"));
        assertEquals(List.of("a", "b"), List.copyOf(object.keySet()));
        assertEquals(new OpenApiJson.JsonNumber("3"), object.get("a"));
    }

    @Test
    void deepCopyCopiesContainersOnly() {
        Map<String, Object> inner = new LinkedHashMap<>(Map.of("k", "v"));
        List<Object> list = new ArrayList<>(List.of(inner));
        Map<String, Object> root = new LinkedHashMap<>(Map.of("list", list));
        @SuppressWarnings("unchecked")
        Map<String, Object> copy = (Map<String, Object>) OpenApiJson.deepCopy(root);
        assertEquals(root, copy);
        assertNotSame(list, copy.get("list"));
        assertNotSame(inner, OpenApiJson.asArray(copy.get("list")).get(0));
        inner.put("k", "changed");
        assertEquals("v", OpenApiJson.asObject(OpenApiJson.asArray(copy.get("list")).get(0)).get("k"));
    }

    @Test
    void malformedInputIsRejected() {
        for (String bad : List.of("", "{", "[1,]", "{\"a\" 1}", "{a:1}", "01", "1.", "-", "1e", "+1", ".5",
                "tru", "nul", "\"abc", "\"\\x\"", "\"\\u12\"", "\"\\u12G4\"", "\"a\u0001\"", "[1] 2", "{,}",
                "{\"a\":1,}")) {
            assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(bad), bad);
        }
        assertThrows(IllegalArgumentException.class, () -> OpenApiJson.write(new Object()));
    }

    @Test
    void unicodeEscapesTakeOnlyAsciiHexDigits() {
        assertEquals("\u00ff\u00ab", OpenApiJson.parse("\"\\u00ff\\u00AB\""));
        // Character.digit(c, 16) accepts all of these; RFC 8259 HEXDIG is ASCII only.
        for (String digit : List.of("\uFF11", "\uFF21", "\uFF41", "\u0661", "\u06F1", "\u0967")) {
            String bad = "\"\\u004" + digit + "\"";
            assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(bad), bad);
        }
    }

    @Test
    void nestingIsBoundedInsteadOfOverflowingTheStack() {
        String ok = "[".repeat(OpenApiJson.MAX_DEPTH) + "]".repeat(OpenApiJson.MAX_DEPTH);
        assertEquals(ok, OpenApiJson.write(OpenApiJson.parse(ok)));
        String deep = "[".repeat(OpenApiJson.MAX_DEPTH + 1) + "]".repeat(OpenApiJson.MAX_DEPTH + 1);
        assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(deep));
        String deepObject = "{\"a\":".repeat(100_000);
        assertThrows(IllegalArgumentException.class, () -> OpenApiJson.parse(deepObject));
    }
}
