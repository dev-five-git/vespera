package com.devfive.vespera.bridge;

import static com.devfive.vespera.bridge.ReactiveTestSupport.responseWire;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import io.netty.handler.codec.http.DefaultHttpHeaders;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import org.springframework.http.support.Netty4HeadersAdapter;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.http.server.reactive.MockServerHttpResponse;

/**
 * Request headers forwarded by {@link ReactiveHeaderSource} (Connection tokens
 * from the raw field lines, one {@code forEach}, de-duplication without a set)
 * and the response-side discard of {@link ReactiveProxyResponse} without a
 * per-stream snapshot: both compared with the previous algorithm.
 */
class ReactiveHeaderForwardingTest {

    /** The previous token collection: a full forEach over every header. */
    private static Set<String> oldConnectionTokens(HttpHeaders headers) {
        AtomicReference<Set<String>> tokens = new AtomicReference<>();
        headers.forEach((name, values) -> {
            if (name.equalsIgnoreCase("connection") && values != null) {
                for (String value : values) {
                    if (value != null) {
                        tokens.set(HeaderPolicy.addConnectionTokens(tokens.get(), value));
                    }
                }
            }
        });
        return tokens.get();
    }

    /** The previous writeTo: HashSet de-duplication, the old token set. */
    private static List<String> oldForwarded(HttpHeaders headers, String excluded, String requestIdHeader,
            String requestId) {
        Set<String> tokens = oldConnectionTokens(headers);
        Set<String> seen = new HashSet<>();
        List<String> out = new ArrayList<>();
        headers.forEach((name, values) -> {
            String known = HeaderPolicy.knownLowerHeaderName(name);
            String lower = known != null ? known : name.toLowerCase(Locale.ROOT);
            if (!seen.add(lower) || HeaderPolicy.isHopByHopResponseHeader(lower)
                    || HeaderPolicy.isConnectionNominatedHeader(lower, tokens)
                    || lower.equals(excluded) || lower.equals(requestIdHeader)) {
                return;
            }
            out.add(lower + "=" + ReactiveHeaderSource.join(lower, values));
        });
        if (requestIdHeader != null) {
            out.add(requestIdHeader + "=" + requestId);
        }
        return out;
    }

    private static List<String> forwarded(HttpHeaders headers) {
        // The headers under test behind a real request (the source reads request.getHeaders()).
        ServerHttpRequest withHeaders = new ServerHttpRequestDecorator(MockServerHttpRequest.get("/x").build()) {
            @Override
            public HttpHeaders getHeaders() {
                return headers;
            }
        };
        List<String> out = new ArrayList<>();
        new ReactiveHeaderSource(withHeaders, "x-vespera-app", "x-request-id", "rid-1", null)
                .writeTo((name, value) -> out.add(name + "=" + value));
        return out;
    }

    private static HttpHeaders netty(Map<String, List<String>> lines) {
        DefaultHttpHeaders nettyHeaders = new DefaultHttpHeaders(false);
        lines.forEach((name, values) -> values.forEach(value -> nettyHeaders.add(name, value)));
        return new HttpHeaders(new Netty4HeadersAdapter(nettyHeaders));
    }

    private static HttpHeaders map(Map<String, List<String>> lines) {
        HttpHeaders headers = new HttpHeaders();
        lines.forEach((name, values) -> values.forEach(value -> headers.add(name, value)));
        return headers;
    }

    @ParameterizedTest
    @ValueSource(strings = {
        "keep-alive", "Keep-Alive, Upgrade", "close\f", " , ,x-a\t", "\"x-quoted, y\"", "x-a;q=1",
        "X-A,,X-B", "x-a , x-b", "\tx-a\t", "x-a\u00A0", "x-a\u2003, x-b", "x-a\\,x-b", "\"x-a\"",
        "", ",", "x-a\u000B", "x-a x-b", "TE, x-a",
    })
    void connectionTokensAndForwardedHeadersMatchTheFullScan(String connection) {
        Map<String, List<String>> lines = new LinkedHashMap<>();
        lines.put("Host", List.of("localhost"));
        lines.put("Connection", List.of(connection, "x-b, " + connection));
        lines.put("X-A", List.of("1"));
        lines.put("x-b", List.of("2", "3"));
        lines.put("X-Upgrade-Me", List.of("4"));
        lines.put("Cookie", List.of("a=1", "b=2"));
        lines.put("X-Vespera-App", List.of("admin"));
        lines.put("X-Request-Id", List.of("client-rid"));
        for (HttpHeaders headers : List.of(map(lines), netty(lines))) {
            assertEquals(oldConnectionTokens(headers), ReactiveHeaderSource.connectionTokens(headers),
                    connection);
            assertEquals(oldForwarded(headers, "x-vespera-app", "x-request-id", "rid-1"), forwarded(headers),
                    connection);
        }
    }

