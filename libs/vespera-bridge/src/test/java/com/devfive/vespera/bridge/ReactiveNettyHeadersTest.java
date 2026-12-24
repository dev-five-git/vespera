package com.devfive.vespera.bridge;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.devfive.vespera.bridge.ReactiveNettyFixture.Connection;
import com.devfive.vespera.bridge.ReactiveTestSupport.FakeTransport;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Random;
import java.util.function.Function;
import org.junit.jupiter.api.Test;
import org.springframework.http.HttpHeaders;
import org.springframework.http.server.reactive.ServerHttpRequest;
import org.springframework.http.server.reactive.ServerHttpRequestDecorator;
import org.springframework.web.server.WebFilter;

/**
 * The header walk over the entries reactor-netty received
 * ({@link ReactorNettyRequest}) against the same source reading Spring's
 * {@code HttpHeaders} view, and against the previous algorithm
 * ({@link ReactiveHeaderForwardingTest#oldForwarded}): on requests a real
 * server parsed, generated with repeated names in several spellings, empty
 * values, {@code Connection} tokens, cookies and names nobody remembers.
 */
class ReactiveNettyHeadersTest {

    private static final String APP = "x-vespera-app";
    private static final String REQUEST_ID = "x-request-id";

    /** A decorator that shows the same headers in another object: the walk must not look behind it. */
    private static ServerHttpRequest copied(ServerHttpRequest request) {
        HttpHeaders copy = new HttpHeaders();
        request.getHeaders().forEach((name, values) -> {
            if (ReactiveHeaderLines.get(copy, name).isEmpty()) {
                copy.addAll(name, values);
            }
        });
        return new ServerHttpRequestDecorator(request) {
            @Override
            public HttpHeaders getHeaders() {
                return copy;
            }
        };
    }

    private static List<String> forwarded(ServerHttpRequest request) {
        List<String> out = new ArrayList<>();
        new ReactiveHeaderSource(request, APP, REQUEST_ID, "rid-1")
                .writeTo((name, value) -> out.add(name + "=" + value));
        return out;
    }

    /** Runs {@code inspect} on the request the server received, for each raw header block. */
    private static <T> List<T> onServer(List<String> headerBlocks, Function<ServerHttpRequest, T> inspect)
            throws Exception {
        List<T> seen = Collections.synchronizedList(new ArrayList<>());
        List<Throwable> failures = Collections.synchronizedList(new ArrayList<>());
        FakeTransport transport = new FakeTransport();
        VesperaReactiveProxyHandler handler = ReactiveTestSupport.handler(transport,
                new ReactiveHeaderAppNameResolver("X-Vespera-App"), null, 1 << 20, 1 << 20,
                "X-Request-Id", List.of(), CorsHandling.RUST);
        try (ReactiveNettyFixture server = new ReactiveNettyFixture(handler,
                ctx -> ctx.registerBean("inspect", WebFilter.class, () -> (exchange, chain) -> {
                    try {
                        seen.add(inspect.apply(exchange.getRequest()));
                    } catch (RuntimeException | Error failed) {
                        failures.add(failed);
                    }
                    return chain.filter(exchange);
                }));
                Connection client = server.connect()) {
            for (String headers : headerBlocks) {
                assertEquals(200, client.exchange("GET /a HTTP/1.1\r\nHost: x\r\n" + headers + "\r\n").status(),
                        headers);
            }
        }
        if (!failures.isEmpty()) {
            throw new AssertionError(failures.get(0));
        }
        assertEquals(headerBlocks.size(), seen.size());
        return seen;
    }

    private static String spelled(Random random, String name) {
        StringBuilder spelled = new StringBuilder(name.length());
        for (int i = 0; i < name.length(); i++) {
            char c = name.charAt(i);
            spelled.append(random.nextInt(3) == 0 ? Character.toUpperCase(c) : c);
        }
        return spelled.toString();
    }

    private static List<String> generated() {
        Random random = new Random(7112026);
        List<String> names = new ArrayList<>(List.of("cookie", "x-a", "x-b", "x-c", "accept-language", "connection",
                "keep-alive", "te", "upgrade-insecure-requests", APP, REQUEST_ID, "content-type", "x-empty",
                "x-" + "l".repeat(70), "authorization", "proxy-connection", "x-forwarded-for", "referer"));
        for (int i = 0; i < 90; i++) {
            names.add("x-many-" + i);
        }
        List<String> values = List.of("1", "", "a, b", "x-a", "x-b, x-c", "keep-alive", " spaced  out ", "a=1; b=2",
                "\u00e9t\u00e9", "\"quoted, comma\"", "*/*");
        List<String> blocks = new ArrayList<>();
        for (int round = 0; round < 400; round++) {
            StringBuilder block = new StringBuilder("Accept: application/json\r\n");
            // Mostly browser-sized requests with repeats, some past the linear-scan limit.
            boolean many = round % 10 == 0;
            for (int i = many ? 60 + random.nextInt(60) : random.nextInt(14); i > 0; i--) {
                String name = names.get(random.nextInt(many ? names.size() : 18));
                block.append(spelled(random, name)).append(": ")
                        .append(values.get(random.nextInt(values.size()))).append("\r\n");
            }
            blocks.add(block.toString());
        }
        return blocks;
    }

