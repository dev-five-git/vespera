package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;

/**
 * The allocation-lean client paths produce exactly what the former ones did:
 * percent-encoding, text bodies encoded straight into the wire, the charset
 * parameter scan, the header store, and the single-object {@code sendAsync} future.
 * The {@code reference*} methods are the former implementations, verbatim.
 */
class VesperaClientEncodingParityTest {

    // ── Former implementations (reference) ──────────────────────────────

    private static final char[] HEX = "0123456789ABCDEF".toCharArray();

    private static boolean unreserved(char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')
                || c == '-' || c == '.' || c == '_' || c == '~';
    }

    static String referencePercentEncode(String s) {
        int n = s.length();
        int i = 0;
        while (i < n && unreserved(s.charAt(i))) {
            i++;
        }
        if (i == n) {
            return s;
        }
        StringBuilder sb = new StringBuilder(n + 16).append(s, 0, i);
        byte[] bytes = VesperaClient.utf8(s.substring(i));
        for (byte b : bytes) {
            int c = b & 0xFF;
            if (c < 0x80 && unreserved((char) c)) {
                sb.append((char) c);
            } else {
                sb.append('%').append(HEX[c >> 4]).append(HEX[c & 0xF]);
            }
        }
        return sb.toString();
    }

    static String referenceCharsetParameter(String contentType) {
        if (contentType == null) {
            return null;
        }
        for (String param : contentType.split(";")) {
            String p = param.trim();
            if (p.regionMatches(true, 0, "charset=", 0, 8)) {
                String name = p.substring(8).trim();
                if (name.length() >= 2 && name.charAt(0) == '"' && name.charAt(name.length() - 1) == '"') {
                    name = name.substring(1, name.length() - 1);
                }
                return name;
            }
        }
        return null;
    }

    // ── Corpus ──────────────────────────────────────────────────────────

    private static final String[] ATOMS = {
        "a", "Z", "0", "-", ".", "_", "~", " ", "+", "&", "=", "?", "#", "/", ":", "@", "!", "$", "'",
        "(", ")", "*", ",", ";", "%", "\"", "<", ">", "\\", "^", "`", "{", "|", "}", "\u0000", "\u001f",
        "\u007f", "\u0080", "é", "ÿ", "\u07ff", "\u0800", "€", "한", "\uffff", "\ud83d\ude00", "\ud800",
        "\udc00", "\udbff\udfff", "\t", "\r\n",
    };

    private static List<String> corpus() {
        List<String> out = new ArrayList<>(List.of("", "plain", "hello world", "a+b", "x=1&y=2",
                "\ud800", "\udc00", "a\ud800", "\ud800a", "\ud800\ud800", "\udc00\ud800", "\ud83d\ude00",
                "\ud83d\ude00\ud800", "€uro", "~unreserved-._"));
        Random random = new Random(20261221);
        for (int i = 0; i < 4000; i++) {
            StringBuilder sb = new StringBuilder();
            int atoms = random.nextInt(8);
            for (int j = 0; j < atoms; j++) {
                sb.append(ATOMS[random.nextInt(ATOMS.length)]);
            }
            out.add(sb.toString());
        }
        return out;
    }

    // ── C4: percent-encoding ────────────────────────────────────────────

    @ParameterizedTest
    @CsvSource(delimiter = '|', value = {
        "abc-._~XYZ09|abc-._~XYZ09",
        "'hello world'|hello%20world",
        "a+b|a%2Bb",
        "x=1&y=2|x%3D1%26y%3D2",
        "?#[]@!$'()*,;:/|%3F%23%5B%5D%40%21%24%27%28%29%2A%2C%3B%3A%2F",
        "é|%C3%A9",
        "€|%E2%82%AC",
        "\ud83d\ude00|%F0%9F%98%80",
        "a\ud800b|a%EF%BF%BDb",
        "\udc00|%EF%BF%BD",
        "%|%25",
    })
    void percentEncodingTable(String input, String expected) {
        assertEquals(expected, VesperaClient.percentEncode(input));
        StringBuilder sb = new StringBuilder("k=");
        VesperaClient.percentEncodeTo(sb, input);
        assertEquals("k=" + expected, sb.toString());
    }

