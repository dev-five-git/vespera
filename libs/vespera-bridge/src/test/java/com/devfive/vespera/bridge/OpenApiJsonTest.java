package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotSame;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.math.BigDecimal;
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
        assertEquals(new BigDecimal("1"), array.get(0));
        assertEquals(new BigDecimal("-2.50"), array.get(1));
        assertEquals(new BigDecimal("3e2"), array.get(2));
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
    void aRepeatedKeyKeepsItsFirstPositionAndLastValue() {
        Map<String, Object> object = OpenApiJson.asObject(OpenApiJson.parse("{\"a\":1,\"b\":2,\"a\":3}"));
        assertEquals(List.of("a", "b"), List.copyOf(object.keySet()));
        assertEquals(new BigDecimal("3"), object.get("a"));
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
