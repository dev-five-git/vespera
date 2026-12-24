package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import org.junit.jupiter.api.Test;

/**
 * The request encoder against {@link WireJsonOracle}: every entry point must
 * produce, byte for byte, the header text a char-by-char writer builds, and
 * that text must read back, under the rules of the Rust request parser, as the
 * request that was put in.
 */
class WireEncodeOracleTest {

    /** One random request; {@code headers} may repeat a name. */
    private static final class Request implements VesperaBridge.HeaderSource {
        String app;
        String method;
        String path;
        String query;
        final List<String[]> headers = new ArrayList<>();
        String remoteAddr;
        String scheme;
        VesperaPrincipal principal;
        byte[] body;

        Request(Random rnd) {
            app = rnd.nextInt(4) == 0 ? " admin-" + rnd.nextInt(3) + "\t" : rnd.nextInt(8) == 0 ? " " : null;
            method = rnd.nextInt(10) == 0 ? WireJsonOracle.any(rnd)
                    : new String[] {"GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE"}[rnd.nextInt(8)];
            path = "/" + WireJsonOracle.any(rnd).replace('?', '!'); // the query has its own parameter
            query = rnd.nextInt(3) == 0 ? null : rnd.nextInt(6) == 0 ? "" : WireJsonOracle.any(rnd);
            for (int i = rnd.nextInt(4) == 0 ? 0 : rnd.nextInt(14); i > 0; i--) {
                headers.add(new String[] {
                    rnd.nextInt(20) == 0 ? WireJsonOracle.any(rnd) : WireJsonOracle.name(rnd), WireJsonOracle.any(rnd)});
            }
            if (rnd.nextInt(2) == 0) {
                remoteAddr = rnd.nextInt(5) == 0 ? WireJsonOracle.any(rnd) : "203.0.113." + rnd.nextInt(256) + ":"
                        + rnd.nextInt(65536);
            }
            scheme = new String[] {null, "http", "https", "wss\""}[rnd.nextInt(4)];
            if (rnd.nextInt(3) == 0) {
                List<String> authorities = new ArrayList<>();
                for (int i = rnd.nextInt(4); i > 0; i--) {
                    authorities.add(WireJsonOracle.any(rnd));
                }
                Map<String, String> attributes = new LinkedHashMap<>();
                for (int i = rnd.nextInt(4); i > 0; i--) {
                    attributes.put(WireJsonOracle.any(rnd), WireJsonOracle.any(rnd));
                }
                principal = new VesperaPrincipal(WireJsonOracle.any(rnd), authorities, attributes);
            }
            body = new byte[rnd.nextInt(3) == 0 ? 0 : rnd.nextInt(300)];
            rnd.nextBytes(body);
        }

        @Override
        public void writeTo(VesperaBridge.HeaderSink sink) {
            for (String[] header : headers) {
                sink.put(header[0], header[1]);
            }
        }

        @Override
        public String remoteAddr() {
            return remoteAddr;
        }

        @Override
        public String scheme() {
            return scheme;
        }

        @Override
        public VesperaPrincipal principal() {
            return principal;
        }

        String target() {
            return query == null || query.isEmpty() ? path : path + "?" + query;
        }

        /** The header text, written char by char; {@code extras}: the fields only a HeaderSource has. */
        String text(boolean extras) {
            StringBuilder out = new StringBuilder("{\"v\":1,\"method\":").append(WireJsonOracle.quoted(method))
                    .append(",\"path\":").append(quotedTarget());
            char sep = '{';
            for (String[] header : headers) {
                out.append(sep == '{' ? ",\"headers\":{" : ",").append(WireJsonOracle.quoted(header[0])).append(':')
                        .append(WireJsonOracle.quoted(header[1]));
                sep = ',';
            }
            out.append(sep == ',' ? "}" : "");
            if (extras && remoteAddr != null) {
                out.append(",\"remote_addr\":").append(WireJsonOracle.quoted(remoteAddr));
            }
            if (extras && scheme != null) {
                out.append(",\"scheme\":").append(WireJsonOracle.quoted(scheme));
            }
            if (extras && principal != null) {
                out.append(",\"principal\":{\"name\":").append(WireJsonOracle.quoted(principal.name()));
                if (!principal.authorities().isEmpty()) {
                    out.append(",\"authorities\":[").append(String.join(",",
                            principal.authorities().stream().map(WireJsonOracle::quoted).toList())).append(']');
                }
                if (!principal.attributes().isEmpty()) {
                    out.append(",\"attributes\":{").append(String.join(",", principal.attributes().entrySet().stream()
                            .map(e -> WireJsonOracle.quoted(e.getKey()) + ":" + WireJsonOracle.quoted(e.getValue()))
                            .toList())).append('}');
                }
                out.append('}');
            }
            if (app != null && !app.isBlank()) {
                out.append(",\"app\":").append(WireJsonOracle.quoted(app.strip()));
            }
            return out.append('}').toString();
        }