    @Test
    void percentEncodingMatchesTheFormerImplementationOverACorpus() {
        for (String s : corpus()) {
            String expected = referencePercentEncode(s);
            assertEquals(expected, VesperaClient.percentEncode(s), () -> "input " + escape(s));
            StringBuilder sb = new StringBuilder("p");
            VesperaClient.percentEncodeTo(sb, s);
            assertEquals("p" + expected, sb.toString(), () -> "input " + escape(s));
        }
        String unchanged = "already-unreserved";
        assertSame(unchanged, VesperaClient.percentEncode(unchanged));
    }

    /**
     * What the other side decodes is what the caller passed: by
     * {@code java.net.URI}, and by the form decoding behind axum's
     * {@code Query} (a {@code +} is a space there, so a plus must be escaped).
     */
    @Test
    void encodedQueriesAndPathSegmentsDecodeBackToTheirText() throws Exception {
        VesperaClient client = new VesperaClient(new Recording(), null);
        for (String s : corpus()) {
            // An unpaired surrogate has no UTF-8 form: it is sent as U+FFFD.
            String sent = new String(VesperaClient.utf8(s), StandardCharsets.UTF_8);
            String query = client.get("/x").query("k" + s, s).query("n", 7).queryString();
            assertEquals("k" + sent + "=" + sent + "&n=7", new java.net.URI("http://h/x?" + query).getQuery(),
                    () -> "input " + escape(s));
            String[] pairs = query.split("&");
            assertEquals(2, pairs.length, () -> "input " + escape(s));
            int equals = pairs[0].indexOf('=');
            assertEquals("k" + sent, java.net.URLDecoder.decode(pairs[0].substring(0, equals), StandardCharsets.UTF_8));
            assertEquals(sent, java.net.URLDecoder.decode(pairs[0].substring(equals + 1), StandardCharsets.UTF_8));
            java.net.URI target = new java.net.URI("http://h/a/" + VesperaClient.encodePathSegment(s) + "/z");
            assertEquals("/a/" + sent + "/z", target.getPath(), () -> "input " + escape(s));
            assertEquals(4, target.getRawPath().split("/", -1).length, "one segment");
        }
    }

    // ── C3: text bodies straight into the wire ──────────────────────────

    @Test
    void utf8LengthAndWriteMatchUtf8OverACorpus() {
        for (String s : corpus()) {
            byte[] expected = VesperaClient.utf8(s);
            long length = VesperaClient.utf8Length(s);
            assertEquals(expected.length, length, () -> "input " + escape(s));
            byte[] dst = new byte[(int) length + 3];
            VesperaClient.writeUtf8(s, length, dst, 2);
            byte[] written = java.util.Arrays.copyOfRange(dst, 2, 2 + (int) length);
            assertArrayEquals(expected, written, () -> "input " + escape(s));
            assertEquals(0, dst[0]);
            assertEquals(0, dst[dst.length - 1]);
        }
    }

    /** Records the wire requests; answers a fixed response. */
    static final class Recording implements VesperaClient.Transport {
        final List<byte[]> requests = new ArrayList<>();
        CompletableFuture<byte[]> async;
        byte[] streamed;

        @Override
        public byte[] dispatch(byte[] wireRequest) {
            requests.add(wireRequest);
            return VesperaClientTest.responseWire(200, "{\"content-type\":\"text/plain\"}", null, "ok");
        }

        @Override
        public CompletableFuture<byte[]> dispatchAsync(byte[] wireRequest) {
            requests.add(wireRequest);
            return async != null ? async : CompletableFuture.completedFuture(dispatch(wireRequest));
        }