    @Test
    void manyHeadersPastTheLinearScanLimitAreStillForwardedOnce() {
        Map<String, List<String>> lines = new LinkedHashMap<>();
        for (int i = 0; i < 3 * ReactiveHeaderSource.DUPLICATE_SCAN_LIMIT; i++) {
            lines.put("X-H" + i, List.of("v" + i));
        }
        lines.put("Connection", List.of("x-h3"));
        for (HttpHeaders headers : List.of(map(lines), netty(lines))) {
            assertEquals(oldForwarded(headers, "x-vespera-app", "x-request-id", "rid-1"), forwarded(headers));
        }
        assertNull(ReactiveHeaderSource.connectionTokens(new HttpHeaders()));
    }

    private static final byte[] RUST = responseWire(200,
            "{\"content-type\":\"text/event-stream\",\"set-cookie\":\"session=rust\","
                    + "\"cache-control\":\"max-age=600\",\"x-upstream\":\"rust\",\"x-request-id\":\"rust-rid\"}",
            "");

    private static Map<String, List<String>> snapshot(HttpHeaders headers) {
        Map<String, List<String>> copy = new LinkedHashMap<>();
        headers.forEach((name, values) -> copy.put(name, new ArrayList<>(values)));
        return copy;
    }

    private static void applyThenDiscard(MockServerHttpResponse response) {
        ReactiveProxyResponse out = new ReactiveProxyResponse(response, "X-Request-Id", "rid-1", CorsHandling.RUST);
        out.applyDefaultRequestId();
        Map<String, List<String>> before = snapshot(response.getHeaders());
        out.applyWireHeader(RUST, 4, RUST.length - 4, true);
        assertEquals("rust-rid", response.getHeaders().getFirst("X-Request-Id"));
        out.discardRustOutput();
        assertEquals(before, snapshot(response.getHeaders()), "restored exactly");
    }

    @Test
    void aStreamedHeaderWithoutCollisionsIsDiscardedExactlyWithoutASnapshot() {
        MockServerHttpResponse response = new MockServerHttpResponse();
        response.getHeaders().add("X-Frame-Options", "DENY");
        response.getHeaders().add("X-Null", null);
        applyThenDiscard(response);
    }

    @Test
    void aStreamedHeaderOnAFilterSetNameIsDiscardedFromTheSnapshot() {
        MockServerHttpResponse response = new MockServerHttpResponse();
        response.getHeaders().add("Cache-Control", "no-cache");
        response.getHeaders().add("Cache-Control", "no-store");
        response.getHeaders().add("X-Frame-Options", "DENY");
        applyThenDiscard(response);
    }

    /**
     * The buffered path applies the header the same way (no "resettable"
     * flag): a proxy error written after it — a {@code beforeCommit} action
     * that fails leaves the response uncommitted — must not lose a filter's
     * header only because Rust set one of the same name.
     */
    @Test
    void aBufferedHeaderOnAFilterSetNameIsDiscardedExactlyToo() {
        for (CorsHandling cors : CorsHandling.values()) {
            MockServerHttpResponse response = new MockServerHttpResponse();
            response.getHeaders().add("Cache-Control", "no-cache");
            response.getHeaders().add("Cache-Control", "max-age=600"); // the very value Rust sends
            response.getHeaders().add("Access-Control-Allow-Origin", "https://spring");
            ReactiveProxyResponse out = new ReactiveProxyResponse(response, "X-Request-Id", "rid-1", cors);
            out.applyDefaultRequestId();
            Map<String, List<String>> before = snapshot(response.getHeaders());
            byte[] rust = responseWire(200,
                    "{\"cache-control\":\"max-age=600\",\"access-control-allow-origin\":\"https://rust\","
                            + "\"x-upstream\":\"rust\"}", "");
            out.applyWireHeader(rust, 4, rust.length - 4);
            assertEquals(cors == CorsHandling.RUST ? "https://rust" : "https://spring",
                    response.getHeaders().getFirst("Access-Control-Allow-Origin"), cors.name());
            out.discardRustOutput();
            assertEquals(before, snapshot(response.getHeaders()), cors + ": restored exactly");
        }
    }

    @Test
    void aNullValuedFilterHeaderOnARustNameStillCountsAsACollision() {
        MockServerHttpResponse response = new MockServerHttpResponse();
        response.getHeaders().add("X-Upstream", null);
        applyThenDiscard(response);
    }
}