        /** Path and query are escaped apart: a surrogate at the end of one does not pair with the other. */
        private String quotedTarget() {
            String quotedPath = WireJsonOracle.quoted(path);
            if (query == null || query.isEmpty()) {
                return quotedPath;
            }
            return quotedPath.substring(0, quotedPath.length() - 1) + "?" + WireJsonOracle.quoted(query).substring(1);
        }

        byte[] wire(boolean extras) {
            byte[] header = text(extras).getBytes(StandardCharsets.UTF_8);
            return ByteBuffer.allocate(4 + header.length + body.length).putInt(header.length).put(header).put(body)
                    .array();
        }
    }

    @Test
    void everyRequestIsTheReferenceTextAndReadsBackAsItself() throws Exception {
        Random rnd = new Random(WireJsonOracle.SEED);
        ByteBuffer direct = ByteBuffer.allocateDirect(1 << 20);
        BridgeThreadState.clear();
        for (int i = 0; i < WireJsonOracle.CASES; i++) {
            Request q = new Request(rnd);
            int entry = rnd.nextInt(5);
            Map<String, String> map = new LinkedHashMap<>();
            if (entry == 4) {
                q.headers.removeIf(header -> map.putIfAbsent(header[0], header[1]) != null);
            }
            byte[] expected = q.wire(true);
            String at = "case " + i;
            switch (entry) {
                case 0 -> assertArrayEquals(expected, VesperaWireCodec.encodeRequest(
                        q.app, q.method, q.path, (CharSequence) q.query, q, q.body), at);
                case 1 -> assertArrayEquals(expected, VesperaWireCodec.encodeRequest(q.app, q.method, q.path,
                        q.query == null ? null : new StringBuilder(q.query), q, q.body.length,
                        (wire, offset) -> System.arraycopy(q.body, 0, wire, offset, q.body.length)), at);
                case 2 -> {
                    int length = VesperaWireCodec.encodeRequestInto(
                            q.app, q.method, q.path, q.query, q, q.body, direct);
                    byte[] written = new byte[length];
                    direct.get(0, written);
                    assertArrayEquals(expected, written, at);
                }
                case 3 -> VesperaDirectBufferPool.dispatchDirectPooledForBench(
                        q.app, q.method, q.path, q.query, q, q.body, false, (in, inLen, out) -> {
                            byte[] sent = new byte[inLen];
                            in.get(0, sent);
                            assertArrayEquals(expected, sent, at);
                            return 0;
                        });
                default -> {
                    byte[] plain = q.wire(false);
                    assertArrayEquals(plain, VesperaWireCodec.encodeRequest(
                            q.app, q.method, q.path, q.query, map, q.body), at);
                    int length = VesperaWireCodec.encodeRequestInto(
                            q.app, q.method, q.path, q.query, map, q.body, direct);
                    byte[] written = new byte[length];
                    direct.get(0, written);
                    assertArrayEquals(plain, written, at);
                }
            }
            assertReadsBack(q, expected, at);
        }
        BridgeThreadState.clear();
    }

    /** The reference text itself, read under the rules of {@code header_read.rs}. */
    private static void assertReadsBack(Request q, byte[] wire, String at) throws Exception {
        int headerLen = ByteBuffer.wrap(wire).getInt();
        WireJsonOracle.Obj root = (WireJsonOracle.Obj) WireJsonOracle.parse(wire, 4, headerLen);
        assertEquals("1", ((WireJsonOracle.Num) root.only("v")).text(), at);
        assertEquals(WireJsonOracle.scalar(q.method), root.only("method"), at);
        String target = q.query == null || q.query.isEmpty() ? WireJsonOracle.scalar(q.path)
                : WireJsonOracle.scalar(q.path) + "?" + WireJsonOracle.scalar(q.query);
        assertEquals(target, root.only("path"), at);
        assertMembers(q.headers, root.only("headers"), at);
        assertEquals(q.remoteAddr == null ? null : WireJsonOracle.scalar(q.remoteAddr), root.only("remote_addr"), at);
        assertEquals(q.scheme, root.only("scheme"), at);
        assertEquals(q.app == null || q.app.isBlank() ? null : q.app.strip(), root.only("app"), at);
        WireJsonOracle.Obj principal = (WireJsonOracle.Obj) root.only("principal");
        assertEquals(q.principal == null, principal == null, at);
        if (principal != null) {
            assertEquals(WireJsonOracle.scalar(q.principal.name()), principal.only("name"), at);
            Object authorities = principal.only("authorities");
            assertEquals(q.principal.authorities().stream().map(WireJsonOracle::scalar).toList(),
                    authorities == null ? List.of() : authorities, at);
            assertMembers(q.principal.attributes().entrySet().stream()
                    .map(e -> new String[] {e.getKey(), e.getValue()}).toList(), principal.only("attributes"), at);
        }
    }