        @Override
        public byte[] dispatchStreaming(byte[] header, InputStream in, OutputStream out) throws java.io.IOException {
            requests.add(header);
            in.readAllBytes();
            out.write(streamed);
            return VesperaClientTest.responseWire(200, "{}", null, "");
        }
    }

    @Test
    void textBodiesProduceTheSameWireAsTheirFormerByteBodies() {
        for (String s : List.of("", "{\"a\":1}", "café", "ÿ" + "x".repeat(40), "x".repeat(40) + "\u0080", "é€\ud83d\ude00", "lone \ud800 high", "end \udc00", "x".repeat(70_000))) {
            Recording viaText = new Recording();
            Recording viaBytes = new Recording();
            new VesperaClient(viaText, null).post("/j").json(s).send();
            new VesperaClient(viaBytes, null).post("/j").json(VesperaClient.utf8(s)).send();
            assertArrayEquals(viaBytes.requests.get(0), viaText.requests.get(0), () -> "json " + escape(s));

            viaText.requests.clear();
            viaBytes.requests.clear();
            new VesperaClient(viaText, null).post("/t").text(s).send();
            new VesperaClient(viaBytes, null).post("/t").body(VesperaClient.utf8(s), "text/plain; charset=utf-8").send();
            assertArrayEquals(viaBytes.requests.get(0), viaText.requests.get(0), () -> "text " + escape(s));

            viaText.requests.clear();
            viaBytes.requests.clear();
            new VesperaClient(viaText, null).post("/t").body(s, "text/plain; charset=UTF8").send();
            new VesperaClient(viaBytes, null).post("/t").body(VesperaClient.utf8(s), "text/plain; charset=UTF8").send();
            assertArrayEquals(viaBytes.requests.get(0), viaText.requests.get(0), () -> "body " + escape(s));
        }
        Map<String, Object> fields = new LinkedHashMap<>();
        fields.put("name", "a b+c");
        fields.put("emoji", "\ud83d\ude00");
        fields.put("flag", null);
        Recording form = new Recording();
        new VesperaClient(form, null).post("/f").form(fields).sendAsync().join();
        byte[] wire = form.requests.get(0);
        int headerLen = ByteBuffer.wrap(wire).getInt();
        assertEquals("name=a%20b%2Bc&emoji=%F0%9F%98%80&flag",
                new String(wire, 4 + headerLen, wire.length - 4 - headerLen, StandardCharsets.US_ASCII));
    }

    @Test
    void laterBodySettersReplaceATextBody() {
        Recording t = new Recording();
        VesperaRequest request = new VesperaClient(t, null).post("/r").json("{\"text\":true}");
        request.body(new byte[] {1, 2, 3}, "application/octet-stream").send();
        byte[] wire = t.requests.get(0);
        int headerLen = ByteBuffer.wrap(wire).getInt();
        assertEquals(3, wire.length - 4 - headerLen);

        t.streamed = new byte[0];
        request.json("{}").body(new java.io.ByteArrayInputStream(new byte[] {9}), null).send();
        byte[] header = t.requests.get(1);
        assertEquals(4 + ByteBuffer.wrap(header).getInt(), header.length, "a streamed request header carries no body");
    }

    @Test
    void asciiCopyIsVerifiedAtEveryPositionAndLength() {
        for (int len = 0; len <= 40; len++) {
            String ascii = "a".repeat(len);
            byte[] dst = new byte[len + 5];
            assertTrue(VesperaClient.allLatin1(ascii));
            assertTrue(VesperaClient.copyIfAscii(ascii, dst, 3));
            assertArrayEquals(ascii.getBytes(StandardCharsets.US_ASCII), java.util.Arrays.copyOfRange(dst, 3, 3 + len));
            for (int at = 0; at < len; at++) {
                String latin = ascii.substring(0, at) + "\u00e9" + ascii.substring(at + 1);
                assertTrue(VesperaClient.allLatin1(latin));
                assertFalse(VesperaClient.copyIfAscii(latin, new byte[len + 5], 2), latin);
                assertFalse(VesperaClient.allLatin1(ascii.substring(0, at) + "\u0100" + ascii.substring(at + 1)));
            }
        }
    }