    @Test
    void theReceivedEntriesAreForwardedLikeTheHeadersView() throws Exception {
        List<String> blocks = generated();
        List<List<List<String>>> seen = onServer(blocks, request -> {
            assertNotNull(ReactorNettyRequest.headers(request), "a plain reactor-netty request is walked natively");
            ServerHttpRequest viewed = copied(request);
            assertNull(ReactorNettyRequest.headers(viewed), "headers behind a decorator are not the native ones");
            return List.of(forwarded(request), forwarded(viewed),
                    ReactiveHeaderForwardingTest.oldForwarded(request.getHeaders(), APP, REQUEST_ID, "rid-1"));
        });
        int repeated = 0;
        for (int i = 0; i < seen.size(); i++) {
            List<List<String>> ways = seen.get(i);
            // Entries come in the order received; the old walk took a hash set's order.
            assertEquals(sorted(ways.get(2)), sorted(ways.get(0)), "entries vs the previous algorithm: " + blocks.get(i));
            assertEquals(sorted(ways.get(2)), sorted(ways.get(1)), "view vs the previous algorithm: " + blocks.get(i));
            repeated += ways.get(0).stream().anyMatch(field -> field.startsWith("cookie=") && field.contains("; "))
                    ? 1 : 0;
        }
        assertTrue(repeated > 10, "repeated names were exercised: " + repeated);
    }

    private static List<String> sorted(List<String> fields) {
        return fields.stream().sorted().toList();
    }

    /** What a filter changed is what is forwarded, although the native request still has the old lines. */
    @Test
    void aMutatedOrDecoratedRequestIsReadThroughItsOwnHeaders() throws Exception {
        List<List<String>> seen = onServer(List.of("X-A: old\r\nX-Drop: secret\r\n"), request -> {
            ServerHttpRequest mutated = request.mutate()
                    .headers(headers -> {
                        // Not remove(name): it returns something else on Spring Framework 6.2.
                        headers.clear();
                        headers.set("X-A", "new");
                    }).build();
            assertNull(ReactorNettyRequest.headers(mutated));
            ServerHttpRequest wrapped = new ServerHttpRequestDecorator(mutated);
            assertNull(ReactorNettyRequest.headers(wrapped));
            ServerHttpRequest transparent = new ServerHttpRequestDecorator(request);
            assertNotNull(ReactorNettyRequest.headers(transparent), "a decorator with the received headers");
            List<String> out = new ArrayList<>(forwarded(mutated));
            assertEquals(out, forwarded(wrapped));
            assertEquals(sorted(forwarded(request)), sorted(forwarded(transparent)));
            return out;
        });
        assertTrue(seen.get(0).contains("x-a=new"), seen.toString());
        assertTrue(seen.get(0).stream().noneMatch(field -> field.startsWith("x-drop")), seen.toString());
    }

    /** {@code Accept} as the walk saw it classifies like the header lines do. */
    @Test
    void theAcceptLineIsClassifiedFromTheWalk() throws Exception {
        List<String> accepts = List.of("", "Accept: */*\r\n", "Accept: text/event-stream\r\n",
                "Accept: text/html\r\nACCEPT: text/event-stream;q=0.5\r\n", "Accept: application/x-ndjson, */*\r\n",
                "accept: text/html,application/xhtml+xml,*/*;q=0.8\r\n", "Accept: \r\n", "Accept: ;;,,\r\n",
                "Accept: application/stream+json\r\nAccept: \r\n", "Accept: TEXT/*\r\n");
        List<Boolean> seen = onServer(accepts, request -> {
            ReactiveHeaderSource source = new ReactiveHeaderSource(request, APP, REQUEST_ID, "rid-1");
            int walked = ReactiveAccept.classify(source.received("accept"), request.getHeaders());
            int lines = ReactiveAccept.classify(request.getHeaders());
            assertEquals(lines, walked, String.valueOf(ReactiveHeaderLines.get(request.getHeaders(), "Accept")));
            return true;
        });
        assertEquals(accepts.size(), seen.size());
    }
}