    private static void assertMembers(List<String[]> expected, Object object, String at) {
        assertEquals(expected.isEmpty(), object == null, at);
        List<WireJsonOracle.Member> members =
                object == null ? List.of() : ((WireJsonOracle.Obj) object).members();
        assertEquals(expected.size(), members.size(), at);
        for (int i = 0; i < members.size(); i++) {
            assertEquals(WireJsonOracle.scalar(expected.get(i)[0]), members.get(i).name(), at);
            assertEquals(WireJsonOracle.scalar(expected.get(i)[1]), members.get(i).value(), at);
        }
    }

    // ── The bulk writer at every edge of its words ────────────────────────

    /** The special chars, and plain ones that sit next to them in the word arithmetic. */
    private static final char[] EDGES = {
        '"', '\\', '\0', '\u001F', ' ', '!', '#', '[', ']', '\u007F', '\u0080', '\u00FF', '\n', '\u0141', '\uD800'};

    /**
     * Every length up to three words, one special char at every position, every
     * distance from the start of the buffer to two words, with and without room
     * for what the escapes add.
     */
    @Test
    void aStringIsWrittenRightWhereverItsSpecialCharsAre() {
        for (int before = 0; before <= 17; before++) {
            byte[] lead = new byte[before];
            java.util.Arrays.fill(lead, (byte) '"'); // never to be taken for part of the string
            for (int length = 0; length <= 26; length++) {
                char[] chars = "abcdefghijklmnopqrstuvwxyz".substring(0, length).toCharArray();
                assertBody(lead, new String(chars));
                for (int position = 0; position < length; position++) {
                    char kept = chars[position];
                    for (char edge : EDGES) {
                        chars[position] = edge;
                        assertBody(lead, new String(chars));
                        if (position + 1 < length) {
                            // A stray hit right behind a real one ('#' after a quote, ']' after a backslash).
                            char next = chars[position + 1];
                            chars[position + 1] = (char) (edge + 1);
                            assertBody(lead, new String(chars));
                            chars[position + 1] = next;
                        }
                    }
                    chars[position] = kept;
                }
            }
        }
    }

    private static void assertBody(byte[] lead, String s) {
        String quoted = WireJsonOracle.quoted(s);
        byte[] expected = quoted.substring(1, quoted.length() - 1).getBytes(StandardCharsets.UTF_8);
        for (int room : new int[] {0, 1, 2 * s.length() + 64}) {
            ExposedByteArrayOutputStream out = new ExposedByteArrayOutputStream(lead.length + room);
            out.putBytes(lead);
            VesperaWireCodec.writeJsonStringBody(out, s);
            byte[] written = out.toByteArray();
            if (!java.util.Arrays.equals(expected, 0, expected.length, written, lead.length, written.length)) {
                assertEquals(new String(expected, StandardCharsets.UTF_8), new String(written, lead.length,
                        written.length - lead.length, StandardCharsets.UTF_8), "after " + lead.length + " bytes");
            }
            if (lead.length <= 1) {
                assertVerbatimStart(lead, s, room);
            }
        }
    }

    /** The chars of a builder (a query) are copied up to the first one that is written differently. */
    private static void assertVerbatimStart(byte[] lead, String s, int room) {
        int verbatim = 0;
        while (verbatim < s.length() && s.charAt(verbatim) < 0x80
                && WireJsonOracle.quoted(s.substring(verbatim, verbatim + 1)).length() == 3) {
            verbatim++;
        }
        ExposedByteArrayOutputStream out = new ExposedByteArrayOutputStream(lead.length + room);
        out.putBytes(lead);
        assertEquals(verbatim, out.putVerbatimStart(new StringBuilder(s)), s);
        assertEquals(s.substring(0, verbatim), new String(out.backingArray(), lead.length,
                out.length() - lead.length, StandardCharsets.UTF_8));
    }

    /** A header too large for the buffer is refused, whatever the {@code int} sum of the lengths says. */
    @Test
    void theBufferRefusesWhatItCannotHoldInsteadOfOverflowing() {
        ExposedByteArrayOutputStream out = new ExposedByteArrayOutputStream(16);
        out.putBytes(new byte[10]);
        for (int extra : new int[] {Integer.MAX_VALUE, Integer.MAX_VALUE - 5, VesperaWireCodec.MAX_HEADER_BUFFER_BYTES}) {
            IllegalArgumentException refused =
                    assertThrows(IllegalArgumentException.class, () -> out.ensure(extra));
            assertTrue(refused.getMessage().contains("67108864"), refused.getMessage());
        }
        out.ensure(6);
        assertEquals(16, out.capacity(), "fits");
        out.ensure(7);
        assertEquals(32, out.capacity());
        assertEquals(10, out.length());
    }
}
