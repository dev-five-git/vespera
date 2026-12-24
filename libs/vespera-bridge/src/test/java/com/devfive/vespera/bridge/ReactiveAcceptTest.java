package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.netty.handler.codec.http.DefaultHttpHeaders;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.http.HttpHeaders;
import org.springframework.http.support.Netty4HeadersAdapter;

/**
 * {@link ReactiveAccept#classify} must answer exactly what the old path did:
 * {@code String.join(", ", getValuesAsList(ACCEPT))} classified by
 * {@link SmartDispatchModeResolver} ({@link ReactiveAccept#classifyJoined}) —
 * differential over hand-picked odd values and a generated corpus, on Spring's
 * own map and on the Netty adapter reactor-netty requests carry.
 */
class ReactiveAcceptTest {

    private static HttpHeaders map(List<String> lines) {
        HttpHeaders headers = new HttpHeaders();
        for (String line : lines) {
            headers.add(HttpHeaders.ACCEPT, line);
        }
        return headers;
    }

    private static HttpHeaders netty(List<String> lines) {
        DefaultHttpHeaders nettyHeaders = new DefaultHttpHeaders(false);
        for (String line : lines) {
            nettyHeaders.add(HttpHeaders.ACCEPT, line);
        }
        return new HttpHeaders(new Netty4HeadersAdapter(nettyHeaders));
    }

    private static void assertSame(List<String> lines) {
        for (HttpHeaders headers : List.of(map(lines), netty(lines))) {
            int expected = ReactiveAccept.classifyJoined(headers);
            assertEquals(expected, ReactiveAccept.classify(headers),
                    () -> "Accept lines " + lines.stream().map(ReactiveAcceptTest::show).toList());
            // What the proxy passes: the value its header walk met (all lines, if there are several).
            Object received = lines.isEmpty() ? null : lines.size() == 1 ? lines.get(0) : lines;
            assertEquals(expected, ReactiveAccept.classify(received, headers),
                    () -> "received Accept lines " + lines.stream().map(ReactiveAcceptTest::show).toList());
        }
    }

    private static String show(String line) {
        StringBuilder out = new StringBuilder("\"");
        for (char c : line.toCharArray()) {
            out.append(c >= 0x20 && c < 0x7F ? String.valueOf(c) : String.format("\\u%04X", (int) c));
        }
        return out.append('"').toString();
    }

    @ParameterizedTest
    @ValueSource(strings = {
        "", " ", ",", " , ,", "application/json", "*/*", "*", "text/*", "application/*",
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        "application/json, text/plain, */*", "text/event-stream", "TEXT/EVENT-STREAM",
        "text/event-stream;q=0", "text/event-stream; q=0", "text/event-stream;Q=0.000",
        "text/event-stream;q=0.001", "text/event-stream;q=1e-400", "text/event-stream;q=-0",
        "text/event-stream;q=0x0p0", "text/event-stream;q=-Infinity", "text/event-stream;q=NaN",
        "text/event-stream;q=", "text/event-stream;q=.0", "text/event-stream;q=0.", "text/event-stream;q=00000000000",
        "text/event-stream;q=0.00000000001", "text/event-stream;q=0f", "text/event-stream;q=0d",
        "text/event-stream;level=1;q=0", "text/event-stream;q=1;q=0", "text/event-stream;q = 0",
        "a, text/event-stream ;q=0", "a, text/event-stream; q = 0", "a, text/ event-stream",
        "\"text/event-stream\"", "a, \"text/event-stream\"", "\"a, text/event-stream\";q=0",
        "text/event-stream;q=\"0\"", "a,\ttext/event-stream", "\u2003text/event-stream",
        "a,\u2003text/event-stream;q=0", "text/event-stream\u0000", "application/x-ndjson;q=0.5",
        "application/stream+json", "appl\u0130cation/x-ndjson", "text/event-\u212Aream", ";q=0", "*/*;q=0",
        "text/*;q=0, application/json", "application/*;q=0.0", "*;q=0", "text/event-stream\\;q=0",
    })
    void oddValuesClassifyAsBefore(String accept) {
        assertSame(List.of(accept));
        assertSame(List.of(accept, accept));
        assertSame(List.of("application/json", accept));
        assertSame(List.of(accept, ""));
    }

    @Test
    void noAcceptMayStreamButDoesNotAskForIt() {
        int flags = ReactiveAccept.classify(new HttpHeaders());
        assertFalse((flags & ReactiveAccept.STREAMING) != 0);
        assertTrue((flags & ReactiveAccept.MAY_STREAM) != 0);
        assertSame(List.of());
    }

    @Test
    void commonHeadersTakeTheScanPath() {
        assertTrue(ReactiveAccept.simple(
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8"));
        assertTrue(ReactiveAccept.simple("application/json, text/plain, */*"));
        assertTrue(ReactiveAccept.simple("text/event-stream"));
        assertFalse(ReactiveAccept.simple("a,  b"), "two spaces: tokenizeQuoted drops the second");
        assertFalse(ReactiveAccept.simple("\"a\""));
        assertFalse(ReactiveAccept.simple(" a"));
    }

    private static final String[] PIECES = {
        "text/event-stream", "application/x-ndjson", "application/stream+json", "application/json",
        "*/*", "*", "text/*", "application/*", "text/html", "TEXT/Event-Stream", "q=", "Q=", ";", ",",
        " ", "  ", "\t", "0", "1", ".", "0.0", "0.000", "1e-400", "-0", "0x0p0", "e", "-", "+",
        "\"", "\\", "\u2003", "\u0000", "\u0130", "\u212A", "infinity", "Infinity", "NaN", "level=1",
    };

    @Test
    void generatedCorpusClassifiesAsBefore() {
        Random random = new Random(0x5EED);
        for (int round = 0; round < 60_000; round++) {
            int lineCount = 1 + random.nextInt(3);
            List<String> lines = new ArrayList<>(lineCount);
            for (int l = 0; l < lineCount; l++) {
                StringBuilder line = new StringBuilder();
                int pieces = random.nextInt(9);
                for (int p = 0; p < pieces; p++) {
                    line.append(PIECES[random.nextInt(PIECES.length)]);
                }
                lines.add(line.toString());
            }
            assertSame(lines);
        }
    }
}