    // ── C6: charset parameter ───────────────────────────────────────────

    @Test
    void charsetParameterMatchesTheFormerParseOverACorpus() {
        String[] parts = {"text/plain", "application/json", " charset=utf-8", "charset=UTF-8", "CHARSET=\"iso-8859-1\"",
            " charset = x", "charset=", "charset=\"", "charset=\"\"", "\tcharset=\t\"a\"\t", "foo=bar", "",
            " ", "charset=\"quoted", "cHaRsEt=Shift_JIS", "charsetx=1", "\u0000charset=nul", "charset=a;b",
            "ſcharset=long-s", "charset=utf-16le "};
        List<String> types = new ArrayList<>();
        types.add(null);
        for (String a : parts) {
            types.add(a);
            for (String b : parts) {
                types.add(a + ";" + b);
                types.add(a + ";;" + b + ";");
            }
        }
        for (String type : types) {
            assertEquals(referenceCharsetParameter(type), VesperaResponse.charsetParameter(type),
                    () -> "content type " + escape(String.valueOf(type)));
            String name = referenceCharsetParameter(type);
            java.nio.charset.Charset expected;
            try {
                expected = name == null ? StandardCharsets.UTF_8 : java.nio.charset.Charset.forName(name);
            } catch (IllegalArgumentException unknown) {
                expected = StandardCharsets.UTF_8;
            }
            assertEquals(expected, VesperaResponse.charsetOf(type), () -> "content type " + escape(String.valueOf(type)));
        }
    }

    // ── C2: header store ────────────────────────────────────────────────

    @Test
    void headerStoreKeepsLinkedHashMapSemantics() {
        Recording t = new Recording();
        VesperaRequest r = new VesperaClient(t, null).get("/h");
        for (int i = 0; i < 20; i++) {
            r.header("X-H" + i, "v" + i);
        }
        r.header("x-h3", "replaced").removeHeader("X-H0").addHeader("x-h1", "more").addHeader("cookie", "a=1")
                .addHeader("Cookie", "b=2").removeHeader("x-h19").header("x-h0", "readded");
        assertEquals("replaced", r.headerValue("X-H3"));
        assertEquals("v1, more", r.headerValue("x-h1"));
        assertEquals("a=1; b=2", r.headerValue("cookie"));
        assertNull(r.headerValue("x-h19"));
        List<String> order = new ArrayList<>();
        new VesperaRequestHeaders(r).forEach((k, v) -> order.add(k + "=" + v));
        List<String> expected = new ArrayList<>();
        for (int i = 1; i < 19; i++) {
            expected.add("x-h" + i + "=" + (i == 1 ? "v1, more" : i == 3 ? "replaced" : "v" + i));
        }
        expected.add("cookie=a=1; b=2");
        expected.add("x-h0=readded");
        assertEquals(expected, order);
    }

    /** Reads the headers a request encodes, in wire order. */
    record VesperaRequestHeaders(VesperaRequest request) {
        void forEach(java.util.function.BiConsumer<String, String> each) {
            byte[] wire = request.encode(VesperaWireCodec.EMPTY_BODY);
            int len = ByteBuffer.wrap(wire).getInt();
            String json = new String(wire, 4, len, StandardCharsets.UTF_8);
            try {
                com.fasterxml.jackson.databind.JsonNode headers =
                        new com.fasterxml.jackson.databind.ObjectMapper().readTree(json).get("headers");
                headers.fields().forEachRemaining(e -> each.accept(e.getKey(), e.getValue().asText()));
            } catch (java.io.IOException e) {
                throw new AssertionError(e);
            }
        }
    }

    // ── C1: one-object sendAsync ────────────────────────────────────────

    @Test
    void cancellingTheCallersFutureCancelsTheNativeFuture() {
        for (String how : List.of("cancel", "completeExceptionally", "orTimeout", "obtrude")) {
            Recording t = new Recording();
            t.async = new CompletableFuture<>();
            CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/slow").sendAsync();
            assertFalse(t.async.isDone());
            switch (how) {
                case "cancel" -> assertTrue(out.cancel(true));
                case "completeExceptionally" -> assertTrue(out.completeExceptionally(new IllegalStateException("x")));
                case "orTimeout" -> assertThrows(ExecutionException.class,
                        () -> out.orTimeout(1, TimeUnit.MILLISECONDS).get(5, TimeUnit.SECONDS));
                default -> out.obtrudeException(new IllegalStateException("y"));
            }
            // orTimeout completes `out` on CompletableFuture's Delayer thread, which
            // publishes the completion (waking get() above) BEFORE it reaches
            // ClientAsyncSend's raw.cancel: the cancel arrives, just possibly after get()
            // returned. Wait for it instead of sampling isCancelled() (a flake on
            // JDK 25 CI); a cancel that never arrives still fails here (timeout).
            assertThrows(CancellationException.class, () -> t.async.get(5, TimeUnit.SECONDS),
                    how + " must cancel the native future (cancel0)");
            assertTrue(t.async.isCancelled(), how);
        }
    }

    @Test
    void sendAsyncCompletesWithTheDecodedResponseOrTheBareFailure() throws Exception {
        Recording t = new Recording();
        t.async = new CompletableFuture<>();
        CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/x").sendAsync();
        CompletableFuture<String> dependent = out.thenApply(VesperaResponse::bodyString);
        assertEquals(CompletableFuture.class, dependent.getClass(), "dependents are plain futures");
        t.async.complete(VesperaClientTest.responseWire(201, "{}", null, "made"));
        assertEquals(201, out.get().status());
        assertEquals("made", dependent.get());
        out.complete(null); // already done: no effect, no cancel of a done source
        assertEquals(201, out.get().status());

        Recording failing = new Recording();
        failing.async = CompletableFuture.failedFuture(new CompletionException(new IllegalStateException("inner")));
        ExecutionException wrapped = assertThrows(ExecutionException.class,
                () -> new VesperaClient(failing, null).get("/f").sendAsync().get());
        assertInstanceOf(IllegalStateException.class, wrapped.getCause(), "CompletionException is unwrapped");

        Recording malformed = new Recording();
        malformed.async = CompletableFuture.completedFuture(new byte[] {0, 0});
        ExecutionException bad = assertThrows(ExecutionException.class,
                () -> new VesperaClient(malformed, null).get("/m").sendAsync().get());
        assertInstanceOf(VesperaClientException.class, bad.getCause());
    }

    @Test
    void sendAsyncWithAnExecutorDecodesThereAndSurvivesARejection() throws Exception {
        Recording t = new Recording();
        List<Runnable> queued = new ArrayList<>();
        CompletableFuture<VesperaResponse> out = new VesperaClient(t, null).get("/e").sendAsync(queued::add);
        assertFalse(out.isDone(), "the decode waits for the executor");
        assertEquals(1, queued.size());
        queued.get(0).run();
        assertEquals(200, out.get().status());

        CompletableFuture<VesperaResponse> rejected = new VesperaClient(t, null).get("/e").sendAsync(task -> {
            throw new RejectedExecutionException("full");
        });
        // The handler ran: its response is decoded inline, not replaced by the rejection
        // (VesperaClientAsyncTest covers the bounded-pool shapes).
        assertEquals(200, rejected.get().status());

        Recording pending = new Recording();
        pending.async = new CompletableFuture<>();
        CompletableFuture<VesperaResponse> cancelled =
                new VesperaClient(pending, null).get("/e").sendAsync(Runnable::run);
        cancelled.cancel(false);
        assertTrue(pending.async.isCancelled());
        assertThrows(CancellationException.class, cancelled::join);
    }

    // ── Latin-1 text bodies: one header, the copied bytes re-encoded ────

    private static byte[] bodyOf(byte[] wire) {
        int headerLen = ByteBuffer.wrap(wire).getInt();
        return java.util.Arrays.copyOfRange(wire, 4 + headerLen, wire.length);
    }

    @Test
    void latin1TextBodiesAreTheirUtf8BytesAtEveryLengthAndPosition() {
        Random random = new Random(7);
        List<String> texts = new ArrayList<>();
        for (int len = 1; len <= 40; len++) {
            for (int at = 0; at < len; at++) {
                // One non-ASCII char at every position of every length (the 8-byte steps and tails).
                texts.add("a".repeat(at) + (char) (0x80 + (at * 7 + len) % 0x80) + "b".repeat(len - at - 1));
            }
            texts.add("\u00ff".repeat(len));
            texts.add("\u0080".repeat(len));
        }
        for (int i = 0; i < 300; i++) {
            StringBuilder sb = new StringBuilder();
            int len = random.nextInt(3000);
            int density = 1 + random.nextInt(40);
            for (int j = 0; j < len; j++) {
                sb.append((char) (random.nextInt(density) == 0 ? 0x80 + random.nextInt(0x80) : 0x20 + random.nextInt(0x5f)));
            }
            texts.add(sb.append('\u00e9').toString());
        }
        for (String text : texts) {
            assertTrue(VesperaClient.allLatin1(text));
            Recording viaText = new Recording();
            Recording viaBytes = new Recording();
            new VesperaClient(viaText, null).post("/l?q=1").header("x-a", "b").json(text).send();
            new VesperaClient(viaBytes, null).post("/l?q=1").header("x-a", "b").json(VesperaClient.utf8(text)).send();
            assertArrayEquals(viaBytes.requests.get(0), viaText.requests.get(0), () -> escape(text));
            assertArrayEquals(text.getBytes(StandardCharsets.UTF_8), bodyOf(viaText.requests.get(0)));
        }
        // The same request sent again builds the same wire (nothing of the first send is kept).
        Recording twice = new Recording();
        VesperaRequest request = new VesperaClient(twice, null).put("/again").text("d\u00e9j\u00e0 vu");
        request.send();
        request.send();
        assertArrayEquals(twice.requests.get(0), twice.requests.get(1));
        assertArrayEquals("d\u00e9j\u00e0 vu".getBytes(StandardCharsets.UTF_8), bodyOf(twice.requests.get(1)));
    }

    // ── text(): constant content type, no charset lookup ────────────────

    @Test
    void textIsBodyWithTheUtf8TextPlainContentType() {
        for (String text : List.of("", "plain", "caf\u00e9", "\u20ac \ud83d\ude00", "lone \ud800")) {
            Recording viaText = new Recording();
            Recording viaBody = new Recording();
            new VesperaClient(viaText, null).post("/t").text(text).send();
            new VesperaClient(viaBody, null).post("/t").body(VesperaClient.utf8(text), "text/plain; charset=utf-8").send();
            assertArrayEquals(viaBody.requests.get(0), viaText.requests.get(0), () -> escape(text));
        }
        VesperaRequest request = new VesperaClient(new Recording(), null).post("/t");
        assertEquals("text/plain; charset=utf-8", request.text("x").headerValue("Content-Type"));
        assertThrows(NullPointerException.class, () -> request.text(null));
    }

    @Test
    void utf8OrNoCharsetMatchesTheCharsetParameterOverACorpus() {
        String[] parts = {"text/plain", " charset=utf-8", "charset=UTF-8", "charset=\"Utf-8\"", "charset=utf8",
            "CHARSET=\"iso-8859-1\"", " charset = utf-8", "charset=", "charset=\"\"", "charset=utf-8x", "foo=bar", "",
            "charset=utf-16", "charset=\"utf-8", "\tcharset=\t\"utf-8\"\t"};
        List<String> types = new ArrayList<>();
        types.add(null);
        for (String a : parts) {
            types.add(a);
            for (String b : parts) {
                types.add(a + ";" + b);
            }
        }
        for (String type : types) {
            String name = referenceCharsetParameter(type);
            assertEquals(name == null || name.equalsIgnoreCase("utf-8"), VesperaResponse.declaresUtf8OrNoCharset(type),
                    () -> "content type " + escape(String.valueOf(type)));
        }
        // The fast path and the looked-up path send the same bytes; an alias still resolves.
        for (String type : List.of("text/plain", "text/plain; charset=UTF-8", "text/plain;charset=utf8",
                "text/plain; charset=\"utf-8\"")) {
            Recording t = new Recording();
            new VesperaClient(t, null).post("/c").body("caf\u00e9 \ud800", type).send();
            assertArrayEquals(VesperaClient.utf8("caf\u00e9 \ud800"), bodyOf(t.requests.get(0)), type);
        }
        assertThrows(IllegalArgumentException.class,
                () -> new VesperaClient(new Recording(), null).post("/c").body("x", "text/plain; charset=x-no-such"));
    }

    // ── The query builder is made on demand ─────────────────────────────

    @Test
    void theQueryIsBuiltOnDemandInOrder() {
        VesperaClient client = new VesperaClient(new Recording(), null);
        assertEquals("", client.get("/a").queryString());
        assertEquals("", client.get("/a?").queryString());
        assertEquals("", client.get("/a").rawQuery("").queryString());
        assertEquals("x=1", client.get("/a?").query("x", 1).queryString());
        assertEquals("b&c=d&e=f%20g&h", client.get("/a?b").rawQuery("c=d").query("e", "f g").query("h", null)
                .queryString());
        assertEquals("k=v&raw", client.get("/a").query(Map.of("k", "v")).rawQuery("raw").queryString());
        assertEquals("/a", client.get("/a?b=c").path());

        Recording none = new Recording();
        Recording some = new Recording();
        new VesperaClient(none, null).get("/q?").send();
        new VesperaClient(some, null).get("/q?").query("p", "1 2").send();
        String headerNone = new String(none.requests.get(0), 4, none.requests.get(0).length - 4, StandardCharsets.UTF_8);
        String headerSome = new String(some.requests.get(0), 4, some.requests.get(0).length - 4, StandardCharsets.UTF_8);
        assertFalse(headerNone.contains("?"), headerNone);
        assertTrue(headerSome.contains("/q?p=1%202"), headerSome);
    }

    // ── C7: streamed responses keep no oversized buffer ─────────────────

    @Test
    void streamedResponseDropsAnOversizedGrowthBuffer() throws Exception {
        Field array = VesperaResponse.class.getDeclaredField("bodyArray");
        array.setAccessible(true);
        for (int size : new int[] {1, 70_000, 300 * 1024}) {
            Recording t = new Recording();
            t.streamed = new byte[size];
            new Random(size).nextBytes(t.streamed);
            VesperaResponse response = new VesperaClient(t, null).post("/s")
                    .body(new java.io.ByteArrayInputStream(new byte[] {1}), null).send();
            assertArrayEquals(t.streamed, response.bodyBytes());
            byte[] backing = (byte[]) array.get(response);
            assertTrue(backing.length - size <= 64 * 1024,
                    "retained " + backing.length + " bytes for a " + size + "-byte body");
        }
    }

    private static String escape(String s) {
        StringBuilder sb = new StringBuilder();
        for (char c : s.toCharArray()) {
            sb.append(c < 0x20 || c > 0x7e ? String.format("\\u%04x", (int) c) : String.valueOf(c));
        }
        return sb.toString();
    }
}
